//! Classic per-request HTTP/1.1 runtime (`#![forbid(unsafe_code)]`).
//!
//! Each HTTP request executes inside a brand-new, fully isolated `Vm` context:
//! zero shared PHP heap, statics, superglobals, output buffers, or DB handles.
//! Supports concurrent requests via worker threads, preserves multiple `Set-Cookie`
//! headers without folding, supports file-backed `$_SESSION`, and never emits a
//! duplicate HTTP response after headers have been sent.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::compile;
use crate::ext_hash::{os_random_bytes, to_hex};
use crate::heap::{ArrayKey, PhpArray};
use crate::host::BufferHost;
use crate::json::{json_decode, json_encode};
use crate::source::SourceFile;
use crate::value::Value;
use crate::vm::{ExecutionBudget, Vm};

static SESSION_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_HEADER_COUNT: usize = 128;
const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTTP_CONNECTIONS: usize = 256;
/// Time a client has to deliver its complete request, however slowly it trickles in.
const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(30);

static ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// One slot of the connection cap, returned when the connection ends (even by panic).
struct ConnectionSlot;

impl ConnectionSlot {
    fn acquire() -> Option<Self> {
        ACTIVE_CONNECTIONS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_HTTP_CONNECTIONS).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Serve one accepted connection on its own thread, or refuse it when at capacity.
fn spawn_connection(mut stream: TcpStream, config: &Arc<HttpServerConfig>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(REQUEST_READ_DEADLINE));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Some(slot) = ConnectionSlot::acquire() else {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        let _ = write_http_response(
            &mut stream,
            503,
            &[("Content-Type".to_string(), "text/plain".to_string())],
            b"Service Unavailable",
            false,
        );
        return;
    };
    let config = Arc::clone(config);
    let _ = thread::Builder::new().spawn(move || {
        let _slot = slot;
        handle_connection(stream, &config);
    });
}

/// Reader enforcing a deadline for the whole request instead of a timeout per read.
struct DeadlineReader {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

/// Read one line of at most `limit` bytes (longer lines are cut, which callers detect by size).
fn read_limited_line(
    reader: &mut BufReader<DeadlineReader>,
    limit: usize,
) -> std::io::Result<String> {
    let mut line = String::new();
    reader.take(limit as u64).read_line(&mut line)?;
    Ok(line)
}

/// Per-request HTTP response state owned exclusively by one `Vm`.
#[derive(Debug, Clone)]
pub struct HttpContext {
    pub status_code: u16,
    pub headers: Vec<(String, String)>,
    pub headers_sent: bool,
    pub session_dir: PathBuf,
    pub session_id: Option<String>,
    pub session_started: bool,
    pub session_destroyed: bool,
    /// Exclusive lock on the session, held until the request ends.
    session_lock: Option<Arc<fs::File>>,
}

impl Default for HttpContext {
    fn default() -> Self {
        Self {
            status_code: 200,
            headers: Vec::new(),
            headers_sent: false,
            session_dir: std::env::temp_dir().join("phpx_sessions"),
            session_id: None,
            session_started: false,
            session_destroyed: false,
            session_lock: None,
        }
    }
}

impl HttpContext {
    /// Add or replace an HTTP response header (preserving multiple `Set-Cookie` headers).
    /// Rejects CR, LF, and NUL bytes to prevent HTTP response splitting.
    pub fn add_header(&mut self, raw_line: &str, replace: bool, status_override: Option<u16>) {
        if self.headers_sent {
            return;
        }
        if raw_line.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return;
        }
        if let Some(code) = status_override
            && code > 0
        {
            self.status_code = code;
        }
        let trimmed = raw_line.trim();
        if trimmed.to_ascii_uppercase().starts_with("HTTP/") {
            if let Some(code) = trimmed
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
            {
                self.status_code = code;
            }
            return;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let hname = name.trim().to_string();
            let hval = val.trim().to_string();
            if hname.is_empty() {
                return;
            }
            let is_set_cookie = hname.eq_ignore_ascii_case("set-cookie");
            if replace && !is_set_cookie {
                self.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case(&hname));
            }
            if hname.eq_ignore_ascii_case("location") && self.status_code == 200 {
                self.status_code = 302;
            }
            self.headers.push((hname, hval));
        }
    }

    /// Lock and read the session, creating it if the client sent no valid ID. `None` if the
    /// operating system cannot provide an unpredictable ID or the lock.
    pub fn load_session(&mut self, vm_heap: &mut crate::heap::Heap) -> Option<PhpArray> {
        let _ = fs::create_dir_all(&self.session_dir);
        let _ = fs::set_permissions(&self.session_dir, fs::Permissions::from_mode(0o700));
        // Strict session ID validation: only reuse an existing server-created 32-char hex session
        // file to prevent session fixation.
        let existing_valid = self
            .session_id
            .as_deref()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .filter(|s| session_file_path(&self.session_dir, s).is_file())
            .map(ToOwned::to_owned);
        let sid = match existing_valid {
            Some(s) => s,
            None => {
                let rand_bytes = os_random_bytes(16).ok()?;
                let generated = String::from_utf8_lossy(&to_hex(&rand_bytes)).into_owned();
                self.session_id = Some(generated.clone());
                self.add_header(
                    &format!("Set-Cookie: PHPXSESSID={generated}; Path=/; HttpOnly"),
                    false,
                    None,
                );
                generated
            }
        };
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(self.session_dir.join(format!("sess_{sid}.lock")))
            .ok()?;
        lock.lock().ok()?;
        self.session_lock = Some(Arc::new(lock));
        let path = session_file_path(&self.session_dir, &sid);
        if let Ok(bytes) = fs::read(&path)
            && let Ok(Value::Array(aid)) = json_decode(&bytes, true, vm_heap)
        {
            let arr = vm_heap.array(aid).clone();
            for (_, v) in arr.raw_entries().iter().flatten() {
                vm_heap.retain_value(v);
            }
            vm_heap.release_array(aid);
            return Some(arr);
        }
        Some(PhpArray::new())
    }

    pub fn save_or_destroy_session(
        &self,
        session_arr: Option<&PhpArray>,
        heap: &crate::heap::Heap,
    ) {
        if !self.session_started {
            return;
        }
        let Some(sid) = &self.session_id else {
            return;
        };
        let path = session_file_path(&self.session_dir, sid);
        if self.session_destroyed {
            let _ = fs::remove_file(&path);
            return;
        }
        if let Some(arr) = session_arr {
            let _ = fs::create_dir_all(&self.session_dir);
            let _ = fs::set_permissions(&self.session_dir, fs::Permissions::from_mode(0o700));
            let mut temp_heap = crate::heap::Heap::new();
            let aid = copy_array_to_heap(arr, heap, &mut temp_heap);
            if let Ok(json_bytes) = json_encode(&Value::Array(aid), 0, &temp_heap) {
                let seq = SESSION_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = self.session_dir.join(format!("sess_{sid}_{seq}.tmp"));
                let written = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&tmp)
                    .and_then(|mut f| f.write_all(&json_bytes));
                if written.is_ok() {
                    let _ = fs::rename(&tmp, &path);
                }
            }
            temp_heap.release_array(aid);
        }
    }
}

fn copy_array_to_heap(
    arr: &PhpArray,
    src_heap: &crate::heap::Heap,
    dst_heap: &mut crate::heap::Heap,
) -> crate::heap::ArrayId {
    let mut out = PhpArray::new();
    for (k, v) in arr.raw_entries().iter().flatten() {
        let cloned = match src_heap.deref_value(v) {
            Value::Null | Value::Undefined => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Int(n) => Value::Int(*n),
            Value::Float(f) => Value::Float(*f),
            Value::Bytes(b) => Value::Bytes(b.clone()),
            Value::Array(sub_id) => {
                let sub = copy_array_to_heap(src_heap.array(*sub_id), src_heap, dst_heap);
                Value::Array(sub)
            }
            other => Value::Bytes(other.to_echo_bytes(src_heap)),
        };
        out.insert(k.clone(), cloned);
    }
    dst_heap.alloc_array(out)
}

fn session_file_path(dir: &Path, sid: &str) -> PathBuf {
    let safe: String = sid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    dir.join(format!("sess_{safe}.json"))
}

/// Configuration for the Classic HTTP server.
#[derive(Debug, Clone)]
pub struct HttpServerConfig {
    pub host: String,
    pub port: u16,
    pub doc_root: PathBuf,
    pub router: Option<PathBuf>,
    pub session_dir: PathBuf,
}

/// Handle to a running background HTTP server (used for tests & clean shutdown).
pub struct RunningHttpServer {
    pub addr: String,
    pub port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningHttpServer {
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Poke the listener to wake accept if needed.
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RunningHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Start the Classic HTTP server on a background thread (returns actual bound port).
pub fn start_http_server(config: HttpServerConfig) -> Result<RunningHttpServer, String> {
    let bind_addr = format!("{}:{}", config.host, config.port);
    let listener =
        TcpListener::bind(&bind_addr).map_err(|e| format!("Failed to bind {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("Failed to inspect local_addr: {e}"))?;
    let _ = listener.set_nonblocking(true);

    let shutdown = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&shutdown);
    let actual_port = local_addr.port();
    let cfg = Arc::new(HttpServerConfig {
        port: actual_port,
        ..config
    });

    let handle = thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _peer)) => {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    spawn_connection(stream, &cfg);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    Ok(RunningHttpServer {
        addr: format!("{}:{}", local_addr.ip(), actual_port),
        port: actual_port,
        shutdown,
        handle: Some(handle),
    })
}

/// Blocking CLI server loop (`phpx serve ...`).
pub fn serve_blocking(config: HttpServerConfig) -> Result<(), String> {
    let bind_addr = format!("{}:{}", config.host, config.port);
    let listener =
        TcpListener::bind(&bind_addr).map_err(|e| format!("Failed to bind {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("Failed to inspect local_addr: {e}"))?;
    eprintln!(
        "PHPX Classic HTTP server listening on http://{} (root: {})",
        local_addr,
        config.doc_root.display()
    );
    let cfg = Arc::new(HttpServerConfig {
        port: local_addr.port(),
        ..config
    });
    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {
            continue;
        };
        spawn_connection(stream, &cfg);
    }
    Ok(())
}

struct ParsedRequest {
    method: String,
    uri: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum RequestReadResult {
    Ok(ParsedRequest),
    Error(u16, &'static str),
    Closed,
}

fn read_http_request(stream: &mut TcpStream) -> RequestReadResult {
    let Ok(cloned) = stream.try_clone() else {
        return RequestReadResult::Closed;
    };
    let mut reader = BufReader::new(DeadlineReader {
        stream: cloned,
        deadline: Instant::now() + REQUEST_READ_DEADLINE,
    });
    let Ok(request_line) = read_limited_line(&mut reader, MAX_HTTP_HEADER_BYTES + 1) else {
        return RequestReadResult::Closed;
    };
    let n = request_line.len();
    if n == 0 {
        return RequestReadResult::Closed;
    }
    if n > MAX_HTTP_HEADER_BYTES {
        return RequestReadResult::Error(431, "Request Header Fields Too Large");
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return RequestReadResult::Error(400, "Bad Request");
    }
    let method = parts[0].to_ascii_uppercase();
    let uri = parts[1].to_string();
    let (path, query) = match uri.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (uri.clone(), String::new()),
    };

    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    let mut total_header_bytes = n;
    loop {
        let budget = MAX_HTTP_HEADER_BYTES + 1 - total_header_bytes;
        let Ok(line) = read_limited_line(&mut reader, budget) else {
            return RequestReadResult::Closed;
        };
        let read = line.len();
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        total_header_bytes += read;
        if total_header_bytes > MAX_HTTP_HEADER_BYTES || headers.len() >= MAX_HTTP_HEADER_COUNT {
            return RequestReadResult::Error(431, "Request Header Fields Too Large");
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                match val.parse::<usize>() {
                    Ok(cl) if cl <= MAX_HTTP_BODY_BYTES => content_length = cl,
                    Ok(_) => return RequestReadResult::Error(413, "Payload Too Large"),
                    Err(_) => return RequestReadResult::Error(400, "Invalid Content-Length"),
                }
            }
            if key == "transfer-encoding" {
                return RequestReadResult::Error(501, "Transfer-Encoding Not Supported");
            }
            headers.insert(key, val);
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return RequestReadResult::Error(400, "Incomplete Request Body");
    }

    RequestReadResult::Ok(ParsedRequest {
        method,
        uri,
        path,
        query,
        headers,
        body,
    })
}

fn resolve_safe_script(config: &HttpServerConfig, req_path: &str) -> Option<PathBuf> {
    if let Some(router) = &config.router {
        return Some(router.clone());
    }
    if req_path.contains('\0') {
        return None;
    }
    let rel = req_path.trim_start_matches('/');
    for seg in rel.split('/') {
        if seg == ".." || seg.starts_with('.') {
            return None;
        }
    }
    let root_canon = fs::canonicalize(&config.doc_root).ok()?;
    let candidate = if rel.is_empty() {
        root_canon.join("index.php")
    } else {
        root_canon.join(rel)
    };
    let resolved = if candidate.is_file() {
        fs::canonicalize(&candidate).ok()?
    } else {
        fs::canonicalize(root_canon.join("index.php")).ok()?
    };
    if !resolved.starts_with(&root_canon) {
        return None;
    }
    if resolved
        .extension()
        .and_then(|e| e.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("php"))
    {
        return None;
    }
    Some(resolved)
}

fn handle_connection(mut stream: TcpStream, config: &HttpServerConfig) {
    let req = match read_http_request(&mut stream) {
        RequestReadResult::Ok(r) => r,
        RequestReadResult::Error(code, msg) => {
            let _ = write_http_response(
                &mut stream,
                code,
                &[("Content-Type".to_string(), "text/plain".to_string())],
                msg.as_bytes(),
                false,
            );
            return;
        }
        RequestReadResult::Closed => return,
    };

    let is_head = req.method == "HEAD";
    let Some(script_path) = resolve_safe_script(config, &req.path) else {
        let _ = write_http_response(
            &mut stream,
            404,
            &[("Content-Type".to_string(), "text/plain".to_string())],
            b"Not Found",
            is_head,
        );
        return;
    };

    let Ok(source_bytes) = fs::read(&script_path) else {
        let _ = write_http_response(
            &mut stream,
            404,
            &[("Content-Type".to_string(), "text/plain".to_string())],
            b"Not Found",
            is_head,
        );
        return;
    };

    let canonical = fs::canonicalize(&script_path).unwrap_or(script_path);
    let source = SourceFile::new(canonical.clone(), source_bytes);
    let program = match compile(&source) {
        Ok(p) => p,
        Err(diag) => {
            let body = diag.format_cli();
            let _ = write_http_response(
                &mut stream,
                500,
                &[("Content-Type".to_string(), "text/plain".to_string())],
                &body,
                is_head,
            );
            return;
        }
    };

    // Strict per-request clean VM context (zero shared state across requests!).
    let mut vm = Vm::new(ExecutionBudget::default());
    vm.set_sapi("cli-server");
    vm.http_mut().session_dir = config.session_dir.clone();

    let get_arr = parse_query_string(&req.query);
    let post_arr = if req.headers.get("content-type").is_some_and(|ct| {
        ct.to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded")
    }) {
        parse_query_string(&String::from_utf8_lossy(&req.body))
    } else {
        PhpArray::new()
    };
    let cookie_arr = parse_cookies(req.headers.get("cookie").map(String::as_str).unwrap_or(""));
    if let Some(Value::Bytes(sid_bytes)) = cookie_arr.get(&ArrayKey::Bytes(b"PHPXSESSID".to_vec()))
    {
        vm.http_mut().session_id = Some(String::from_utf8_lossy(sid_bytes).into_owned());
    }

    let mut request_arr = PhpArray::new();
    for (k, v) in get_arr.raw_entries().iter().flatten() {
        request_arr.insert(k.clone(), v.clone());
    }
    for (k, v) in post_arr.raw_entries().iter().flatten() {
        request_arr.insert(k.clone(), v.clone());
    }

    let mut server_arr = PhpArray::new();
    server_arr.insert(
        ArrayKey::Bytes(b"REQUEST_METHOD".to_vec()),
        Value::Bytes(req.method.as_bytes().to_vec()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"REQUEST_URI".to_vec()),
        Value::Bytes(req.uri.as_bytes().to_vec()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"PATH_INFO".to_vec()),
        Value::Bytes(req.path.as_bytes().to_vec()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"QUERY_STRING".to_vec()),
        Value::Bytes(req.query.as_bytes().to_vec()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"SERVER_NAME".to_vec()),
        Value::Bytes(config.host.as_bytes().to_vec()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"SERVER_PORT".to_vec()),
        Value::Bytes(config.port.to_string().into_bytes()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"SCRIPT_FILENAME".to_vec()),
        Value::Bytes(canonical.to_string_lossy().into_owned().into_bytes()),
    );
    server_arr.insert(
        ArrayKey::Bytes(b"DOCUMENT_ROOT".to_vec()),
        Value::Bytes(config.doc_root.to_string_lossy().into_owned().into_bytes()),
    );
    for (k, v) in &req.headers {
        if k == "content-type" {
            server_arr.insert(
                ArrayKey::Bytes(b"CONTENT_TYPE".to_vec()),
                Value::Bytes(v.as_bytes().to_vec()),
            );
        } else if k == "content-length" {
            server_arr.insert(
                ArrayKey::Bytes(b"CONTENT_LENGTH".to_vec()),
                Value::Bytes(v.as_bytes().to_vec()),
            );
        }
        let php_key = format!("HTTP_{}", k.to_ascii_uppercase().replace('-', "_"));
        server_arr.insert(
            ArrayKey::Bytes(php_key.into_bytes()),
            Value::Bytes(v.as_bytes().to_vec()),
        );
    }

    vm.set_superglobal_array(b"_GET", get_arr);
    vm.set_superglobal_array(b"_POST", post_arr);
    vm.set_superglobal_array(b"_COOKIE", cookie_arr);
    vm.set_superglobal_array(b"_REQUEST", request_arr);
    vm.set_superglobal_array(b"_SERVER", server_arr);
    vm.set_raw_request_body(req.body);

    let mut host = BufferHost::default();
    let exec_res = vm.execute(&program, &mut host);

    let (status, mut headers, body) = match exec_res {
        Ok(_) => (
            vm.http().status_code,
            vm.http().headers.clone(),
            host.stdout,
        ),
        Err(diag) => {
            if vm.http().headers_sent || !host.stdout.is_empty() {
                // Never emit a second HTTP response once body/headers were already produced!
                (
                    vm.http().status_code,
                    vm.http().headers.clone(),
                    host.stdout,
                )
            } else {
                (
                    500,
                    vec![("Content-Type".to_string(), "text/plain".to_string())],
                    diag.format_cli(),
                )
            }
        }
    };

    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        headers.push((
            "Content-Type".to_string(),
            "text/html; charset=UTF-8".to_string(),
        ));
    }

    let _ = write_http_response(&mut stream, status, &headers, &body, is_head);
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    is_head: bool,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let mut resp = Vec::with_capacity(256 + if is_head { 0 } else { body.len() });
    resp.extend_from_slice(format!("HTTP/1.1 {status} {reason}\r\n").as_bytes());
    for (k, v) in headers {
        resp.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    resp.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    resp.extend_from_slice(b"Connection: close\r\n\r\n");
    if !is_head {
        resp.extend_from_slice(body);
    }
    stream.write_all(&resp)?;
    stream.flush()
}

fn parse_query_string(qs: &str) -> PhpArray {
    let mut arr = PhpArray::new();
    if qs.is_empty() {
        return arr;
    }
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let k = url_decode(raw_k);
        let v = url_decode(raw_v);
        arr.insert(ArrayKey::from_value(&Value::Bytes(k)), Value::Bytes(v));
    }
    arr
}

fn parse_cookies(raw: &str) -> PhpArray {
    let mut arr = PhpArray::new();
    for part in raw.split(';') {
        let p = part.trim();
        if let Some((k, v)) = p.split_once('=') {
            // The first occurrence of a name wins, as in PHP.
            let key = ArrayKey::Bytes(k.trim().as_bytes().to_vec());
            if arr.get(&key).is_none() {
                arr.insert(key, Value::Bytes(url_decode(v.trim())));
            }
        }
    }
    arr
}

fn url_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

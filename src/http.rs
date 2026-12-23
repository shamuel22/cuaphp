//! Classic per-request HTTP/1.1 runtime (`#![forbid(unsafe_code)]`).
//!
//! Each HTTP request executes inside a brand-new, fully isolated `Vm` context:
//! zero shared PHP heap, statics, superglobals, output buffers, or DB handles.
//! Preserves multiple `Set-Cookie` headers without folding, supports file-backed
//! `$_SESSION`, and never emits a second response after headers have been sent.
//!
//! This module parses requests and executes them. `service` runs them in supervised worker
//! processes; [`start_http_server`] runs them on threads of the calling process, for embedding
//! and tests, without crash containment.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::budget::{ExecutionBudget, LimitKind};
use crate::capability::Capabilities;
use crate::heap::{ArrayKey, Heap, PhpArray};
use crate::host::{DiagnosticKind, Host};
use crate::ini::IniSettings;
use crate::value::Value;
use crate::vm::Vm;
use crate::vm::startup::Startup;

const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_HEADER_COUNT: usize = 128;
/// Most that the headers of a response may take, with [`HEADER_COST`] for each. The supervisor
/// ends a worker that sends it a frame of more than a megabyte.
const MAX_RESPONSE_HEADERS: usize = 256 * 1024;
const HEADER_COST: usize = 32;
/// Request bodies are read in pieces of this size, each of which has to fit in what is left of `max_bodies`.
const BODY_PIECE: usize = 64 * 1024;
pub(crate) const MAX_HTTP_CONNECTIONS: usize = 256;
/// Time a client has to deliver its complete request, however slowly it trickles in.
pub(crate) const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(30);

static ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);
/// Memory taken by request bodies, over all connections.
static BODY_BYTES: AtomicUsize = AtomicUsize::new(0);

/// One slot of the connection cap, returned when the connection ends (even by panic).
pub(crate) struct ConnectionSlot;

impl ConnectionSlot {
    pub(crate) fn acquire() -> Option<Self> {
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

/// Connection-scoped buffered reader so bytes read ahead for pipelined or keep-alive requests are
/// preserved across requests on the same TCP connection.
pub(crate) struct HttpConn {
    reader: BufReader<DeadlineReader>,
    remote_addr: String,
    pub(crate) requests_served: u32,
}

impl HttpConn {
    pub(crate) fn new(stream: TcpStream) -> Self {
        let remote_addr = stream
            .peer_addr()
            .map_or_else(|_| String::new(), |a| a.ip().to_string());
        Self::from_parts(stream, remote_addr, 0)
    }

    pub(crate) fn from_parts(stream: TcpStream, remote_addr: String, requests_served: u32) -> Self {
        Self {
            reader: BufReader::with_capacity(
                16 * 1024,
                DeadlineReader {
                    stream,
                    deadline: Instant::now() + REQUEST_READ_DEADLINE,
                },
            ),
            remote_addr,
            requests_served,
        }
    }

    pub(crate) fn into_parts(self) -> (TcpStream, String, u32) {
        (
            self.reader.into_inner().stream,
            self.remote_addr,
            self.requests_served,
        )
    }

    #[inline]
    pub(crate) fn stream(&self) -> &TcpStream {
        &self.reader.get_ref().stream
    }

    #[inline]
    pub(crate) fn stream_mut(&mut self) -> &mut TcpStream {
        &mut self.reader.get_mut().stream
    }

    #[inline]
    pub(crate) fn has_buffered_bytes(&self) -> bool {
        !self.reader.buffer().is_empty()
    }

    /// Check non-blockingly whether the next request has already arrived (`Some(true)`), the peer
    /// has closed (`Some(false)`), or the connection is currently idle (`None`).
    pub(crate) fn peek_ready(&self) -> Option<bool> {
        let s = self.stream();
        if s.set_nonblocking(true).is_err() {
            return Some(false);
        }
        let res = match s.peek(&mut [0]) {
            Ok(0) => Some(false),
            Ok(_) => Some(true),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(_) => Some(false),
        };
        if s.set_nonblocking(false).is_err() {
            return Some(false);
        }
        res
    }

    fn reset_deadline(&mut self) {
        self.reader.get_mut().deadline = Instant::now() + REQUEST_READ_DEADLINE;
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
    /// Output goes to an HTTP client (false for the CLI).
    pub is_web: bool,
    /// Body bytes produced before the headers were sent.
    pub pending_body: Vec<u8>,
    pub session_dir: PathBuf,
    pub(crate) session: crate::ext_session::Session,
}

impl Default for HttpContext {
    fn default() -> Self {
        Self {
            status_code: 200,
            headers: Vec::new(),
            headers_sent: false,
            is_web: false,
            pending_body: Vec::new(),
            session_dir: default_session_dir(),
            session: crate::ext_session::Session::default(),
        }
    }
}

impl HttpContext {
    /// Headers as sent: `Content-Length` is computed by the server, `Content-Type` defaults.
    pub fn final_headers(&self) -> Vec<(String, String)> {
        let mut headers = self.headers.clone();
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("content-length")
                && !k.eq_ignore_ascii_case("transfer-encoding")
        });
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push((
                "Content-Type".to_string(),
                "text/html; charset=UTF-8".to_string(),
            ));
        }
        headers
    }

    /// Add or replace an HTTP response header (preserving multiple `Set-Cookie` headers).
    /// Rejects CR, LF, and NUL bytes to prevent HTTP response splitting.
    pub fn add_header(
        &mut self,
        raw_line: &str,
        replace: bool,
        status_override: Option<u16>,
    ) -> Result<(), &'static str> {
        if self.headers_sent {
            return Ok(());
        }
        if raw_line.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Ok(());
        }
        let valid = |code: &u16| (100..=999).contains(code);
        if let Some(code) = status_override.filter(valid) {
            self.status_code = code;
        }
        let trimmed = raw_line.trim();
        if trimmed.to_ascii_uppercase().starts_with("HTTP/") {
            if let Some(code) = trimmed
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .filter(valid)
            {
                self.status_code = code;
            }
            return Ok(());
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let hname = name.trim().to_string();
            let hval = val.trim().to_string();
            if hname.is_empty() {
                return Ok(());
            }
            let is_set_cookie = hname.eq_ignore_ascii_case("set-cookie");
            if replace && !is_set_cookie {
                self.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case(&hname));
            }
            let size = |k: &str, v: &str| k.len() + v.len() + HEADER_COST;
            let held: usize = self.headers.iter().map(|(k, v)| size(k, v)).sum();
            if held + size(&hname, &hval) > MAX_RESPONSE_HEADERS {
                return Err("The headers of the response are too large");
            }
            if hname.eq_ignore_ascii_case("location") && self.status_code == 200 {
                self.status_code = 302;
            }
            self.headers.push((hname, hval));
        }
        Ok(())
    }
}

/// Configuration for the Classic HTTP server.
#[derive(Debug, Clone)]
pub struct HttpServerConfig {
    pub host: String,
    pub port: u16,
    pub doc_root: PathBuf,
    pub router: Option<PathBuf>,
    pub session_dir: PathBuf,
    /// Largest accepted request body.
    pub max_body: usize,
    /// Most that the request bodies being read or waiting for a worker may take together.
    pub max_bodies: usize,
}

/// What one request takes of the memory for bodies, given back when dropped. Without a limit for
/// all of them, a client could exhaust it with many requests of an acceptable size.
pub(crate) struct BodyShare {
    bytes: usize,
    max: usize,
}

impl BodyShare {
    pub(crate) fn new(config: &HttpServerConfig) -> Self {
        Self {
            bytes: 0,
            max: config.max_bodies.max(config.max_body),
        }
    }

    /// Take `more` bytes, if there are that many left.
    fn grow(&mut self, more: usize) -> bool {
        self.bytes += more;
        BODY_BYTES.fetch_add(more, Ordering::Relaxed) + more <= self.max
    }

    fn release(&mut self) {
        BODY_BYTES.fetch_sub(std::mem::take(&mut self.bytes), Ordering::Relaxed);
    }
}

impl Drop for BodyShare {
    fn drop(&mut self) {
        self.release();
    }
}

impl Default for HttpServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8000,
            doc_root: PathBuf::from("."),
            router: None,
            session_dir: default_session_dir(),
            max_body: 16 * 1024 * 1024,
            max_bodies: 256 * 1024 * 1024,
        }
    }
}

/// Per-user directory, so that another user cannot prepare it in advance.
pub fn default_session_dir() -> PathBuf {
    std::env::temp_dir().join(format!("cuaphp_sessions_{}", cuaphp_os::effective_uid()))
}

/// Create the session directory private to this user, or refuse one owned by someone else.
pub(crate) fn prepare_session_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != cuaphp_os::effective_uid() {
        return Err(std::io::Error::other(format!(
            "session directory {} is not a directory owned by the current user",
            dir.display()
        )));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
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

/// One parsed HTTP request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) uri: String,
    pub(crate) path: String,
    pub(crate) query: String,
    /// `HTTP/1.1` or `HTTP/1.0`.
    pub(crate) protocol: String,
    pub(crate) remote_addr: String,
    /// Lowercase names; repeated headers are joined.
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: Vec<u8>,
}

impl Request {
    /// Whether this request allows reusing the TCP connection under HTTP/1.1.
    pub(crate) fn wants_keep_alive(&self) -> bool {
        if self.protocol != "HTTP/1.1" {
            return false;
        }
        !self
            .headers
            .get("connection")
            .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")))
    }
}

pub(crate) enum RequestReadResult {
    Ok(Request),
    Error(u16, &'static str),
    Closed,
}

/// Method, target and version of a request line.
///
/// Strictly requires CRLF termination and three parts separated by single spaces in visible ASCII
/// (RFC 9112, section 3). Anything else (including bare LF) could be framed differently by a proxy.
fn parse_request_line(line: &str) -> Option<(&str, &str, &str)> {
    let line = line.strip_suffix("\r\n")?;
    let mut parts = line.split(' ');
    let (method, target, protocol) = (parts.next()?, parts.next()?, parts.next()?);
    let visible = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic());
    let valid = parts.next().is_none()
        && [method, target, protocol].into_iter().all(visible)
        && protocol.starts_with("HTTP/");
    valid.then_some((method, target, protocol))
}

/// Whether a header name is a token of RFC 9110.
fn is_token(name: &str) -> bool {
    let special = |b| b"!#$%&'*+-.^_`|~".contains(&b);
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || special(b))
}

pub(crate) fn read_http_request(
    stream: &TcpStream,
    max_body: usize,
    share: &mut BodyShare,
) -> RequestReadResult {
    let Ok(cloned) = stream.try_clone() else {
        return RequestReadResult::Closed;
    };
    let mut conn = HttpConn::new(cloned);
    read_http_request_from(&mut conn, max_body, share)
}

/// Read one HTTP request from a connection-scoped buffered reader, preserving any leftover bytes
/// for subsequent keep-alive or pipelined requests.
pub(crate) fn read_http_request_from(
    conn: &mut HttpConn,
    max_body: usize,
    share: &mut BodyShare,
) -> RequestReadResult {
    conn.reset_deadline();
    let Ok(request_line) = read_limited_line(&mut conn.reader, MAX_HTTP_HEADER_BYTES + 1) else {
        return RequestReadResult::Closed;
    };
    let n = request_line.len();
    if n == 0 {
        return RequestReadResult::Closed;
    }
    if n > MAX_HTTP_HEADER_BYTES {
        return RequestReadResult::Error(431, "Request Header Fields Too Large");
    }
    let Some((method, target, protocol)) = parse_request_line(&request_line) else {
        return RequestReadResult::Error(400, "Bad Request");
    };
    let protocol = match protocol {
        "HTTP/1.0" => "HTTP/1.0",
        "HTTP/1.1" => "HTTP/1.1",
        _ => return RequestReadResult::Error(505, "HTTP Version Not Supported"),
    };
    let method = method.to_ascii_uppercase();
    let uri = target.to_string();
    let (path, query) = match uri.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (uri.clone(), String::new()),
    };

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut header_count = 0;
    let mut content_length = 0usize;
    let mut total_header_bytes = n;
    loop {
        let budget = MAX_HTTP_HEADER_BYTES + 1 - total_header_bytes;
        let Ok(line) = read_limited_line(&mut conn.reader, budget) else {
            return RequestReadResult::Closed;
        };
        let read = line.len();
        if read == 0 {
            // Premature EOF before the blank CRLF terminator: never execute a truncated request.
            return RequestReadResult::Closed;
        }
        if line == "\r\n" {
            break;
        }
        total_header_bytes += read;
        if total_header_bytes > MAX_HTTP_HEADER_BYTES || header_count >= MAX_HTTP_HEADER_COUNT {
            return RequestReadResult::Error(431, "Request Header Fields Too Large");
        }
        // Reject bare LF or unterminated header lines to prevent proxy/server desynchronization.
        let Some(header_line) = line.strip_suffix("\r\n") else {
            return RequestReadResult::Error(400, "Bad Request");
        };
        header_count += 1;
        // No space before the colon and no continuation lines: a proxy may read them otherwise.
        let Some((k, v)) = header_line.split_once(':').filter(|(k, _)| is_token(k)) else {
            return RequestReadResult::Error(400, "Bad Request");
        };
        // In `$_SERVER`, `X_Real_IP` would take the place of the `X-Real-IP` a proxy sets.
        if !k.contains('_') {
            let key = k.to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                // Digits only (`parse` accepts a sign), and never two different lengths: both are
                // request smuggling vectors.
                if !val.bytes().all(|b| b.is_ascii_digit())
                    || headers.get("content-length").is_some_and(|old| *old != val)
                {
                    return RequestReadResult::Error(400, "Invalid Content-Length");
                }
                match val.parse::<usize>() {
                    Ok(cl) if cl <= max_body => content_length = cl,
                    Ok(_) => return RequestReadResult::Error(413, "Payload Too Large"),
                    Err(_) => return RequestReadResult::Error(400, "Invalid Content-Length"),
                }
            }
            if key == "transfer-encoding" {
                return RequestReadResult::Error(501, "Transfer-Encoding Not Supported");
            }
            match headers.entry(key) {
                Entry::Vacant(e) => {
                    e.insert(val);
                }
                Entry::Occupied(mut e) if e.key() != "content-length" => {
                    let sep = if e.key() == "cookie" { "; " } else { ", " };
                    let joined = format!("{}{sep}{val}", e.get());
                    e.insert(joined);
                }
                Entry::Occupied(_) => {}
            }
        }
    }

    // Grow with the data received, not with the announced length.
    let mut body = Vec::new();
    while body.len() < content_length {
        let piece = BODY_PIECE.min(content_length - body.len());
        if !share.grow(piece) {
            // Closing with data unread would reset the connection, and the answer be lost.
            let rest = (content_length - body.len()) as u64;
            drop(body);
            share.release();
            let _ = std::io::copy(&mut conn.reader.by_ref().take(rest), &mut std::io::sink());
            return RequestReadResult::Error(503, "Service Unavailable");
        }
        let received = conn
            .reader
            .by_ref()
            .take(piece as u64)
            .read_to_end(&mut body);
        if !received.is_ok_and(|n| n == piece) {
            return RequestReadResult::Error(400, "Incomplete Request Body");
        }
    }

    RequestReadResult::Ok(Request {
        method,
        uri,
        path,
        query,
        protocol: protocol.to_string(),
        remote_addr: conn.remote_addr.clone(),
        headers,
        body,
    })
}

fn resolve_safe_script(env: &RequestEnv, req_path: &str) -> Option<PathBuf> {
    if let Some(router) = &env.router {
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
    let root_canon = fs::canonicalize(&env.doc_root).ok()?;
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

/// Everything a request needs besides the request itself. One application generation: it never
/// changes while requests run against it.
#[derive(Debug, Clone, Default)]
pub(crate) struct RequestEnv {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) doc_root: PathBuf,
    pub(crate) router: Option<PathBuf>,
    pub(crate) session_dir: PathBuf,
    pub(crate) ini: IniSettings,
    pub(crate) caps: Arc<Capabilities>,
    pub(crate) wall_time: Option<Duration>,
    pub(crate) native_depth: Option<usize>,
}

/// How a request ended, beyond what the client saw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Completion {
    pub(crate) limit: Option<LimitKind>,
    pub(crate) internal_error: bool,
    pub(crate) peak_memory: usize,
}

/// Send a complete response that involves no PHP.
fn plain_response(host: &mut dyn Host, status: u16, text: &str) -> Completion {
    let headers = [("Content-Type".to_string(), "text/plain".to_string())];
    let _ = host.complete_response(status, &headers, text.as_bytes());
    Completion::default()
}

/// New VM with the configuration of the service.
pub(crate) fn request_vm(env: &RequestEnv) -> Vm {
    let mut vm = Vm::new(ExecutionBudget {
        wall_time: env.wall_time,
        ..ExecutionBudget::default()
    });
    vm.set_sapi("cli-server");
    vm.set_ini(env.ini.clone());
    vm.set_capabilities(Arc::clone(&env.caps));
    if let Some(depth) = env.native_depth {
        vm.set_max_native_depth(depth);
    }
    vm
}

/// Execute one request in a fresh VM and send the response through `host`.
pub(crate) fn execute_request(
    req: Request,
    env: &RequestEnv,
    startup: &Startup,
    host: &mut dyn Host,
) -> Completion {
    let Some(script_path) = resolve_safe_script(env, &req.path) else {
        return plain_response(host, 404, "Not Found");
    };
    let canonical = fs::canonicalize(&script_path).unwrap_or(script_path);

    // Strict per-request clean VM context (zero shared state across requests!).
    let mut vm = request_vm(env);
    vm.set_code_cache(startup.code_cache.clone());
    vm.report_fatals();
    vm.http_mut().session_dir = env.session_dir.clone();

    let Ok(compiled) = vm.load_code(&canonical) else {
        return plain_response(host, 404, "Not Found");
    };
    let result = match compiled {
        Ok(program) => {
            populate_superglobals(&mut vm, req, env, &canonical);
            startup.run(&mut vm, program, host)
        }
        Err(diag) => {
            vm.display_diagnostic(host, &diag);
            Err(diag)
        }
    };

    let internal_error = result
        .as_ref()
        .is_err_and(|d| d.kind == DiagnosticKind::InternalError);
    let http = vm.http_mut();
    if !http.headers_sent {
        if result.is_err() {
            http.status_code = 500;
        }
        http.headers_sent = true;
        let body = std::mem::take(&mut http.pending_body);
        let _ = host.complete_response(http.status_code, &http.final_headers(), &body);
    }
    Completion {
        limit: vm.limit_hit(),
        internal_error,
        peak_memory: vm.peak_memory(),
    }
}

fn populate_superglobals(vm: &mut Vm, req: Request, env: &RequestEnv, script: &Path) {
    let max_vars = env
        .ini
        .get("max_input_vars")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let header = |name: &str| req.headers.get(name).map_or("", String::as_str);
    let is_form = header("content-type")
        .to_ascii_lowercase()
        .contains("application/x-www-form-urlencoded");
    let form = is_form.then(|| String::from_utf8_lossy(&req.body).into_owned());
    let form = form.as_deref().unwrap_or("");
    let cookies = parse_cookies(header("cookie"));

    let text = |s: &str| Value::bytes(s.as_bytes().to_vec());
    let mut server = PhpArray::new();
    let mut set = |k: &str, v: Value| {
        server.insert(ArrayKey::bytes(k.as_bytes().to_vec()), v);
    };
    let script_name = script
        .strip_prefix(fs::canonicalize(&env.doc_root).unwrap_or_default())
        .map_or_else(|_| req.path.clone(), |p| format!("/{}", p.display()));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    set("REQUEST_METHOD", text(&req.method));
    set("REQUEST_URI", text(&req.uri));
    set("PATH_INFO", text(&req.path));
    set("QUERY_STRING", text(&req.query));
    set("SERVER_PROTOCOL", text(&req.protocol));
    set(
        "SERVER_SOFTWARE",
        text(concat!("cuaPHP/", env!("CARGO_PKG_VERSION"))),
    );
    set("SERVER_NAME", text(&env.host));
    set("SERVER_PORT", text(&env.port.to_string()));
    set("REMOTE_ADDR", text(&req.remote_addr));
    set("SCRIPT_NAME", text(&script_name));
    set("PHP_SELF", text(&script_name));
    set("SCRIPT_FILENAME", text(&script.to_string_lossy()));
    set("DOCUMENT_ROOT", text(&env.doc_root.to_string_lossy()));
    set("REQUEST_TIME", Value::Int(now.as_secs() as i64));
    set("REQUEST_TIME_FLOAT", Value::Float(now.as_secs_f64()));
    for (k, v) in &req.headers {
        match k.as_str() {
            "content-type" => set("CONTENT_TYPE", text(v)),
            "content-length" => set("CONTENT_LENGTH", text(v)),
            // `HTTP_PROXY` would be read as the proxy setting by HTTP clients (httpoxy).
            "proxy" => continue,
            _ => {}
        }
        let name = format!("HTTP_{}", k.to_ascii_uppercase().replace('-', "_"));
        set(&name, text(v));
    }

    let get = parse_query_string(&req.query, max_vars, vm.heap_mut());
    let post = parse_query_string(form, max_vars, vm.heap_mut());
    let mut request = parse_query_string(&req.query, max_vars, vm.heap_mut());
    let form_again = parse_query_string(form, max_vars, vm.heap_mut());
    for (k, v) in form_again.iter() {
        if let Some(old) = request.insert(k.clone(), v.clone()) {
            vm.heap_mut().release_value(&old);
        }
    }
    vm.set_superglobal_array(b"_GET", get);
    vm.set_superglobal_array(b"_POST", post);
    vm.set_superglobal_array(b"_COOKIE", cookies);
    vm.set_superglobal_array(b"_REQUEST", request);
    vm.set_superglobal_array(b"_SERVER", server);
    vm.set_raw_request_body(req.body);
}

/// Collects a whole response in memory.
#[derive(Default)]
struct CollectHost {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Host for CollectHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.body.extend_from_slice(bytes);
        Ok(())
    }

    fn write_stderr(&mut self, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }

    fn begin_response(&mut self, status: u16, headers: &[(String, String)]) -> std::io::Result<()> {
        self.status = status;
        self.headers = headers.to_vec();
        Ok(())
    }
}

/// Send an error produced by the server itself.
pub(crate) fn write_error(stream: &mut TcpStream, status: u16, text: &str, is_head: bool) {
    let mut headers = vec![("Content-Type".to_string(), "text/plain".to_string())];
    if status == 503 {
        headers.push(("Retry-After".to_string(), "1".to_string()));
    }
    let _ = write_http_response(stream, status, &headers, text.as_bytes(), is_head);
}

fn handle_connection(mut stream: TcpStream, config: &HttpServerConfig) {
    let mut share = BodyShare::new(config);
    let req = match read_http_request(&stream, config.max_body, &mut share) {
        RequestReadResult::Ok(r) => r,
        RequestReadResult::Error(code, msg) => {
            write_error(&mut stream, code, msg, false);
            return;
        }
        RequestReadResult::Closed => return,
    };
    let mut ini = IniSettings::default();
    ini.configure("display_errors", "1");
    let env = RequestEnv {
        host: config.host.clone(),
        port: config.port,
        doc_root: config.doc_root.clone(),
        router: config.router.clone(),
        session_dir: config.session_dir.clone(),
        ini,
        ..RequestEnv::default()
    };
    let is_head = req.method == "HEAD";
    let mut host = CollectHost::default();
    execute_request(req, &env, &Startup::default(), &mut host);
    let _ = write_http_response(&mut stream, host.status, &host.headers, &host.body, is_head);
}

/// How the client learns where the body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    Length(usize),
    Chunked,
    /// HTTP/1.0 without a known length: the end of the connection.
    Close,
    /// Statuses that never have a body.
    None,
}

/// Status line and header block.
pub(crate) fn response_head(
    status: u16,
    headers: &[(String, String)],
    framing: Framing,
    keep_alive: bool,
) -> Vec<u8> {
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
        304 => "Not Modified",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("connection") {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    match framing {
        Framing::Length(n) => head.push_str(&format!("Content-Length: {n}\r\n")),
        Framing::Chunked => head.push_str("Transfer-Encoding: chunked\r\n"),
        Framing::Close | Framing::None => {}
    }
    if keep_alive && framing != Framing::Close {
        head.push_str("Connection: keep-alive\r\n\r\n");
    } else {
        head.push_str("Connection: close\r\n\r\n");
    }
    head.into_bytes()
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    is_head: bool,
) -> std::io::Result<()> {
    let mut resp = Vec::with_capacity(256 + if is_head { 0 } else { body.len() });
    resp.extend_from_slice(&response_head(
        status,
        headers,
        Framing::Length(body.len()),
        false,
    ));
    if !is_head {
        resp.extend_from_slice(body);
    }
    stream.write_all(&resp)?;
    stream.flush()
}

/// Parse `a=1&b[]=2&c[k][x]=3` as PHP does.
pub(crate) fn parse_query_string(qs: &str, max_vars: usize, heap: &mut Heap) -> PhpArray {
    let mut arr = PhpArray::new();
    for pair in qs.split('&').filter(|p| !p.is_empty()).take(max_vars) {
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let name = url_decode(raw_k);
        let val = Value::bytes(url_decode(raw_v));
        insert_input_var(&mut arr, &name, val, heap);
    }
    arr
}

/// Nesting beyond which PHP drops an input variable (`max_input_nesting_level`).
const MAX_INPUT_NESTING: usize = 64;

fn insert_input_var(arr: &mut PhpArray, name: &[u8], val: Value, heap: &mut Heap) {
    let name = name.trim_ascii_start();
    let bracket = name.iter().position(|b| *b == b'[').filter(|i| *i > 0);
    let has_close = bracket.is_some_and(|i| name[i..].contains(&b']'));
    let base_end = if has_close {
        bracket.unwrap_or(name.len())
    } else {
        name.len()
    };
    // Characters that cannot appear in a variable name become underscores.
    let base: Vec<u8> = name[..base_end]
        .iter()
        .map(|b| {
            if matches!(b, b' ' | b'.' | b'[') {
                b'_'
            } else {
                *b
            }
        })
        .collect();
    if base.is_empty() {
        return;
    }
    let mut path: Vec<Option<Vec<u8>>> = Vec::new();
    let mut rest = &name[base_end..];
    while let Some(inner) = rest.strip_prefix(b"[") {
        let Some(close) = inner.iter().position(|b| *b == b']') else {
            break;
        };
        path.push((close > 0).then(|| inner[..close].to_vec()));
        rest = &inner[close + 1..];
    }
    if path.len() > MAX_INPUT_NESTING {
        return;
    }
    store_input_var(arr, Some(base), &path, val, heap);
}

fn store_input_var(
    arr: &mut PhpArray,
    key: Option<Vec<u8>>,
    path: &[Option<Vec<u8>>],
    val: Value,
    heap: &mut Heap,
) {
    let key = key.map(|k| ArrayKey::from_value(&Value::bytes(k)));
    let new = match path.split_first() {
        None => val,
        Some((next, deeper)) => {
            // Reuse the nested array built by earlier variables.
            let existing = key.as_ref().and_then(|k| match arr.get(k) {
                Some(Value::Array(id)) => Some(*id),
                _ => None,
            });
            let id = existing.unwrap_or_else(|| heap.alloc_array(PhpArray::new()));
            let mut sub = std::mem::take(heap.array_mut(id));
            store_input_var(&mut sub, next.clone(), deeper, val, heap);
            *heap.array_mut(id) = sub;
            if existing.is_some() {
                return;
            }
            Value::Array(id)
        }
    };
    match key {
        Some(k) => {
            if let Some(old) = arr.insert(k, new) {
                heap.release_value(&old);
            }
        }
        None => {
            arr.push(new);
        }
    }
}

fn parse_cookies(raw: &str) -> PhpArray {
    let mut arr = PhpArray::new();
    for part in raw.split(';') {
        let p = part.trim();
        if let Some((k, v)) = p.split_once('=') {
            // The first occurrence of a name wins, as in PHP.
            let key = ArrayKey::bytes(k.trim().as_bytes().to_vec());
            if arr.get(&key).is_none() {
                arr.insert(key, Value::bytes(url_decode(v.trim())));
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

//! Supervised HTTP service.
//!
//! The supervisor owns the listening socket, the clients, and a fixed set of worker processes.
//! It never runs PHP. Each worker executes one request at a time. A request that has been handed
//! to a worker is never sent to another one, whatever happens: it may already have had effects.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::capability::Capabilities;
use crate::codecache::{CodeCache, CodeCacheMode};
use crate::http::{
    BodyShare, ConnectionSlot, Framing, HttpConn, HttpServerConfig, REQUEST_READ_DEADLINE,
    RequestEnv, RequestReadResult, prepare_session_dir, read_http_request_from, response_head,
    write_error,
};
use crate::ini::IniSettings;
use crate::ipc::{self, End, WorkerConfig};
use crate::vm::startup::StartupConfig;

/// Time a worker has beyond the request's own limit to run shutdown functions and report. After
/// that it is presumed blocked in a native call and killed.
const BACKSTOP_GRACE: Duration = Duration::from_secs(3);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
/// A client that accepts no data for this long is treated as gone.
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time an idle worker has to exit after its socket closes.
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
/// Unexpected worker exits tolerated per window before restarts are delayed.
const CRASH_BURST: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(10);
const MAX_RESTART_DELAY: Duration = Duration::from_secs(10);
const MANAGER_TICK: Duration = Duration::from_millis(50);
/// Idle HTTP/1.1 keep-alive connections are closed after this long without a new request.
const KEEPALIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum parked idle keep-alive connections held by the `poll(2)` loop.
const MAX_IDLE_KEEPALIVE: usize = 256;
/// Maximum sequential requests served on one HTTP/1.1 keep-alive connection before closing.
const MAX_KEEPALIVE_REQUESTS: u32 = 10_000;
/// Idle client handler threads wait this long for another connection before exiting.
const CLIENT_THREAD_IDLE: Duration = Duration::from_secs(2);

/// Settings of the supervised service.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub http: HttpServerConfig,
    pub workers: usize,
    /// Requests allowed to wait for a worker.
    pub queue: usize,
    pub queue_timeout: Duration,
    pub request_timeout: Duration,
    pub max_requests: u64,
    pub worker_memory: usize,
    pub drain_timeout: Duration,
    pub display_errors: bool,
    pub worker_header: bool,
    pub access_log: bool,
    pub ini: IniSettings,
    pub caps: Capabilities,
    pub code_cache: CodeCacheMode,
    pub startup: StartupConfig,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            http: HttpServerConfig::default(),
            workers: std::thread::available_parallelism().map_or(2, |n| n.get().min(8)),
            queue: 64,
            queue_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            max_requests: 1000,
            worker_memory: 1 << 30,
            drain_timeout: Duration::from_secs(30),
            display_errors: false,
            worker_header: false,
            access_log: true,
            ini: IniSettings::default(),
            caps: Capabilities::classic(),
            code_cache: CodeCacheMode::Off,
            startup: StartupConfig::default(),
        }
    }
}

/// Write one line to the service log (standard error).
fn log(msg: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let ts = crate::date::utc_date("Y-m-d\\TH:i:s\\Z", now);
    // One write per line keeps concurrent lines whole.
    let _ = io::stderr().write_all(format!("[{ts}] {msg}\n").as_bytes());
}

/// Control characters escaped, so that nothing a client sends can forge log lines.
fn loggable(s: &str) -> String {
    s.chars().take(2048).flat_map(char::escape_debug).collect()
}

struct Worker {
    id: u64,
    generation: u64,
    child: Child,
    reader: BufReader<UnixStream>,
    served: u64,
}

/// Why a request got no worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    QueueFull,
    QueueTimeout,
    ClientGone,
    Stopping,
}

#[derive(Default)]
struct PoolState {
    idle: Vec<Worker>,
    /// Workers that exist: idle, busy, or starting.
    total: usize,
    /// Requests waiting for a worker, first come first served.
    waiting: VecDeque<(u64, Arc<Condvar>)>,
    next_ticket: u64,
    generation: u64,
    env: RequestEnv,
    startup: StartupConfig,
    crashes: VecDeque<Instant>,
    stopping: bool,
}

#[derive(Debug, Default)]
struct Stats {
    requests: AtomicU64,
    refused: AtomicU64,
    crashes: AtomicU64,
    killed: AtomicU64,
    retired: AtomicU64,
    started: AtomicU64,
}

struct IdleConn {
    stream: TcpStream,
    remote_addr: String,
    requests_served: u32,
    expires: Instant,
}

/// Parks idle HTTP/1.1 keep-alive sockets in one `poll(2)` thread so they hold neither a client
/// thread nor a `ConnectionSlot`, and close immediately on drain or idle timeout.
struct IdlePool {
    incoming: Mutex<Vec<IdleConn>>,
    wake: Mutex<UnixStream>,
}

impl IdlePool {
    fn new() -> io::Result<(Self, UnixStream)> {
        let (tx, rx) = UnixStream::pair()?;
        tx.set_nonblocking(true)?;
        rx.set_nonblocking(true)?;
        Ok((
            Self {
                incoming: Mutex::new(Vec::new()),
                wake: Mutex::new(tx),
            },
            rx,
        ))
    }

    fn park(&self, stream: TcpStream, remote_addr: String, requests_served: u32) {
        let mut q = self.incoming.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= MAX_IDLE_KEEPALIVE {
            q.remove(0);
        }
        q.push(IdleConn {
            stream,
            remote_addr,
            requests_served,
            expires: Instant::now() + KEEPALIVE_IDLE_TIMEOUT,
        });
        drop(q);
        self.wake();
    }

    fn wake(&self) {
        if let Ok(mut tx) = self.wake.lock() {
            let _ = tx.write(&[1u8]);
        }
    }
}

#[derive(Default)]
struct ClientQueue {
    jobs: VecDeque<(ConnectionSlot, HttpConn)>,
    idle_threads: usize,
    stopping: bool,
}

/// Bounded pool of reusable client handler threads (avoids spawning a thread per request).
#[derive(Default)]
struct ClientPool {
    queue: Mutex<ClientQueue>,
    ready: Condvar,
}

struct Service {
    config: ServiceConfig,
    state: Mutex<PoolState>,
    changed: Condvar,
    stats: Stats,
    accepting: AtomicBool,
    /// Connections currently handling a request (excludes parked idle keep-alive sockets).
    active: AtomicU64,
    idle_pool: IdlePool,
    client_pool: ClientPool,
}

fn describe_exit(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(101), _) => "engine panic (exit code 101)".to_string(),
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(6)) => "signal 6 (abort: stack overflow or memory ceiling)".to_string(),
        (None, Some(sig)) => format!("signal {sig}"),
        (None, None) => "unknown status".to_string(),
    }
}

impl Service {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        // Every critical section leaves the state consistent, even if a thread panicked.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // --- Worker lifecycle ---

    fn spawn_worker(
        &self,
        id: u64,
        generation: u64,
        env: RequestEnv,
        startup: StartupConfig,
    ) -> io::Result<Worker> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(crate::worker::WORKER_ARG)
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if self.config.caps.is_restricted() {
            // Not just hidden from getenv(): the worker never has the other variables.
            cmd.env_clear();
            cmd.envs(std::env::vars_os().filter(|(k, _)| {
                k.to_str()
                    .is_some_and(|k| k == "TMPDIR" || self.config.caps.may_read_env(k))
            }));
        }
        let mut child = cmd.spawn()?;
        // The parent's copy of `theirs` closes with `cmd`; a dead worker then reads as EOF.
        drop(cmd);
        let mut socket = ours;
        let setup = (|| {
            socket.set_read_timeout(Some(STARTUP_TIMEOUT))?;
            socket.set_write_timeout(Some(STARTUP_TIMEOUT))?;
            let cfg = ipc::encode_config(&WorkerConfig {
                env,
                max_body: self.config.http.max_body,
                memory: self.config.worker_memory,
                code_cache: self.config.code_cache.clone(),
                startup,
            });
            ipc::write_frame(&mut socket, ipc::TAG_CONFIG, &cfg)?;
            match ipc::read_frame(&mut socket, 16 * ipc::MAX_CHUNK)? {
                Some((ipc::TAG_READY, notes)) => Ok(notes),
                _ => Err(io::Error::other("worker did not become ready")),
            }
        })();
        let notes = match setup {
            Ok(notes) => notes,
            Err(e) => {
                let _ = child.kill();
                let status = child.wait()?;
                return Err(io::Error::other(format!("{e} ({})", describe_exit(status))));
            }
        };
        self.stats.started.fetch_add(1, Ordering::Relaxed);
        log(&format!("worker={id} pid={} started", child.id()));
        for note in String::from_utf8_lossy(&notes).lines() {
            log(&format!("worker={id} {}", loggable(note)));
        }
        Ok(Worker {
            id,
            generation,
            child,
            reader: BufReader::with_capacity(64 * 1024, socket),
            served: 0,
        })
    }

    /// Let an idle worker exit by closing its socket; kill it if it does not.
    fn stop_worker(&self, worker: Worker, reason: &str) {
        let Worker {
            id,
            mut child,
            reader,
            served,
            ..
        } = worker;
        drop(reader);
        let deadline = Instant::now() + EXIT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
        self.stats.retired.fetch_add(1, Ordering::Relaxed);
        log(&format!(
            "worker={id} pid={} retired after {served} requests: {reason}",
            child.id()
        ));
    }

    /// Account for a worker that no longer exists.
    fn worker_gone(&self, crashed: bool) {
        let mut st = self.lock();
        st.total -= 1;
        if crashed {
            st.crashes.push_back(Instant::now());
        }
        self.changed.notify_all();
    }

    /// Kill and reap a worker in an unknown state.
    fn discard(&self, mut worker: Worker, why: &str) {
        let _ = worker.child.kill();
        let status = worker
            .child
            .wait()
            .map_or_else(|e| e.to_string(), describe_exit);
        log(&format!(
            "worker={} pid={} lost after {} requests: {why}; {status}",
            worker.id,
            worker.child.id(),
            worker.served
        ));
        self.worker_gone(true);
    }

    /// Return a worker after a request, or replace it.
    fn release(&self, worker: Worker, retire: Option<String>) {
        let retire = retire.or_else(|| {
            (worker.served >= self.config.max_requests).then(|| "request quota".to_string())
        });
        let mut st = self.lock();
        let retire = retire.or_else(|| {
            (worker.generation != st.generation).then(|| "superseded generation".to_string())
        });
        match retire {
            None => {
                st.idle.push(worker);
                if let Some((_, cv)) = st.waiting.front() {
                    cv.notify_one();
                }
            }
            Some(reason) => {
                drop(st);
                self.stop_worker(worker, &reason);
                self.worker_gone(false);
            }
        }
    }

    /// Wait for a worker in arrival order.
    fn acquire(&self, client: &TcpStream) -> Result<Worker, Refused> {
        let deadline = Instant::now() + self.config.queue_timeout;
        let mut st = self.lock();
        if st.stopping {
            return Err(Refused::Stopping);
        }
        if st.waiting.is_empty() && !st.idle.is_empty() {
            if client_gone(client) {
                return Err(Refused::ClientGone);
            }
            return Ok(st.idle.pop().expect("idle worker"));
        }
        if st.idle.is_empty() && st.waiting.len() >= self.config.queue {
            return Err(Refused::QueueFull);
        }
        let ticket = st.next_ticket;
        st.next_ticket += 1;
        let mine = Arc::new(Condvar::new());
        st.waiting.push_back((ticket, Arc::clone(&mine)));
        let outcome = loop {
            if st.stopping {
                break Err(Refused::Stopping);
            }
            if st.waiting.front().is_some_and(|w| w.0 == ticket) && !st.idle.is_empty() {
                // Checked last, when the request is about to start.
                if client_gone(client) {
                    break Err(Refused::ClientGone);
                }
                break Ok(st.idle.pop().expect("idle worker"));
            }
            let now = Instant::now();
            if now >= deadline {
                break Err(Refused::QueueTimeout);
            }
            let wait = (deadline - now).min(Duration::from_millis(500));
            let (guard, timeout) = mine
                .wait_timeout(st, wait)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout.timed_out() && client_gone(client) {
                break Err(Refused::ClientGone);
            }
        };
        st.waiting.retain(|w| w.0 != ticket);
        if !st.idle.is_empty()
            && let Some((_, cv)) = st.waiting.front()
        {
            cv.notify_one();
        }
        outcome
    }

    // --- Requests ---

    fn handle_client(&self, mut conn: HttpConn) {
        let _ = conn.stream().set_nodelay(true);
        let _ = conn.stream().set_write_timeout(Some(CLIENT_WRITE_TIMEOUT));
        let max_body = self.config.http.max_body;
        loop {
            let mut share = BodyShare::new(&self.config.http);
            let mut request = match read_http_request_from(&mut conn, max_body, &mut share) {
                RequestReadResult::Ok(r) => r,
                RequestReadResult::Error(code, msg) => {
                    write_error(conn.stream_mut(), code, msg, false);
                    return;
                }
                RequestReadResult::Closed => return,
            };
            let arrived = Instant::now();
            let seq = self.stats.requests.fetch_add(1, Ordering::Relaxed) + 1;
            // Without the query string, which often carries secrets.
            let what = format!("{} {}", loggable(&request.method), loggable(&request.path));
            let is_head = request.method == "HEAD";
            let can_keep_alive = request.wants_keep_alive()
                && conn.requests_served + 1 < MAX_KEEPALIVE_REQUESTS
                && self.accepting.load(Ordering::SeqCst);
            let frame = ipc::encode_request(seq, &request);
            // It is in the frame now. Requests can wait long, so one copy has to do.
            request.body = Vec::new();

            let mut worker = loop {
                let mut w = match self.acquire(conn.stream()) {
                    Ok(w) => w,
                    Err(refused) => {
                        self.stats.refused.fetch_add(1, Ordering::Relaxed);
                        log(&format!("req={seq} \"{what}\" not started: {refused:?}"));
                        if refused != Refused::ClientGone {
                            write_error(conn.stream_mut(), 503, "Service Unavailable", is_head);
                        }
                        return;
                    }
                };
                let _ = w.reader.get_ref().set_write_timeout(Some(STARTUP_TIMEOUT));
                // A worker acts only on complete frames, so if this write fails the request cannot
                // have started and another worker may take it.
                match ipc::write_frame(w.reader.get_mut(), ipc::TAG_REQUEST, &frame) {
                    Ok(()) => break w,
                    Err(e) => self.discard(w, &format!("did not accept a request: {e}")),
                }
            };
            drop(frame);
            drop(share);
            let started = Instant::now();
            worker.served += 1;
            let mut relay = Relay {
                client: conn.stream_mut(),
                http10: request.protocol == "HTTP/1.0",
                is_head,
                want_keep_alive: can_keep_alive,
                kept_alive: false,
                worker_header: self
                    .config
                    .worker_header
                    .then(|| format!("{}:{}", worker.id, worker.child.id())),
                framing: None,
                status: 0,
                sent: 0,
                client_ok: true,
            };
            let deadline = started + self.config.request_timeout + BACKSTOP_GRACE;
            let outcome = relay.run(&mut worker, seq, deadline);
            let (status, sent, answered, kept_alive, client_ok) = (
                relay.status,
                relay.sent,
                relay.framing.is_some(),
                relay.kept_alive,
                relay.client_ok,
            );
            let aborted = !client_ok;
            let id = worker.id;
            let pid = worker.child.id();
            let mut clean = false;
            let detail = match outcome {
                Ok(end) => {
                    clean = true;
                    let mut d = format!("peak={}", end.completion.peak_memory);
                    if let Some(l) = end.completion.limit {
                        d.push_str(&format!(" limit={l:?}"));
                    }
                    self.release(worker, end.retire);
                    d
                }
                Err(e) => {
                    let blocked = is_timeout(&e);
                    let (code, text, why) = if blocked {
                        self.stats.killed.fetch_add(1, Ordering::Relaxed);
                        (
                            504,
                            "Gateway Timeout",
                            "killed: no answer in time".to_string(),
                        )
                    } else {
                        self.stats.crashes.fetch_add(1, Ordering::Relaxed);
                        (
                            502,
                            "Bad Gateway",
                            format!("died during request {seq}: {e}"),
                        )
                    };
                    self.discard(worker, &why);
                    if !answered {
                        write_error(conn.stream_mut(), code, text, is_head);
                    }
                    // Otherwise the response stays visibly incomplete: closing without the final
                    // chunk, or short of Content-Length, tells the client not to trust it.
                    format!("failed={code}")
                }
            };
            if self.config.access_log {
                log(&format!(
                    "req={seq} worker={id} pid={pid} \"{what}\" status={status} bytes={sent} \
                     queue_us={} run_us={} {detail}{}",
                    (started - arrived).as_micros(),
                    started.elapsed().as_micros(),
                    if aborted { " client=gone" } else { "" }
                ));
            }
            conn.requests_served += 1;
            if !(clean && kept_alive && client_ok && self.accepting.load(Ordering::SeqCst)) {
                return;
            }
            if conn.has_buffered_bytes() {
                continue;
            }
            match conn.peek_ready() {
                Some(true) => continue,
                Some(false) => return,
                None => {
                    let (stream, remote_addr, served) = conn.into_parts();
                    self.idle_pool.park(stream, remote_addr, served);
                    return;
                }
            }
        }
    }

    // --- Management ---

    /// Time to wait before starting another worker, given recent crashes.
    fn restart_delay(st: &mut PoolState) -> Duration {
        let now = Instant::now();
        while st
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW)
        {
            st.crashes.pop_front();
        }
        let excess = st.crashes.len().saturating_sub(CRASH_BURST);
        let Some(last) = st.crashes.back().filter(|_| excess > 0) else {
            return Duration::ZERO;
        };
        let delay = Duration::from_millis(100 << excess.min(7)).min(MAX_RESTART_DELAY);
        delay.saturating_sub(now.duration_since(*last))
    }

    /// Keep the pool at its size. Runs on the thread that must outlive every worker, because
    /// workers die with the thread that spawned them.
    fn manage(self: &Arc<Self>, listener_addr: std::net::SocketAddr) -> bool {
        let mut next_id = 1;
        let mut throttled = false;
        loop {
            if cuaphp_os::terminate_requests() > 0 {
                return self.drain(listener_addr);
            }
            if cuaphp_os::take_reload_request() {
                self.reload();
            }
            self.reap_idle();
            let mut st = self.lock();
            if st.total < self.config.workers {
                let delay = Self::restart_delay(&mut st);
                if delay.is_zero() {
                    throttled = false;
                    st.total += 1;
                    let generation = st.generation;
                    let (env, startup) = (st.env.clone(), st.startup.clone());
                    drop(st);
                    let id = next_id;
                    next_id += 1;
                    match self.spawn_worker(id, generation, env, startup) {
                        Ok(w) => self.release(w, None),
                        Err(e) => {
                            log(&format!("worker={id} failed to start: {e}"));
                            self.worker_gone(true);
                        }
                    }
                    continue;
                }
                if !throttled {
                    throttled = true;
                    log(&format!(
                        "restarts limited: {} workers lost in {}s, next start in {}ms",
                        st.crashes.len(),
                        CRASH_WINDOW.as_secs(),
                        delay.as_millis()
                    ));
                }
            }
            drop(
                self.changed
                    .wait_timeout(st, MANAGER_TICK)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }

    /// Remove idle workers that died on their own.
    fn reap_idle(&self) {
        let mut dead = Vec::new();
        let mut st = self.lock();
        let mut i = 0;
        while i < st.idle.len() {
            match st.idle[i].child.try_wait() {
                Ok(None) => i += 1,
                _ => dead.push(st.idle.swap_remove(i)),
            }
        }
        drop(st);
        for w in dead {
            self.stats.crashes.fetch_add(1, Ordering::Relaxed);
            self.discard(w, "died while idle");
        }
    }

    /// Switch to the current target of the document root if its entry script compiles. Running
    /// requests finish on the generation they started with.
    fn reload(&self) {
        let (env, startup) = match resolve_generation(&self.config).and_then(|next| {
            check_generation(&next.0)?;
            Ok(next)
        }) {
            Ok(next) => next,
            Err(e) => {
                log(&format!(
                    "reload rejected, keeping the current generation: {e}"
                ));
                return;
            }
        };
        let mut st = self.lock();
        st.generation += 1;
        log(&format!(
            "generation {} active: {}",
            st.generation,
            env.doc_root.display()
        ));
        st.env = env;
        st.startup = startup;
        let old = std::mem::take(&mut st.idle);
        drop(st);
        for w in old {
            self.stop_worker(w, "superseded generation");
            self.worker_gone(false);
        }
    }

    /// Stop accepting, let accepted requests finish, then stop the workers. True if nothing had
    /// to be cut short.
    fn drain(&self, listener_addr: std::net::SocketAddr) -> bool {
        log("draining: no new connections");
        self.accepting.store(false, Ordering::SeqCst);
        // Close parked idle keep-alive connections immediately so they never stall drain.
        self.idle_pool.wake();
        // Wake the accept loop so that it closes the listening socket.
        let mut wake = listener_addr;
        if wake.ip().is_unspecified() {
            wake.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        let deadline = Instant::now() + self.config.drain_timeout;
        while self.active.load(Ordering::SeqCst) > 0
            && Instant::now() < deadline
            && cuaphp_os::terminate_requests() < 2
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.idle_pool
            .incoming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        {
            let mut cq = self
                .client_pool
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cq.stopping = true;
            self.client_pool.ready.notify_all();
        }
        let left = self.active.load(Ordering::SeqCst);
        let idle = {
            let mut st = self.lock();
            st.stopping = true;
            self.changed.notify_all();
            for (_, cv) in &st.waiting {
                cv.notify_one();
            }
            std::mem::take(&mut st.idle)
        };
        for w in idle {
            self.stop_worker(w, "service stopping");
        }
        let s = &self.stats;
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        log(&format!(
            "stopped: requests={} refused={} crashes={} killed={} workers_started={} \
             unfinished={left}",
            get(&s.requests),
            get(&s.refused),
            get(&s.crashes),
            get(&s.killed),
            get(&s.started)
        ));
        // Busy workers of unfinished requests die with this process (parent-death signal).
        left == 0
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Whether the client closed its connection (it has nothing more to send, so any readable event
/// is the end of the stream).
fn client_gone(client: &TcpStream) -> bool {
    if client.set_nonblocking(true).is_err() {
        return true;
    }
    let gone = match client.peek(&mut [0]) {
        Ok(n) => n == 0,
        Err(e) => e.kind() != io::ErrorKind::WouldBlock,
    };
    client.set_nonblocking(false).is_err() || gone
}

/// Copies one response from a worker to the client.
struct Relay<'a> {
    client: &'a mut TcpStream,
    http10: bool,
    is_head: bool,
    want_keep_alive: bool,
    kept_alive: bool,
    worker_header: Option<String>,
    /// Set once the head has been sent.
    framing: Option<Framing>,
    status: u16,
    sent: u64,
    client_ok: bool,
}

fn close_on_status(status: u16) -> bool {
    matches!(status, 400 | 413 | 431 | 501 | 502 | 503 | 504 | 505)
}

fn script_requests_close(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("connection")
            && v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close"))
    })
}

impl Relay<'_> {
    fn run(&mut self, worker: &mut Worker, seq: u64, deadline: Instant) -> io::Result<End> {
        loop {
            if worker.reader.buffer().is_empty() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                worker.reader.get_ref().set_read_timeout(Some(left))?;
            }
            let Some((tag, payload)) = ipc::read_frame(&mut worker.reader, 16 * ipc::MAX_CHUNK)?
            else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            let was_ok = self.client_ok;
            match tag {
                ipc::TAG_FULL if self.framing.is_none() => {
                    let full = ipc::decode_full(&payload)?;
                    self.send_full(full.head, &full.body);
                    return Ok(full.end);
                }
                ipc::TAG_HEAD if self.framing.is_none() => {
                    self.send_head(ipc::decode_head(&payload)?);
                }
                ipc::TAG_BODY if self.framing.is_some() => self.send_body(&payload),
                ipc::TAG_LOG => log(&format!(
                    "worker={} req={seq} {}",
                    worker.id,
                    String::from_utf8_lossy(&payload)
                        .trim_end()
                        .replace('\n', "\n    ")
                )),
                ipc::TAG_END if self.framing.is_some() => {
                    let end = ipc::decode_end(&payload)?;
                    if self.framing == Some(Framing::Chunked) && !self.is_head {
                        self.write(b"0\r\n\r\n");
                    }
                    return Ok(end);
                }
                _ => return Err(io::Error::other("protocol violation")),
            }
            if was_ok && !self.client_ok {
                // The script stops at its next output, unless it ignores aborts.
                ipc::write_frame(
                    worker.reader.get_mut(),
                    ipc::TAG_ABORT,
                    &ipc::encode_seq(seq),
                )?;
            }
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        if self.client_ok && self.client.write_all(bytes).is_err() {
            self.client_ok = false;
        }
    }

    fn send_full(&mut self, mut head: ipc::Head, body: &[u8]) {
        if let Some(w) = self.worker_header.take() {
            head.headers.push(("X-CuaPHP-Worker".to_string(), w));
        }
        let framing = if head.status < 200 || matches!(head.status, 204 | 304) {
            Framing::None
        } else {
            Framing::Length(head.length.unwrap_or(body.len()))
        };
        let keep_alive = self.want_keep_alive
            && framing != Framing::Close
            && !close_on_status(head.status)
            && !script_requests_close(&head.headers);
        self.framing = Some(framing);
        self.status = head.status;
        self.kept_alive = keep_alive;
        let mut out = response_head(head.status, &head.headers, framing, keep_alive);
        let send_body = !self.is_head && !body.is_empty() && framing != Framing::None;
        if send_body {
            out.extend_from_slice(body);
        }
        self.write(&out);
        if self.client_ok && send_body {
            self.sent += body.len() as u64;
        }
    }

    fn send_head(&mut self, mut head: ipc::Head) {
        if let Some(w) = self.worker_header.take() {
            head.headers.push(("X-CuaPHP-Worker".to_string(), w));
        }
        let framing = if head.status < 200 || matches!(head.status, 204 | 304) {
            Framing::None
        } else {
            match head.length {
                Some(n) => Framing::Length(n),
                None if self.http10 => Framing::Close,
                None => Framing::Chunked,
            }
        };
        let keep_alive = self.want_keep_alive
            && framing != Framing::Close
            && !close_on_status(head.status)
            && !script_requests_close(&head.headers);
        self.framing = Some(framing);
        self.status = head.status;
        self.kept_alive = keep_alive;
        let bytes = response_head(head.status, &head.headers, framing, keep_alive);
        self.write(&bytes);
    }

    fn send_body(&mut self, data: &[u8]) {
        if self.is_head || data.is_empty() || self.framing == Some(Framing::None) {
            return;
        }
        if self.framing == Some(Framing::Chunked) {
            let mut chunk = format!("{:x}\r\n", data.len()).into_bytes();
            chunk.extend_from_slice(data);
            chunk.extend_from_slice(b"\r\n");
            self.write(&chunk);
        } else {
            self.write(data);
        }
        if self.client_ok {
            self.sent += data.len() as u64;
        }
    }
}

/// Pin the application generation: symbolic links are resolved once, so requests of this
/// generation keep reading the same release after a link moves.
fn resolve_generation(config: &ServiceConfig) -> io::Result<(RequestEnv, StartupConfig)> {
    let real = |p: &Path| {
        fs::canonicalize(p).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))
    };
    let doc_root = real(&config.http.doc_root)?;
    let router = config.http.router.as_deref().map(real).transpose()?;
    let startup = StartupConfig {
        preload: config.startup.preload.as_deref().map(real).transpose()?,
        bootstrap: config.startup.bootstrap.as_deref().map(real).transpose()?,
        snapshot: config.startup.snapshot,
    };
    let mut caps = config.caps.clone();
    caps.allow_read(&doc_root);
    // The files themselves, not their directories: those may hold what scripts must not read.
    for file in [&startup.preload, &startup.bootstrap, &router]
        .into_iter()
        .flatten()
    {
        caps.allow_read(file);
    }
    let mut ini = config.ini.clone();
    if config.display_errors {
        ini.configure("display_errors", "1");
    }
    let env = RequestEnv {
        host: config.http.host.clone(),
        port: config.http.port,
        doc_root,
        router,
        session_dir: config.http.session_dir.clone(),
        ini,
        caps: Arc::new(caps),
        wall_time: Some(config.request_timeout),
        native_depth: None,
    };
    Ok((env, startup))
}

/// Compile the generation's entry script in a separate process.
fn check_generation(env: &RequestEnv) -> io::Result<()> {
    let entry: PathBuf = match &env.router {
        Some(r) => r.clone(),
        None => env.doc_root.join("index.php"),
    };
    if !entry.is_file() {
        return Ok(());
    }
    let out = Command::new(std::env::current_exe()?)
        .arg("-l")
        .arg(&entry)
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(io::Error::other(why))
}

/// Run the service until SIGTERM or SIGINT. SIGHUP reloads the application.
pub fn run_service(mut config: ServiceConfig) -> Result<(), String> {
    let bind_addr = format!("{}:{}", config.http.host, config.http.port);
    let listener =
        TcpListener::bind(&bind_addr).map_err(|e| format!("Failed to bind {bind_addr}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    config.http.port = addr.port();
    prepare_session_dir(&config.http.session_dir).map_err(|e| e.to_string())?;
    let session_dir = fs::canonicalize(&config.http.session_dir).map_err(|e| e.to_string())?;
    config.http.session_dir = session_dir;
    let (env, startup) = resolve_generation(&config).map_err(|e| e.to_string())?;
    let cache = CodeCache::open(&config.code_cache, &env.ini, &env.caps);
    if let Some(cache) = cache.map_err(|e| e.to_string())? {
        cache.trim();
    }
    cuaphp_os::install_service_signals().map_err(|e| e.to_string())?;
    log(&format!(
        "cuaPHP {} listening on http://{addr} root={} workers={} profile={}",
        env!("CARGO_PKG_VERSION"),
        env.doc_root.display(),
        config.workers,
        if config.caps.is_restricted() {
            "restricted"
        } else {
            "classic"
        }
    ));

    let (idle_pool, wake_rx) = IdlePool::new().map_err(|e| e.to_string())?;
    let service = Arc::new(Service {
        config,
        state: Mutex::new(PoolState {
            env,
            startup,
            ..PoolState::default()
        }),
        changed: Condvar::new(),
        stats: Stats::default(),
        accepting: AtomicBool::new(true),
        active: AtomicU64::new(0),
        idle_pool,
        client_pool: ClientPool::default(),
    });
    let poller = Arc::clone(&service);
    std::thread::Builder::new()
        .name("idle-poll".to_string())
        .spawn(move || idle_poll_loop(&poller, wake_rx))
        .map_err(|e| e.to_string())?;
    let acceptor = Arc::clone(&service);
    std::thread::Builder::new()
        .name("accept".to_string())
        .spawn(move || accept_loop(&acceptor, &listener))
        .map_err(|e| e.to_string())?;
    if service.manage(addr) {
        Ok(())
    } else {
        Err("stopped with unfinished requests".to_string())
    }
}

/// Decrements the active connection count when its request finishes, even by panic.
struct ActiveGuard<'a>(&'a Service);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Service {
    fn dispatch_connection(self: &Arc<Self>, mut conn: HttpConn) {
        if !self.accepting.load(Ordering::SeqCst) {
            return;
        }
        let Some(slot) = ConnectionSlot::acquire() else {
            self.stats.refused.fetch_add(1, Ordering::Relaxed);
            let _ = conn
                .stream()
                .set_write_timeout(Some(Duration::from_millis(100)));
            write_error(conn.stream_mut(), 503, "Service Unavailable", false);
            return;
        };
        self.active.fetch_add(1, Ordering::SeqCst);
        let mut cq = self
            .client_pool
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !cq.stopping && cq.idle_threads > cq.jobs.len() {
            cq.jobs.push_back((slot, conn));
            self.client_pool.ready.notify_one();
            return;
        }
        drop(cq);
        let svc = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("client".to_string())
            .stack_size(256 * 1024)
            .spawn(move || svc.client_thread_loop(slot, conn));
        if spawned.is_err() {
            self.active.fetch_sub(1, Ordering::SeqCst);
            log("cannot start a connection thread");
        }
    }

    fn client_thread_loop(self: Arc<Self>, first_slot: ConnectionSlot, first_conn: HttpConn) {
        let mut current = Some((first_slot, first_conn));
        while let Some((slot, conn)) = current.take() {
            {
                let _guard = ActiveGuard(&self);
                let _slot = slot;
                self.handle_client(conn);
            }
            let mut cq = self
                .client_pool
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(next) = cq.jobs.pop_front() {
                    current = Some(next);
                    break;
                }
                if cq.stopping {
                    return;
                }
                cq.idle_threads += 1;
                let (guard, timeout) = self
                    .client_pool
                    .ready
                    .wait_timeout(cq, CLIENT_THREAD_IDLE)
                    .unwrap_or_else(|e| e.into_inner());
                cq = guard;
                cq.idle_threads -= 1;
                if let Some(next) = cq.jobs.pop_front() {
                    current = Some(next);
                    break;
                }
                if timeout.timed_out() || cq.stopping {
                    return;
                }
            }
        }
    }
}

/// Multiplexes parked idle keep-alive sockets using `cuaphp_os::poll_readable`.
fn idle_poll_loop(service: &Arc<Service>, mut wake_rx: UnixStream) {
    let mut conns: Vec<IdleConn> = Vec::new();
    let mut drain_buf = [0u8; 64];
    loop {
        {
            let mut inc = service
                .idle_pool
                .incoming
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            conns.append(&mut inc);
        }
        if !service.accepting.load(Ordering::SeqCst) {
            conns.clear();
            return;
        }
        let now = Instant::now();
        conns.retain(|c| c.expires > now);
        while conns.len() > MAX_IDLE_KEEPALIVE {
            conns.remove(0);
        }
        let timeout = conns
            .iter()
            .map(|c| c.expires.saturating_duration_since(now))
            .min()
            .unwrap_or(Duration::from_millis(200))
            .min(Duration::from_millis(200));

        let mut fds = Vec::with_capacity(1 + conns.len());
        fds.push(wake_rx.as_fd());
        for c in &conns {
            fds.push(c.stream.as_fd());
        }
        let ready = match cuaphp_os::poll_readable(&fds, timeout) {
            Ok(r) => r,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        drop(fds);

        let mut woke_pipe = false;
        let mut ready_conns = Vec::new();
        for idx in ready {
            if idx == 0 {
                woke_pipe = true;
            } else {
                ready_conns.push(idx - 1);
            }
        }
        if woke_pipe {
            while wake_rx.read(&mut drain_buf).is_ok_and(|n| n > 0) {}
        }
        // Remove ready connections in descending index order so `swap_remove` stays valid.
        ready_conns.sort_unstable();
        for idx in ready_conns.into_iter().rev() {
            let idle = conns.swap_remove(idx);
            let expires = idle.expires;
            let conn = HttpConn::from_parts(idle.stream, idle.remote_addr, idle.requests_served);
            match conn.peek_ready() {
                Some(true) => service.dispatch_connection(conn),
                Some(false) => {}
                None => {
                    let (stream, remote_addr, requests_served) = conn.into_parts();
                    conns.push(IdleConn {
                        stream,
                        remote_addr,
                        requests_served,
                        expires,
                    });
                }
            }
        }
    }
}

fn accept_loop(service: &Arc<Service>, listener: &TcpListener) {
    loop {
        let accepted = listener.accept();
        if !service.accepting.load(Ordering::SeqCst) {
            return;
        }
        let client = match accepted {
            Ok((c, _)) => c,
            Err(_) => {
                // Usually out of descriptors: give running requests time to free some.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        let _ = client.set_read_timeout(Some(REQUEST_READ_DEADLINE));
        service.dispatch_connection(HttpConn::new(client));
    }
}

//! Worker process: executes one request at a time, each in a new VM.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use crate::budget::LimitKind;
use crate::cli::{PHP_NATIVE_DEPTH, PHP_STACK, on_php_stack};
use crate::codecache::CodeCache;
use crate::host::Host;
use crate::http::{Completion, Request, execute_request, request_vm};
use crate::ipc::{self, End, WorkerConfig};
use crate::vm::startup::Startup;

/// Hidden first argument that starts a worker. Its socket is standard input.
pub(crate) const WORKER_ARG: &str = "__cphp-worker";

/// Rust memory a request may leave behind in the worker before it is replaced.
const MAX_RETAINED: isize = 16 * 1024 * 1024;
const MAX_CONTROL_FRAME: usize = 16 * 1024 * 1024;

pub(crate) fn run_worker() -> i32 {
    match serve() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("cphp worker {}: {e}", std::process::id());
            1
        }
    }
}

fn serve() -> io::Result<()> {
    // Only the supervisor's socket and the standard streams are inherited: every descriptor the
    // standard library opens is close-on-exec.
    let mut socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    cuaphp_os::die_with_parent()?;
    cuaphp_os::ignore_terminal_signals()?;
    let Some((ipc::TAG_CONFIG, payload)) = ipc::read_frame(&mut socket, MAX_CONTROL_FRAME)? else {
        return Err(io::Error::other("not started by a cphp supervisor"));
    };
    let mut config = ipc::decode_config(&payload)?;
    config.env.native_depth = Some(PHP_NATIVE_DEPTH);
    let ceiling = config.memory.saturating_add(PHP_STACK) as u64;
    cuaphp_os::limit_process(cuaphp_os::Resource::AddressSpace, ceiling)?;
    cuaphp_os::limit_process(cuaphp_os::Resource::OpenFiles, 1024)?;

    // The reader thread sees "client gone" messages while PHP runs on the other one.
    let aborted = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel();
    let reader = socket.try_clone()?;
    let flag = Arc::clone(&aborted);
    let max_frame = config.max_body.saturating_add(1024 * 1024);
    std::thread::Builder::new()
        .name("control".to_string())
        .spawn(move || read_control(reader, max_frame, &flag, &tx))?;
    on_php_stack(move || run_requests(socket, &config, &rx, &aborted))
}

fn read_control(
    mut socket: UnixStream,
    max_frame: usize,
    aborted: &AtomicU64,
    requests: &mpsc::Sender<(u64, Request)>,
) {
    // Returning drops the sender, which ends the worker once the current request is done.
    while let Ok(Some((tag, payload))) = ipc::read_frame(&mut socket, max_frame) {
        match tag {
            ipc::TAG_REQUEST => {
                let Ok(r) = ipc::decode_request(&payload) else {
                    return;
                };
                if requests.send(r).is_err() {
                    return;
                }
            }
            ipc::TAG_ABORT => {
                if let Ok(seq) = ipc::decode_seq(&payload) {
                    aborted.store(seq, Ordering::Release);
                }
            }
            _ => return,
        }
    }
}

fn run_requests(
    mut socket: UnixStream,
    config: &WorkerConfig,
    requests: &mpsc::Receiver<(u64, Request)>,
    aborted: &AtomicU64,
) -> io::Result<()> {
    let code_cache = CodeCache::open(&config.code_cache, &config.env.ini, &config.env.caps)?;
    let prepare = || {
        let new_vm = || request_vm(&config.env);
        Startup::prepare(&config.startup, code_cache.clone(), &new_vm)
    };
    // Compiled files are kept on purpose, up to a limit of their own.
    let memory = || {
        let cached = code_cache.as_ref().map_or(0, |c| c.bytes());
        cuaphp_os::thread_live_bytes() - isize::try_from(cached).unwrap_or(isize::MAX)
    };
    let mut startup = prepare();
    let mut baseline = memory();
    let notes = startup.notes.join("\n");
    ipc::write_frame(&mut socket, ipc::TAG_READY, notes.as_bytes())?;
    while let Ok((seq, request)) = requests.recv() {
        let mut host = WorkerHost {
            socket: &mut socket,
            seq,
            aborted,
        };
        if !startup.is_current() {
            // State prepared from files that have changed since is never used again.
            startup = prepare();
            baseline = memory();
            host.log(b"startup files changed, prepared again");
            for note in &startup.notes {
                host.log(note.as_bytes());
            }
        }
        let completion = execute_request(request, &config.env, &startup, &mut host);
        let end = End {
            completion,
            retire: retire_reason(&completion, memory() - baseline),
        };
        ipc::write_frame(&mut socket, ipc::TAG_END, &ipc::encode_end(&end))?;
        if end.retire.is_some() {
            break;
        }
    }
    Ok(())
}

/// A worker whose state cannot be vouched for does not take another request.
fn retire_reason(c: &Completion, retained: isize) -> Option<String> {
    if c.internal_error {
        return Some("internal engine error".to_string());
    }
    if c.limit == Some(LimitKind::Memory) {
        return Some("memory limit reached".to_string());
    }
    (retained > MAX_RETAINED).then(|| format!("{retained} bytes retained after a request"))
}

/// Sends a request's output to the supervisor as it is produced.
struct WorkerHost<'a> {
    socket: &'a mut UnixStream,
    seq: u64,
    aborted: &'a AtomicU64,
}

impl Host for WorkerHost<'_> {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.client_aborted() {
            return Ok(());
        }
        for chunk in bytes.chunks(ipc::MAX_CHUNK) {
            ipc::write_frame(self.socket, ipc::TAG_BODY, chunk)?;
        }
        Ok(())
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(ipc::MAX_CHUNK) {
            ipc::write_frame(self.socket, ipc::TAG_LOG, chunk)?;
        }
        Ok(())
    }

    fn log(&mut self, bytes: &[u8]) {
        let _ = self.write_stderr(bytes);
    }

    fn client_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire) == self.seq
    }

    fn begin_response(&mut self, status: u16, headers: &[(String, String)]) -> io::Result<()> {
        let head = ipc::encode_head(status, None, headers);
        ipc::write_frame(self.socket, ipc::TAG_HEAD, &head)
    }

    fn complete_response(
        &mut self,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
    ) -> io::Result<()> {
        let head = ipc::encode_head(status, Some(body.len()), headers);
        ipc::write_frame(self.socket, ipc::TAG_HEAD, &head)?;
        self.write_stdout(body)
    }
}

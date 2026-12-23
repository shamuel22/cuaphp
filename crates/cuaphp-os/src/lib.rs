//! Audited minimal FFI boundary to the Linux process services cuaPHP needs and `std` lacks:
//! per-thread allocation accounting, CPU clocks, resource limits, parent-death signals, and
//! termination signals.
//!
//! Contract: every function here is safe to call from any thread with any argument. No pointer,
//! descriptor, or other native resource crosses this boundary.

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
compile_error!("cuaphp-os only supports 64-bit Linux");

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::{CString, c_char, c_int, c_long, c_short, c_ulong};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

// --- Allocation accounting ---

thread_local! {
    // `const` initializers and no destructor: access never allocates and stays valid during
    // thread teardown, both required inside a global allocator.
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static CEILING: Cell<isize> = const { Cell::new(isize::MAX) };
}

/// The system allocator plus per-thread counters of live and peak bytes.
///
/// A VM runs on one thread, so the change in [`thread_live_bytes`] since a request started is
/// the Rust memory attributable to it. Memory allocated by native libraries is not counted.
pub struct CountingAllocator;

fn account(delta: isize) {
    let _ = LIVE.try_with(|live| {
        let now = live.get().wrapping_add(delta);
        live.set(now);
        let _ = PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}

/// Whether growing by `extra` bytes stays under the calling thread's ceiling.
fn admits(extra: usize) -> bool {
    let grown = LIVE
        .try_with(Cell::get)
        .unwrap_or(0)
        .saturating_add(isize::try_from(extra).unwrap_or(isize::MAX));
    grown <= CEILING.try_with(Cell::get).unwrap_or(isize::MAX)
}

/// Refuse allocations that would take this thread above `bytes` in [`thread_live_bytes`] terms.
///
/// This is the backstop behind the VM's own memory checks: a refused allocation is a null
/// pointer to `try_reserve` and terminates the process everywhere else, instead of letting one
/// runaway script take the machine down.
pub fn set_thread_memory_ceiling(bytes: Option<isize>) {
    CEILING.with(|c| c.set(bytes.unwrap_or(isize::MAX)));
}

// SAFETY: every method either returns null, which the `GlobalAlloc` contract allows for a
// failed allocation, or forwards to
// `System` with the caller's arguments unchanged, so the contract holds because it holds for
// `System`. `account` and `admits` neither allocate nor unwind.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !admits(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller upholds the contract of `alloc`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            account(layout.size() as isize);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !admits(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller upholds the contract of `alloc_zeroed`.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            account(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, that is from `System`, with this `layout`.
        unsafe { System.dealloc(ptr, layout) };
        account(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() && !admits(new_size - layout.size()) {
            // The old block stays valid and owned by the caller, as `realloc` requires.
            return std::ptr::null_mut();
        }
        // SAFETY: `ptr` came from `System` with this `layout`; the caller guarantees `new_size`.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            account(new_size as isize - layout.size() as isize);
        }
        new
    }
}

/// Bytes allocated minus bytes freed by this thread (0 unless [`CountingAllocator`] is installed).
pub fn thread_live_bytes() -> isize {
    LIVE.with(Cell::get)
}

/// Highest value of [`thread_live_bytes`] since the last [`reset_thread_peak`].
pub fn thread_peak_bytes() -> isize {
    PEAK.with(Cell::get)
}

pub fn reset_thread_peak() {
    PEAK.with(|p| p.set(LIVE.with(Cell::get)));
}

// --- libc declarations (x86_64 and aarch64 Linux share these definitions) ---

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[repr(C)]
struct Rlimit {
    cur: u64,
    max: u64,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

const CLOCK_MONOTONIC: c_int = 1;
const CLOCK_THREAD_CPUTIME_ID: c_int = 3;
const RLIMIT_NOFILE: c_int = 7;
const RLIMIT_AS: c_int = 9;
const PR_SET_PDEATHSIG: c_int = 1;
const SIGHUP: c_int = 1;
const SIGINT: c_int = 2;
const SIGKILL: c_int = 9;
const SIGTERM: c_int = 15;
const SIG_ERR: usize = usize::MAX;
const POLLIN: c_short = 0x0001;
const POLLERR: c_short = 0x0008;
const POLLHUP: c_short = 0x0010;
const POLLNVAL: c_short = 0x0020;

unsafe extern "C" {
    fn clock_gettime(clock: c_int, ts: *mut Timespec) -> c_int;
    fn getrlimit(resource: c_int, rlim: *mut Rlimit) -> c_int;
    fn setrlimit(resource: c_int, rlim: *const Rlimit) -> c_int;
    fn prctl(option: c_int, arg2: c_ulong, arg3: c_ulong, arg4: c_ulong, arg5: c_ulong) -> c_int;
    fn signal(signum: c_int, handler: usize) -> usize;
    fn geteuid() -> u32;
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
}

// --- Clocks ---

/// Time since an arbitrary fixed point, unaffected by changes of the system clock.
pub fn monotonic_time() -> Duration {
    read_clock(CLOCK_MONOTONIC)
}

/// CPU time consumed by the calling thread.
pub fn thread_cpu_time() -> Duration {
    read_clock(CLOCK_THREAD_CPUTIME_ID)
}

fn read_clock(clock: c_int) -> Duration {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable `timespec` for the duration of the call.
    let rc = unsafe { clock_gettime(clock, &mut ts) };
    if rc != 0 {
        return Duration::ZERO;
    }
    Duration::new(
        ts.tv_sec.max(0) as u64,
        ts.tv_nsec.clamp(0, 999_999_999) as u32,
    )
}

// --- Process limits ---

/// Resource whose hard and soft limits can be lowered for the current process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// Total virtual address space, in bytes.
    AddressSpace,
    /// Number of open file descriptors.
    OpenFiles,
}

/// Lower a limit to `value` (never raises it). Applies to the whole process, irrevocably.
pub fn limit_process(resource: Resource, value: u64) -> std::io::Result<()> {
    let id = match resource {
        Resource::AddressSpace => RLIMIT_AS,
        Resource::OpenFiles => RLIMIT_NOFILE,
    };
    let mut cur = Rlimit { cur: 0, max: 0 };
    // SAFETY: `cur` is a valid, writable `rlimit` for the duration of the call.
    if unsafe { getrlimit(id, &mut cur) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let new = Rlimit {
        cur: value.min(cur.max),
        max: value.min(cur.max),
    };
    // SAFETY: `new` is a valid `rlimit`; the kernel copies it.
    if unsafe { setrlimit(id, &new) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Ask the kernel to kill this process when the thread that spawned it dies.
pub fn die_with_parent() -> std::io::Result<()> {
    // SAFETY: PR_SET_PDEATHSIG takes a signal number by value; the other arguments are unused.
    if unsafe { prctl(PR_SET_PDEATHSIG, SIGKILL as c_ulong, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Effective user ID of the process.
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { geteuid() }
}

/// Whether the process has write permission on `path`.
pub fn may_write(path: &Path) -> bool {
    const W_OK: c_int = 2;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string for the duration of the call.
    unsafe { access(c_path.as_ptr(), W_OK) == 0 }
}

// --- Signals ---

static TERMINATE: AtomicU32 = AtomicU32::new(0);
static RELOAD: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_signal(signum: c_int) {
    // Only lock-free atomics: async-signal-safe.
    match signum {
        SIGHUP => RELOAD.fetch_add(1, Ordering::SeqCst),
        _ => TERMINATE.fetch_add(1, Ordering::SeqCst),
    };
}

/// Count SIGTERM/SIGINT and SIGHUP instead of dying from them.
pub fn install_service_signals() -> std::io::Result<()> {
    let handler = on_signal as extern "C" fn(c_int) as usize;
    for sig in [SIGTERM, SIGINT, SIGHUP] {
        // SAFETY: `on_signal` has the signature `signal` expects, lives for the whole program,
        // and is async-signal-safe.
        if unsafe { signal(sig, handler) } == SIG_ERR {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Ignore SIGINT and SIGHUP, which a terminal delivers to the whole process group: only the
/// supervisor decides when a worker stops.
pub fn ignore_terminal_signals() -> std::io::Result<()> {
    const SIG_IGN: usize = 1;
    for sig in [SIGINT, SIGHUP] {
        // SAFETY: SIG_IGN is a valid disposition for these signals.
        if unsafe { signal(sig, SIG_IGN) } == SIG_ERR {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Number of termination requests received so far.
pub fn terminate_requests() -> u32 {
    TERMINATE.load(Ordering::SeqCst)
}

/// Consume pending reload requests; true if there was at least one.
pub fn take_reload_request() -> bool {
    RELOAD.swap(0, Ordering::SeqCst) > 0
}

// --- Readiness polling ---

/// Wait up to `timeout` for any descriptor in `fds` to become readable, hang up, or error.
/// Returns the indices of ready entries (empty on timeout or `EINTR`).
pub fn poll_readable(fds: &[BorrowedFd<'_>], timeout: Duration) -> std::io::Result<Vec<usize>> {
    if fds.is_empty() {
        return Ok(Vec::new());
    }
    let mut pfds: Vec<PollFd> = fds
        .iter()
        .map(|fd| PollFd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        })
        .collect();
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: `pfds` points to `pfds.len()` initialized `PollFd` structs valid for the call,
    // and every descriptor in `fds` is borrowed alive for the duration of `poll`.
    let rc = unsafe { poll(pfds.as_mut_ptr(), pfds.len() as c_ulong, ms) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            return Ok(Vec::new());
        }
        return Err(err);
    }
    if rc == 0 {
        return Ok(Vec::new());
    }
    let mask = POLLIN | POLLERR | POLLHUP | POLLNVAL;
    Ok(pfds
        .iter()
        .enumerate()
        .filter_map(|(i, p)| ((p.revents & mask) != 0).then_some(i))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOC: CountingAllocator = CountingAllocator;

    #[test]
    fn accounting_follows_alloc_realloc_and_free() {
        let base = thread_live_bytes();
        let mut v: Vec<u8> = Vec::with_capacity(1000);
        assert_eq!(thread_live_bytes() - base, 1000);
        v.reserve_exact(5000);
        assert_eq!(thread_live_bytes() - base, 5000);
        reset_thread_peak();
        drop(v);
        assert_eq!(thread_live_bytes(), base);
        assert_eq!(thread_peak_bytes() - base, 5000);
        let zeroed = vec![0u8; 77];
        assert_eq!(thread_live_bytes() - base, 77);
        drop(zeroed);
    }

    #[test]
    fn cpu_clock_ignores_sleep() {
        let start = thread_cpu_time();
        std::thread::sleep(Duration::from_millis(30));
        assert!(thread_cpu_time() - start < Duration::from_millis(20));
        let mut x = 1u64;
        while thread_cpu_time() - start < Duration::from_millis(5) {
            x = std::hint::black_box(x.wrapping_mul(31));
        }
    }

    #[test]
    fn limits_only_go_down() {
        limit_process(Resource::OpenFiles, 200).unwrap();
        limit_process(Resource::OpenFiles, 4000).unwrap();
        let limits = std::fs::read_to_string("/proc/self/limits").unwrap();
        let line = limits
            .lines()
            .find(|l| l.starts_with("Max open files"))
            .unwrap();
        assert_eq!(line.split_whitespace().nth(3), Some("200"));
    }

    #[test]
    fn poll_readable_wakes_on_data_and_eof() {
        use std::io::Write;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;

        let (mut tx, rx) = UnixStream::pair().unwrap();
        let ready = poll_readable(&[rx.as_fd()], Duration::from_millis(10)).unwrap();
        assert!(ready.is_empty());

        tx.write_all(b"x").unwrap();
        let ready = poll_readable(&[rx.as_fd()], Duration::from_millis(100)).unwrap();
        assert_eq!(ready, vec![0]);

        drop(tx);
        let ready = poll_readable(&[rx.as_fd()], Duration::from_millis(100)).unwrap();
        assert_eq!(ready, vec![0]);
    }
}

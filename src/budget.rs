//! Independent resource budgets of one VM run.
//!
//! The dispatch loop consults [`Meter`] at least every [`CHECK_INTERVAL`] instructions, which
//! covers backward jumps and calls, and immediately after instructions that can allocate a lot.
//! Waits are cut at the wall deadline. A call blocked inside a native library cannot be
//! interrupted from here; the service supervisor kills the worker in that case.

use std::time::{Duration, Instant};

/// Instructions between two periodic checks.
pub(crate) const CHECK_INTERVAL: u64 = 64;
/// Clocks are read once per this many instructions (they cost far more than a memory check).
const CLOCK_INTERVAL: u64 = 1024;
/// Extra time for shutdown functions after a time limit, like PHP's `hard_timeout`.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Extra memory for shutdown functions after the memory limit.
const SHUTDOWN_MEMORY: usize = 2 * 1024 * 1024;

/// The allocator refuses to go beyond four times the memory limit plus this. Buffers double when
/// they grow, and functions such as `htmlspecialchars()` lengthen their input, so a script must be
/// able to overshoot its limit briefly to get the regular fatal error.
const HARD_MEMORY_SLACK: usize = 64 * 1024 * 1024;

pub const DEFAULT_MEMORY_LIMIT: usize = 128 * 1024 * 1024;

/// Independent execution resource budget for a single VM run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudget {
    /// Bytecode instructions; unlimited unless an embedder wants deterministic cut-off.
    pub max_steps: u64,
    pub max_call_depth: usize,
    /// PHP `memory_limit`: bytes allocated by the VM thread since the run started. Enforced only
    /// when the process installs `phpx_os::CountingAllocator` (the `phpx` binary does).
    pub memory_limit: Option<usize>,
    /// PHP `max_execution_time`: CPU time, as on Linux PHP. Sleeping and I/O do not count.
    pub cpu_time: Option<Duration>,
    /// Elapsed time, including waits.
    pub wall_time: Option<Duration>,
    /// Streams opened by the script and still open.
    pub max_open_streams: usize,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            max_steps: u64::MAX,
            max_call_depth: 100_000,
            memory_limit: Some(DEFAULT_MEMORY_LIMIT),
            cpu_time: None,
            wall_time: None,
            max_open_streams: 512,
        }
    }
}

/// Which budget ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    Steps,
    Memory,
    CpuTime,
    WallTime,
}

/// Running consumption against an [`ExecutionBudget`].
#[derive(Debug)]
pub(crate) struct Meter {
    started: Instant,
    cpu_base: Duration,
    mem_base: isize,
    next_clock: u64,
    wall_deadline: Option<Instant>,
    cpu_deadline: Option<Duration>,
    mem_ceiling: Option<isize>,
    pub(crate) hit: Option<LimitKind>,
}

impl Meter {
    pub(crate) fn start(budget: &ExecutionBudget) -> Self {
        phpx_os::reset_thread_peak();
        let mut meter = Self {
            started: Instant::now(),
            cpu_base: phpx_os::thread_cpu_time(),
            mem_base: phpx_os::thread_live_bytes(),
            next_clock: CLOCK_INTERVAL,
            wall_deadline: None,
            cpu_deadline: None,
            mem_ceiling: None,
            hit: None,
        };
        meter.wall_deadline = budget.wall_time.map(|d| meter.started + d);
        meter.cpu_deadline = budget.cpu_time.map(|d| meter.cpu_base + d);
        meter.set_memory_limit(budget.memory_limit);
        meter
    }

    pub(crate) fn set_memory_limit(&mut self, limit: Option<usize>) {
        let above_base = |bytes: usize| {
            self.mem_base
                .saturating_add(isize::try_from(bytes).unwrap_or(isize::MAX))
        };
        self.mem_ceiling = limit.map(above_base);
        phpx_os::set_thread_memory_ceiling(
            limit.map(|l| above_base(l.saturating_mul(4).saturating_add(HARD_MEMORY_SLACK))),
        );
    }

    /// `set_time_limit()` restarts the CPU timer from zero.
    pub(crate) fn restart_cpu_limit(&mut self, limit: Option<Duration>) {
        self.cpu_deadline = limit.map(|d| phpx_os::thread_cpu_time() + d);
    }

    pub(crate) fn memory_used(&self) -> usize {
        (phpx_os::thread_live_bytes() - self.mem_base).max(0) as usize
    }

    pub(crate) fn memory_peak(&self) -> usize {
        (phpx_os::thread_peak_bytes() - self.mem_base).max(0) as usize
    }

    /// Whether `extra` more bytes would exceed the memory limit.
    pub(crate) fn would_exceed_memory(&self, extra: usize) -> bool {
        self.mem_ceiling.is_some_and(|max| {
            phpx_os::thread_live_bytes()
                .saturating_add(isize::try_from(extra).unwrap_or(isize::MAX))
                > max
        })
    }

    pub(crate) fn wall_deadline(&self) -> Option<Instant> {
        self.wall_deadline
    }

    /// `duration` cut at the wall deadline.
    pub(crate) fn bounded_wait(&self, duration: Duration) -> Duration {
        self.wall_deadline.map_or(duration, |d| {
            duration.min(d.saturating_duration_since(Instant::now()))
        })
    }

    /// The first exhausted budget. `steps` is the VM's instruction counter.
    pub(crate) fn check(&mut self, steps: u64) -> Option<LimitKind> {
        if self.would_exceed_memory(0) {
            return Some(LimitKind::Memory);
        }
        if steps < self.next_clock {
            return None;
        }
        self.next_clock = steps + CLOCK_INTERVAL;
        self.check_clocks()
    }

    /// A call may have waited: read the clocks at the next check.
    pub(crate) fn clock_moved(&mut self) {
        self.next_clock = 0;
    }

    pub(crate) fn check_clocks(&self) -> Option<LimitKind> {
        if self.wall_deadline.is_some_and(|d| Instant::now() >= d) {
            return Some(LimitKind::WallTime);
        }
        if self
            .cpu_deadline
            .is_some_and(|d| phpx_os::thread_cpu_time() >= d)
        {
            return Some(LimitKind::CpuTime);
        }
        None
    }

    /// Record the exhausted budget and leave a bounded margin for shutdown functions.
    pub(crate) fn grant_shutdown_grace(&mut self, kind: LimitKind) {
        self.hit = Some(kind);
        self.next_clock = 0;
        match kind {
            LimitKind::Memory => {
                self.mem_ceiling =
                    Some(phpx_os::thread_live_bytes().saturating_add(SHUTDOWN_MEMORY as isize));
            }
            LimitKind::CpuTime | LimitKind::WallTime | LimitKind::Steps => {
                self.wall_deadline = Some(Instant::now() + SHUTDOWN_GRACE);
                self.cpu_deadline = None;
            }
        }
    }
}

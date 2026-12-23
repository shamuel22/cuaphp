#![forbid(unsafe_code)]

use std::process::ExitCode;

/// Lets the engine attribute memory to the running script (`memory_limit`).
#[global_allocator]
static ALLOCATOR: cuaphp_os::CountingAllocator = cuaphp_os::CountingAllocator;

fn main() -> ExitCode {
    let code = cuaphp::cli::run_cli(std::env::args().skip(1));
    ExitCode::from((code & 0xff) as u8)
}

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let code = phpx::cli::run_cli(std::env::args().skip(1));
    ExitCode::from((code & 0xff) as u8)
}

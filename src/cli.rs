use std::fs;
use std::path::PathBuf;

use crate::execute_source;
use crate::host::{DiagnosticKind, Host, StdHost};
use crate::source::SourceFile;
use crate::vm::ExecutionBudget;

/// Run the thin PHPX CLI given command-line arguments (excluding argv[0]).
pub fn run_cli<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut host = StdHost;
    run_cli_with_host(args, &mut host)
}

pub fn run_cli_with_host<I, S>(args: I, host: &mut dyn Host) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let Some(first) = args.first() else {
        let _ = host.write_stderr(b"Usage: phpx <script.php>\n");
        return 2;
    };

    if first == "-v" || first == "--version" {
        let line = format!(
            "PHPX {} (target: PHP 8.5.14, safe Rust core)\n",
            env!("CARGO_PKG_VERSION")
        );
        let _ = host.write_stdout(line.as_bytes());
        return 0;
    }

    let path = PathBuf::from(first);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(err) => {
            let msg = format!("Could not open input file: {} ({err})\n", path.display());
            let _ = host.write_stderr(msg.as_bytes());
            return 1;
        }
    };

    let display_path = fs::canonicalize(&path).unwrap_or(path);
    let source = SourceFile::new(display_path, bytes);

    match execute_source(&source, host, ExecutionBudget::default()) {
        Ok(outcome) => outcome.exit_code,
        Err(diag) => {
            let _ = host.write_stderr(&diag.format_cli());
            match diag.kind {
                DiagnosticKind::ParseError
                | DiagnosticKind::CompileError
                | DiagnosticKind::RuntimeError
                | DiagnosticKind::LimitExceeded => 255,
                DiagnosticKind::Warning => 0,
                DiagnosticKind::InternalError => 70,
            }
        }
    }
}

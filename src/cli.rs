use std::fs;
use std::path::PathBuf;

use crate::compile;
use crate::host::{DiagnosticKind, Host, StdHost};
use crate::source::SourceFile;
use crate::vm::{ExecutionBudget, Vm};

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
    if args.is_empty() {
        let _ = host.write_stderr(b"Usage: phpx [options] [-f] <script.php> [--] [args...]\n");
        return 2;
    }

    let mut i = 0;
    let mut eval_code: Option<String> = None;
    let mut script_file: Option<String> = None;
    let mut script_args: Vec<String> = Vec::new();
    let mut ini_overrides: Vec<(String, String)> = Vec::new();

    let mut seen_double_dash = false;
    while i < args.len() {
        let arg = &args[i];
        if script_file.is_some() {
            if !seen_double_dash && arg == "--" {
                seen_double_dash = true;
                i += 1;
                continue;
            }
            script_args.push(arg.clone());
            i += 1;
            continue;
        }
        match arg.as_str() {
            "-v" | "--version" => {
                let line = format!(
                    "PHP 8.5.14 (cli) (PHPX {}, safe Rust core)\n",
                    env!("CARGO_PKG_VERSION")
                );
                let _ = host.write_stdout(line.as_bytes());
                return 0;
            }
            "-m" => {
                let mods =
                    b"[PHP Modules]\nCore\njson\nReflection\nSPL\nstandard\n\n[Zend Modules]\n\n";
                let _ = host.write_stdout(mods);
                return 0;
            }
            "-n" | "-q" | "-C" => {
                i += 1;
            }
            "-d" => {
                i += 1;
                if let Some(kv) = args.get(i) {
                    if let Some((k, v)) = kv.split_once('=') {
                        ini_overrides.push((k.to_string(), v.to_string()));
                    } else {
                        ini_overrides.push((kv.clone(), "1".to_string()));
                    }
                    i += 1;
                }
            }
            s if s.starts_with("-d") && s.len() > 2 => {
                let kv = &s[2..];
                if let Some((k, v)) = kv.split_once('=') {
                    ini_overrides.push((k.to_string(), v.to_string()));
                } else {
                    ini_overrides.push((kv.to_string(), "1".to_string()));
                }
                i += 1;
            }
            "-r" => {
                i += 1;
                let Some(code) = args.get(i) else {
                    let _ = host.write_stderr(b"Option -r requires a code argument\n");
                    return 2;
                };
                eval_code = Some(code.clone());
                i += 1;
            }
            "-f" => {
                i += 1;
                let Some(file) = args.get(i) else {
                    let _ = host.write_stderr(b"Option -f requires a file argument\n");
                    return 2;
                };
                script_file = Some(file.clone());
                i += 1;
            }
            "--" => {
                i += 1;
                while i < args.len() {
                    script_args.push(args[i].clone());
                    i += 1;
                }
            }
            "-c" => {
                // Accept `-c <ini-path>` flag for harness compatibility.
                i += 2;
            }
            s if s.starts_with('-') && s.len() > 1 => {
                // Unknown short flag: ignore harmless flags if needed or report error.
                i += 1;
            }
            _ => {
                script_file = Some(arg.clone());
                i += 1;
            }
        }
    }

    let (source, argv) = if let Some(code) = eval_code {
        let mut full = Vec::with_capacity(code.len() + 6);
        full.extend_from_slice(b"<?php ");
        full.extend_from_slice(code.as_bytes());
        let mut av = vec!["Command line code".to_string()];
        av.extend(script_args);
        (
            SourceFile::new(PathBuf::from("Command line code"), full),
            av,
        )
    } else if let Some(file) = script_file {
        let path = PathBuf::from(&file);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                let msg = format!("Could not open input file: {} ({err})\n", path.display());
                let _ = host.write_stderr(msg.as_bytes());
                return 1;
            }
        };
        let display_path = fs::canonicalize(&path).unwrap_or(path);
        let mut av = vec![file];
        av.extend(script_args);
        (SourceFile::new(display_path, bytes), av)
    } else {
        let _ = host.write_stderr(b"No input file specified\n");
        return 2;
    };

    let program = match compile(&source) {
        Ok(p) => p,
        Err(diag) => {
            let _ = host.write_stderr(&diag.format_cli());
            return 255;
        }
    };

    let mut vm = Vm::new(ExecutionBudget::default());
    vm.set_cli_args(argv);
    let _ = ini_overrides;
    match vm.execute(&program, host) {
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

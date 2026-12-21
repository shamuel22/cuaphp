use std::fs;
use std::path::PathBuf;

use crate::compile;
use crate::host::{DiagnosticKind, Host, StdHost};
use crate::http::{HttpServerConfig, serve_blocking};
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
        let _ = host.write_stderr(
            b"Usage: phpx [options] [-f] <script.php> [--] [args...]\n       phpx serve [--host 127.0.0.1] [--port 8000] [--root .] [--router index.php]\n       phpx -S <host:port> [-t <docroot>] [router.php]\n",
        );
        return 2;
    }

    if args[0] == "serve" {
        return run_serve_subcommand(&args[1..], host);
    }

    let mut i = 0;
    let mut eval_code: Option<String> = None;
    let mut script_file: Option<String> = None;
    let mut script_args: Vec<String> = Vec::new();
    let mut ini_overrides: Vec<(String, String)> = Vec::new();
    let mut serve_addr: Option<String> = None;
    let mut serve_root = PathBuf::from(".");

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
                let mods = b"[PHP Modules]\nCore\nctype\ndate\ndom\nfileinfo\nfilter\nhash\njson\nmbstring\npcre\nPDO\npdo_pgsql\npdo_sqlite\nReflection\nsession\nSPL\nstandard\ntokenizer\nxml\nzlib\n\n[Zend Modules]\n\n";
                let _ = host.write_stdout(mods);
                return 0;
            }
            "-S" => {
                i += 1;
                if let Some(addr) = args.get(i) {
                    serve_addr = Some(addr.clone());
                    i += 1;
                }
            }
            "-t" => {
                i += 1;
                if let Some(dir) = args.get(i) {
                    serve_root = PathBuf::from(dir);
                    i += 1;
                }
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

    if let Some(addr) = serve_addr {
        let (host_str, port) = match addr.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(8000)),
            None => (addr, 8000),
        };
        let cfg = HttpServerConfig {
            host: host_str,
            port,
            doc_root: serve_root,
            router: script_file.map(PathBuf::from),
            session_dir: std::env::temp_dir().join("phpx_sessions"),
        };
        return match serve_blocking(cfg) {
            Ok(()) => 0,
            Err(e) => {
                let _ = host.write_stderr(format!("{e}\n").as_bytes());
                1
            }
        };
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

fn run_serve_subcommand(args: &[String], host: &mut dyn Host) -> i32 {
    let mut bind_host = "127.0.0.1".to_string();
    let mut port = 8000u16;
    let mut doc_root = PathBuf::from(".");
    let mut router: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                if let Some(v) = args.get(i + 1) {
                    bind_host = v.clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--port" => {
                if let Some(v) = args.get(i + 1) {
                    port = v.parse::<u16>().unwrap_or(8000);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--root" => {
                if let Some(v) = args.get(i + 1) {
                    doc_root = PathBuf::from(v);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--router" => {
                if let Some(v) = args.get(i + 1) {
                    router = Some(PathBuf::from(v));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    let cfg = HttpServerConfig {
        host: bind_host,
        port,
        doc_root,
        router,
        session_dir: std::env::temp_dir().join("phpx_sessions"),
    };
    match serve_blocking(cfg) {
        Ok(()) => 0,
        Err(e) => {
            let _ = host.write_stderr(format!("{e}\n").as_bytes());
            1
        }
    }
}

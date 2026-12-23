use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::budget::ExecutionBudget;
use crate::capability::Capabilities;
use crate::codecache::{CodeCache, CodeCacheMode};
use crate::host::{DiagnosticKind, Host, StdHost};
use crate::ini::IniSettings;
use crate::service::{ServiceConfig, run_service};
use crate::source::SourceFile;
use crate::vm::Vm;
use crate::vm::startup::Startup;

/// Stack of the thread that compiles and runs PHP. Only touched pages cost memory.
pub(crate) const PHP_STACK: usize = 256 * 1024 * 1024;
/// Native recursion that fits in [`PHP_STACK`] with a wide margin, in debug builds too.
pub(crate) const PHP_NATIVE_DEPTH: usize = 1_000;

const USAGE: &str = "\
Usage: cphp [options] [-f] <script.php> [--] [args...]
       cphp [options] -r <code> [--] [args...]
       cphp [options] serve [--host 127.0.0.1] [--port 8000] [--root .] [--router index.php]
                            [service options]
       cphp [options] -S <host:port> [-t <docroot>] [router.php]

Options:
  -d name[=value]            Set an INI directive
  -l                         Check syntax only
  -m                         List implemented modules
  -v, --version              Show version
  --max-wall-time=<seconds>  End the script after this much elapsed time
  --profile=classic|restricted
                             The restricted profile denies files outside the script's directory,
                             the network, and environment variables, except for:
  --allow-read=<path,...>    Readable files or directories
  --allow-write=<path,...>   Readable and writable files or directories
  --allow-net=<host[:port],...>
  --allow-env=<NAME,...>
  --bootstrap=<file>         Run this file before the script, in its global scope

Optimizations, all off by default (docs/OPTIMIZATIONS.md):
  --code-cache=<directory>|memory|off
                             Keep compiled files
  --preload=<file>           Keep the functions and classes this file declares
  --snapshot                 Run the --bootstrap file once and copy the state it leaves

Service options:
  --workers=<n>              Worker processes (default: available CPUs, at most 8)
  --queue=<n>                Requests waiting for a worker before 503 (default: 64)
  --queue-timeout=<seconds>  Longest wait for a worker (default: 10)
  --request-timeout=<seconds>
                             Elapsed time per request (default: 30)
  --max-requests=<n>         Retire a worker after this many requests (default: 1000)
  --worker-memory=<bytes>    Address space ceiling per worker process (default: 1G)
  --max-body=<bytes>         Largest accepted request body (default: 16M)
  --max-bodies=<bytes>       Memory for all request bodies at a time before 503 (default: 256M)
  --drain-timeout=<seconds>  Wait for running requests on shutdown (default: 30)
  --display-errors           Send fatal errors to the client (development only)
  --session-dir=<path>       Session files (default: private directory in the temp directory)
  --no-access-log            Log only errors and worker events
  --worker-header            Add X-CuaPHP-Worker with the worker's identity to responses
";

/// Run the thin cuaPHP CLI given command-line arguments (excluding argv[0]).
pub fn run_cli<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    if args.first().is_some_and(|a| a == crate::worker::WORKER_ARG) {
        return crate::worker::run_worker();
    }
    on_php_stack(move || Cli::new(PHP_NATIVE_DEPTH).run(&args, &mut StdHost))
}

/// Run `f` on a thread with enough stack for deeply nested PHP code.
pub(crate) fn on_php_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let handle = std::thread::Builder::new()
        .name("php".to_string())
        .stack_size(PHP_STACK)
        .spawn(f)
        .expect("spawn PHP thread");
    match handle.join() {
        Ok(v) => v,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Like [`run_cli`], on the caller's thread and host.
pub fn run_cli_with_host<I, S>(args: I, host: &mut dyn Host) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    Cli::new(200).run(&args, host)
}

/// Command line error: message for stderr, exit code 2.
struct UsageError(String);

struct Cli {
    native_depth: usize,
    ini: IniSettings,
    restricted: bool,
    allow_read: Vec<PathBuf>,
    allow_write: Vec<PathBuf>,
    allow_net: Vec<String>,
    allow_env: Vec<String>,
    wall_time: Option<Duration>,
    lint: bool,
    eval_code: Option<String>,
    script: Option<String>,
    script_args: Vec<String>,
    serve_addr: Option<String>,
    service: ServiceConfig,
    is_service: bool,
}

/// Value of `--name=value` or `--name value`.
fn long_value<'a>(args: &'a [String], i: &mut usize, name: &str) -> Option<&'a str> {
    let rest = args[*i].strip_prefix(name)?;
    if let Some(v) = rest.strip_prefix('=') {
        return Some(v);
    }
    if rest.is_empty() {
        *i += 1;
        return args.get(*i).map(String::as_str);
    }
    None
}

fn number<T: std::str::FromStr>(name: &str, v: &str) -> Result<T, UsageError> {
    v.parse()
        .map_err(|_| UsageError(format!("invalid value for {name}: {v}")))
}

fn seconds(name: &str, v: &str) -> Result<Duration, UsageError> {
    let n: f64 = number(name, v)?;
    Duration::try_from_secs_f64(n)
        .ok()
        .filter(|d| !d.is_zero())
        .ok_or_else(|| UsageError(format!("invalid value for {name}: {v}")))
}

fn byte_size(name: &str, v: &str) -> Result<usize, UsageError> {
    usize::try_from(crate::ini::parse_quantity(v))
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| UsageError(format!("invalid value for {name}: {v}")))
}

impl Cli {
    fn new(native_depth: usize) -> Self {
        Self {
            native_depth,
            ini: IniSettings::default(),
            restricted: false,
            allow_read: Vec::new(),
            allow_write: Vec::new(),
            allow_net: Vec::new(),
            allow_env: Vec::new(),
            wall_time: None,
            lint: false,
            eval_code: None,
            script: None,
            script_args: Vec::new(),
            serve_addr: None,
            service: ServiceConfig::default(),
            is_service: false,
        }
    }

    fn run(mut self, args: &[String], host: &mut dyn Host) -> i32 {
        if args.is_empty() {
            let _ = host.write_stderr(USAGE.as_bytes());
            return 2;
        }
        match self.parse(args, host) {
            Ok(Some(code)) => return code,
            Ok(None) => {}
            Err(UsageError(msg)) => {
                let _ = host.write_stderr(format!("cphp: {msg}\n").as_bytes());
                return 2;
            }
        }
        let caps = match self.capabilities() {
            Ok(c) => c,
            Err(e) => {
                let _ = host.write_stderr(format!("cphp: {e}\n").as_bytes());
                return 2;
            }
        };
        if self.is_service || self.serve_addr.is_some() {
            return self.serve(caps, host);
        }
        self.run_script(caps, host)
    }

    fn set_ini(&mut self, kv: &str, host: &mut dyn Host) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, "1"));
        let v = v.trim_matches('"');
        // PHP ignores unknown directives silently, and tools pass many. A service's operator
        // needs to know which settings are not in effect.
        if !self.ini.configure(k.trim(), v) && self.is_service {
            let msg = format!("cphp: INI directive not supported, ignored: {k}={v}\n");
            let _ = host.write_stderr(msg.as_bytes());
        }
    }

    /// Options shared by scripts and services. True if `args[*i]` was one.
    fn parse_common(&mut self, args: &[String], i: &mut usize) -> Result<bool, UsageError> {
        let paths = |v: &str| -> Vec<PathBuf> {
            v.split(',')
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .collect()
        };
        let words = |v: &str| -> Vec<String> {
            v.split(',')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect()
        };
        if let Some(v) = long_value(args, i, "--profile") {
            self.restricted = match v {
                "classic" => false,
                "restricted" => true,
                _ => return Err(UsageError(format!("unknown profile: {v}"))),
            };
        } else if let Some(v) = long_value(args, i, "--allow-read") {
            self.allow_read.extend(paths(v));
        } else if let Some(v) = long_value(args, i, "--allow-write") {
            self.allow_write.extend(paths(v));
        } else if let Some(v) = long_value(args, i, "--allow-net") {
            self.allow_net.extend(words(v));
        } else if let Some(v) = long_value(args, i, "--allow-env") {
            self.allow_env.extend(words(v));
        } else if let Some(v) = long_value(args, i, "--code-cache") {
            self.service.code_cache = match v {
                "off" => CodeCacheMode::Off,
                "memory" => CodeCacheMode::Memory,
                "" => return Err(UsageError("--code-cache needs a directory".to_string())),
                dir => CodeCacheMode::Disk(PathBuf::from(dir)),
            };
        } else if let Some(v) = long_value(args, i, "--preload") {
            self.service.startup.preload = Some(PathBuf::from(v));
        } else if let Some(v) = long_value(args, i, "--bootstrap") {
            self.service.startup.bootstrap = Some(PathBuf::from(v));
        } else if args[*i] == "--snapshot" {
            self.service.startup.snapshot = true;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// `Ok(Some(code))` when the command is already done.
    fn parse(&mut self, args: &[String], host: &mut dyn Host) -> Result<Option<i32>, UsageError> {
        let mut i = 0;
        while i < args.len() {
            if self.parse_common(args, &mut i)? {
                i += 1;
                continue;
            }
            if let Some(v) = long_value(args, &mut i, "--max-wall-time") {
                self.wall_time = Some(seconds("--max-wall-time", v)?);
                i += 1;
                continue;
            }
            let arg = args[i].as_str();
            i += 1;
            let mut value = |what: &str| -> Result<String, UsageError> {
                let v = args.get(i).cloned();
                i += 1;
                v.ok_or_else(|| UsageError(format!("option {arg} requires {what}")))
            };
            match arg {
                "serve" => {
                    self.is_service = true;
                    self.parse_serve(&args[i..], host)?;
                    return Ok(None);
                }
                "-h" | "--help" => {
                    let _ = host.write_stdout(USAGE.as_bytes());
                    return Ok(Some(0));
                }
                "-v" | "--version" => {
                    let line = format!(
                        "PHP {} (cli) (cuaPHP {}, safe Rust core)\n",
                        crate::PHP_VERSION,
                        env!("CARGO_PKG_VERSION")
                    );
                    let _ = host.write_stdout(line.as_bytes());
                    return Ok(Some(0));
                }
                "-m" => {
                    let mods: Vec<&str> = crate::phpinfo::extension_names().collect();
                    let text = format!("[PHP Modules]\n{}\n\n[Zend Modules]\n\n", mods.join("\n"));
                    let _ = host.write_stdout(text.as_bytes());
                    return Ok(Some(0));
                }
                "-l" => self.lint = true,
                "-S" => self.serve_addr = Some(value("an address")?),
                "-t" => self.service.http.doc_root = PathBuf::from(value("a directory")?),
                // No php.ini is ever read, output is never quiet or loud, and the working
                // directory is never changed.
                "-n" | "-q" | "-C" => {}
                "-c" => drop(value("a path")?),
                "-d" => {
                    let kv = value("a directive")?;
                    self.set_ini(&kv, host);
                }
                s if s.starts_with("-d") && !s.starts_with("--") => self.set_ini(&s[2..], host),
                "-r" => {
                    self.eval_code = Some(value("a code argument")?);
                    break;
                }
                "-f" => {
                    self.script = Some(value("a file argument")?);
                    break;
                }
                "--" => {
                    i -= 1;
                    break;
                }
                s if s.starts_with('-') && s.len() > 1 => {
                    return Err(UsageError(format!("unknown option: {s}")));
                }
                _ => {
                    self.script = Some(arg.to_string());
                    break;
                }
            }
        }
        let mut rest = args[i..].to_vec();
        if rest.first().is_some_and(|a| a == "--") {
            rest.remove(0);
        }
        self.script_args = rest;
        Ok(None)
    }

    fn parse_serve(&mut self, args: &[String], host: &mut dyn Host) -> Result<(), UsageError> {
        let mut i = 0;
        while i < args.len() {
            if self.parse_common(args, &mut i)? {
                i += 1;
                continue;
            }
            let svc = &mut self.service;
            let mut opt = |name: &str| long_value(args, &mut i, name).map(str::to_string);
            if let Some(v) = opt("--host") {
                svc.http.host = v;
            } else if let Some(v) = opt("--port") {
                svc.http.port = number("--port", &v)?;
            } else if let Some(v) = opt("--root") {
                svc.http.doc_root = PathBuf::from(v);
            } else if let Some(v) = opt("--router") {
                svc.http.router = Some(PathBuf::from(v));
            } else if let Some(v) = opt("--session-dir") {
                svc.http.session_dir = PathBuf::from(v);
            } else if let Some(v) = opt("--workers") {
                svc.workers = number::<usize>("--workers", &v)?.clamp(1, 1024);
            } else if let Some(v) = opt("--queue-timeout") {
                svc.queue_timeout = seconds("--queue-timeout", &v)?;
            } else if let Some(v) = opt("--queue") {
                svc.queue = number("--queue", &v)?;
            } else if let Some(v) = opt("--request-timeout") {
                svc.request_timeout = seconds("--request-timeout", &v)?;
            } else if let Some(v) = opt("--max-requests") {
                svc.max_requests = number::<u64>("--max-requests", &v)?.max(1);
            } else if let Some(v) = opt("--worker-memory") {
                svc.worker_memory = byte_size("--worker-memory", &v)?;
            } else if let Some(v) = opt("--max-body") {
                svc.http.max_body = byte_size("--max-body", &v)?;
            } else if let Some(v) = opt("--max-bodies") {
                svc.http.max_bodies = byte_size("--max-bodies", &v)?;
            } else if let Some(v) = opt("--drain-timeout") {
                svc.drain_timeout = seconds("--drain-timeout", &v)?;
            } else if let Some(v) = opt("-d") {
                self.set_ini(&v, host);
            } else if args[i] == "--display-errors" {
                svc.display_errors = true;
            } else if args[i] == "--worker-header" {
                svc.worker_header = true;
            } else if args[i] == "--no-access-log" {
                svc.access_log = false;
            } else {
                return Err(UsageError(format!("unknown serve option: {}", args[i])));
            }
            i += 1;
        }
        Ok(())
    }

    fn capabilities(&self) -> std::io::Result<Capabilities> {
        if self.restricted {
            Capabilities::restricted(
                &self.allow_read,
                &self.allow_write,
                self.allow_net.clone(),
                self.allow_env.clone(),
            )
        } else if self.allow_read.is_empty()
            && self.allow_write.is_empty()
            && self.allow_net.is_empty()
            && self.allow_env.is_empty()
        {
            Ok(Capabilities::classic())
        } else {
            Err(std::io::Error::other(
                "--allow-* options need --profile=restricted",
            ))
        }
    }

    fn serve(mut self, caps: Capabilities, host: &mut dyn Host) -> i32 {
        if let Some(addr) = &self.serve_addr {
            // `php -S` is a development server: one address, errors on the page.
            let Some((h, p)) = addr.rsplit_once(':') else {
                let _ = host.write_stderr(format!("Invalid address: {addr}\n").as_bytes());
                return 1;
            };
            let Ok(port) = p.parse() else {
                let _ = host.write_stderr(format!("Invalid address: {addr}\n").as_bytes());
                return 1;
            };
            self.service.http.host = h.to_string();
            self.service.http.port = port;
            self.service.http.router = self.script.take().map(PathBuf::from);
            self.service.display_errors = true;
        }
        self.service.ini = self.ini;
        self.service.caps = caps;
        match run_service(self.service) {
            Ok(()) => 0,
            Err(e) => {
                let _ = host.write_stderr(format!("{e}\n").as_bytes());
                1
            }
        }
    }

    fn run_script(self, mut caps: Capabilities, host: &mut dyn Host) -> i32 {
        let (source, argv0) = if let Some(code) = self.eval_code {
            let name = PathBuf::from("Command line code");
            let full = [b"<?php ", code.as_bytes()].concat();
            (SourceFile::new(name, full), "Command line code".to_string())
        } else if let Some(file) = self.script {
            let path = PathBuf::from(&file);
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(err) => {
                    let msg = format!("Could not open input file: {} ({err})\n", path.display());
                    let _ = host.write_stderr(msg.as_bytes());
                    return 1;
                }
            };
            let real = fs::canonicalize(&path).unwrap_or(path);
            caps.allow_read(real.parent().unwrap_or(Path::new("/")));
            (SourceFile::new(real, bytes), file)
        } else {
            let _ = host.write_stderr(b"No input file specified\n");
            return 2;
        };

        let mut config = self.service.startup;
        for file in [&mut config.preload, &mut config.bootstrap] {
            let Some(path) = file else { continue };
            match fs::canonicalize(&*path) {
                Ok(real) => {
                    // Not its directory, which may hold what the script must not read.
                    caps.allow_read(&real);
                    *path = real;
                }
                Err(e) => {
                    let msg = format!("cphp: {}: {e}\n", path.display());
                    let _ = host.write_stderr(msg.as_bytes());
                    return 1;
                }
            }
        }
        let code_cache = match CodeCache::open(&self.service.code_cache, &self.ini, &caps) {
            Ok(c) => c,
            Err(e) => {
                let _ = host.write_stderr(format!("cphp: {e}\n").as_bytes());
                return 1;
            }
        };
        let caps = Arc::new(caps);
        let new_vm = || {
            let mut vm = Vm::new(ExecutionBudget {
                wall_time: self.wall_time,
                ..ExecutionBudget::default()
            });
            vm.set_ini(self.ini.clone());
            vm.set_capabilities(Arc::clone(&caps));
            vm.set_max_native_depth(self.native_depth);
            vm.define_std_streams();
            vm
        };
        let mut vm = new_vm();
        vm.set_code_cache(code_cache.clone());
        vm.report_fatals();
        let compiled = match &code_cache {
            Some(cache) if source.path().is_absolute() => cache.program(&source, None),
            _ => crate::compile_verified(&source),
        };
        let program = match compiled {
            Ok(p) => p,
            Err(diag) => {
                vm.display_diagnostic(host, &diag);
                if self.lint {
                    let msg = format!("Errors parsing {argv0}\n");
                    let _ = host.write_stdout(msg.as_bytes());
                }
                return 255;
            }
        };
        if self.lint {
            let msg = format!("No syntax errors detected in {argv0}\n");
            let _ = host.write_stdout(msg.as_bytes());
            return 0;
        }
        let mut argv = vec![argv0];
        argv.extend(self.script_args);
        vm.set_cli_args(argv);
        let startup = Startup::prepare(&config, code_cache, &new_vm);
        for note in &startup.notes {
            let _ = host.write_stderr(format!("cphp: {note}\n").as_bytes());
        }
        match startup.run(&mut vm, program, host) {
            Ok(outcome) => outcome.exit_code,
            Err(diag) if diag.kind == DiagnosticKind::InternalError => 70,
            Err(_) => 255,
        }
    }
}

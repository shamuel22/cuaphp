//! Regression tests for the P0/P1 findings of the adversarial audit.
//!
//! Each script in `tests/fixtures/h7` has an `.out` file captured from PHP 8.5; PHPX must print
//! the same bytes and release every heap value it allocated.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use phpx::compile;
use phpx::host::BufferHost;
use phpx::http::{HttpServerConfig, RunningHttpServer, start_http_server};
use phpx::source_from_bytes;
use phpx::vm::{ExecutionBudget, Vm};

const SCRIPT: &str = "h7.php";

/// Fresh directory for one test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "phpx_h7_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run a script and check that nothing it allocated outlives it.
fn run_php(code: &str) -> (i32, String, String) {
    let program = compile(&source_from_bytes(SCRIPT, code.into())).expect("compiles");
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    let exit_code = match vm.execute(&program, &mut host) {
        Ok(outcome) => outcome.exit_code,
        Err(diag) => panic!("{}", String::from_utf8_lossy(&diag.format_cli())),
    };
    let heap = vm.heap();
    assert_eq!(
        (
            heap.live_arrays(),
            heap.live_refs(),
            heap.live_objects(),
            heap.live_closures(),
            heap.live_generators(),
            heap.live_exceptions(),
        ),
        (0, 0, 0, 0, 0, 0),
        "leaked (arrays, refs, objects, closures, generators, exceptions)"
    );
    (
        exit_code,
        String::from_utf8_lossy(&host.stdout).into_owned(),
        String::from_utf8_lossy(&host.stderr).into_owned(),
    )
}

fn check_fixture(name: &str, expected_exit: i32) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/h7");
    let tmp = TempDir::new();
    let db = tmp.0.join("t.db");
    let code = fs::read_to_string(base.join(format!("{name}.php")))
        .expect("fixture script")
        .replace("__DB__", db.to_str().unwrap());
    let expected = fs::read_to_string(base.join(format!("{name}.out")))
        .expect("fixture output")
        .replace("__FILE__", SCRIPT);
    let (exit_code, stdout, stderr) = run_php(&code);
    assert_eq!(stdout, expected, "stderr: {stderr}");
    assert_eq!(exit_code, expected_exit);
}

macro_rules! fixtures {
    ($($name:ident => $exit:expr;)*) => {
        $(
            #[test]
            fn $name() {
                check_fixture(stringify!($name), $exit);
            }
        )*
    };
}

fixtures! {
    foreach_finally_generators => 0;
    suppress_unwind => 0;
    constructor_failure => 0;
    class_types => 0;
    relative_type_names => 0;
    statics_and_defaults => 0;
    members_and_magic => 0;
    arrays_and_floats => 0;
    exceptions => 0;
    unknown_builtin_methods => 0;
    undefined_methods => 0;
    setcookie => 0;
    pdo_lifetime => 0;
    native_callbacks => 0;
    exit_in_callback => 3;
}

#[test]
fn warnings_survive_an_exception_thrown_under_suppression() {
    let (_, _, stderr) = run_php(
        "<?php function t(){ throw new Exception('e'); }
        try { @t(); } catch (Exception $e) {}
        echo $undefined;",
    );
    assert!(stderr.contains("Undefined variable $undefined"), "{stderr}");
}

#[test]
fn deeply_nested_values_are_released_without_recursion() {
    // PHP itself overflows its stack here, so there is no reference capture.
    let code = "<?php
        $x = null; for ($i = 0; $i < 300000; $i++) { $x = [$x]; } $x = null; echo 'arrays,';
        $o = null; for ($i = 0; $i < 100000; $i++) { $q = new stdClass; $q->n = $o; $o = $q; }
        $o = null; $q = null; echo 'objects';";
    // Test threads have small stacks, which makes recursion fail fast.
    let (_, stdout, _) = run_php(code);
    assert_eq!(stdout, "arrays,objects");
}

#[test]
fn cycle_sweep_releases_surviving_children() {
    let (_, stdout, _) = run_php(
        "<?php class N { public $o; public $kid; public $id;
            function __construct($id) { $this->id = $id; }
            function __destruct() { echo 'd', $this->id, ' '; } }
        function cycle($shared) { $a = new N(1); $b = new N(2); $a->o = $b; $b->o = $a;
            $a->kid = $shared; $b->kid = new N(3); }
        $s = new N(4); cycle($s);
        echo gc_collect_cycles() > 0 ? 'collected ' : 'nothing ';
        $s = null; echo 'end';",
    );
    // `N(4)` survives the sweep but its count drops, so clearing `$s` destroys it at once.
    assert_eq!(stdout, "d1 d2 d3 collected d4 end");
}

#[test]
fn long_function_bodies_do_not_enlarge_frames() {
    let body = "$x = $x + 1; ".repeat(2_000);
    let code = format!("<?php function f($x) {{ if ($x < 0) {{ {body} }} return $x; }} echo f(1);");
    let program = compile(&source_from_bytes(SCRIPT, code.into_bytes())).expect("compiles");
    let widest = program.functions.iter().map(|f| f.register_count).max();
    assert!(widest < Some(32), "register count {widest:?}");
}

#[test]
fn script_sized_allocations_are_refused_or_bounded() {
    let (_, stdout, _) = run_php(
        r#"<?php
        foreach (['%2147483648d', '%99999999999999999999d', '%100000000d'] as $f) {
            try { sprintf($f, 1); echo 'bad '; } catch (ValueError $e) { echo 'width '; }
        }
        echo strlen(sprintf('%.99999999999f', 1.5)), ' ', strlen(number_format(1.5, 2000000000)), ' ';
        try { range(PHP_INT_MIN, PHP_INT_MAX); } catch (ValueError $e) { echo 'range '; }
        $h = fopen('/dev/null', 'r'); var_dump(fread($h, PHP_INT_MAX));"#,
    );
    assert_eq!(stdout, "width width width 55 55 range string(0) \"\"\n");
}

#[test]
fn pdo_error_modes_and_error_info() {
    let (_, stdout, stderr) = run_php(
        r#"<?php
        $d = new PDO('sqlite::memory:');
        var_dump($d->errorCode());
        $d->exec('create table t(id integer primary key, n text unique)');
        echo $d->errorCode(), "\n";
        $s = $d->prepare('insert into t(n) values(?)');
        $s->execute(['a']);
        try { $s->execute(['a']); } catch (PDOException $e) { echo $e->getMessage(), '|', $e->getCode(), "\n"; }
        $d->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_SILENT);
        var_dump($d->exec('BAD'), $d->prepare('BAD'), $s->execute(['a']));
        echo implode(',', $d->errorInfo()), "\n", implode(',', $s->errorInfo()), "\n";
        $d->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_WARNING);
        var_dump($s->execute(['a']), @$s->execute(['a']));
        foreach ([9, 'x'] as $bad) {
            try { $d->setAttribute(PDO::ATTR_ERRMODE, $bad); }
            catch (Error $e) { echo get_class($e), ' '; }
        }
        $d->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
        foreach ([['x', 'y'], []] as $binds) {
            try { $s->execute($binds); echo 'bad '; }
            catch (PDOException $e) { echo $e->getCode(), ' '; }
        }
        try { $d->commit(); } catch (PDOException $e) { echo $e->getMessage(); var_dump($e->getCode()); }
        try { $d->query('select 1')->fetch(8); } catch (ValueError $e) { echo $e->getMessage(), "\n"; }"#,
    );
    let unique = "UNIQUE constraint failed: t.n";
    let violation = format!("SQLSTATE[23000]: Integrity constraint violation: 19 {unique}");
    assert_eq!(
        stdout,
        format!(
            "NULL\n00000\n{violation}|23000\n\
             bool(false)\nbool(false)\nbool(false)\n\
             HY000,1,near \"BAD\": syntax error\n23000,19,{unique}\n\
             bool(false)\nbool(false)\n\
             ValueError TypeError HY093 HY093 \
             There is no active transactionint(0)\n\
             PDOStatement::fetch(): Fetch mode 8 is not supported\n"
        )
    );
    let warning = format!("Warning: PDOStatement::execute(): {violation} in {SCRIPT}");
    assert_eq!(stderr.matches(&warning).count(), 1, "{stderr}");
}

#[test]
fn pgsql_refuses_tls_modes_before_sending_anything() {
    // Invalid sslmode values must be rejected before touching the network.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (_, stdout, _) = run_php(&format!(
        "<?php try {{ new PDO('pgsql:host=127.0.0.1;port={port};sslmode=bogus', 'u', 'secret'); }}
        catch (PDOException $e) {{ echo $e->getCode(), ' ', $e->getMessage(); }}"
    ));
    assert!(
        stdout.starts_with("08006 ") && stdout.contains("sslmode"),
        "bogus: {stdout}"
    );
    assert!(listener.accept().is_err(), "bogus: driver connected");

    // TLS-requiring modes must send SSLRequest first, never credentials, and fail if server
    // refuses SSL ('N').
    let tls_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tls_port = tls_listener.local_addr().unwrap().port();
    let modes = ["require", "verify-ca", "verify-full", "REQUIRE"];
    let count = modes.len();
    let srv = std::thread::spawn(move || {
        for _ in 0..count {
            let (mut s, _) = tls_listener.accept().unwrap();
            let mut req = [0u8; 8];
            s.read_exact(&mut req).unwrap();
            assert_eq!(&req[0..4], &8i32.to_be_bytes());
            assert_eq!(&req[4..8], &80_877_103i32.to_be_bytes());
            s.write_all(b"N").unwrap();
            s.flush().unwrap();
            // Client must close without sending startup credentials.
            let mut extra = Vec::new();
            let _ = s.read_to_end(&mut extra);
            assert!(
                extra.is_empty(),
                "client sent plaintext bytes after SSL refusal: {extra:?}"
            );
        }
    });
    for mode in modes {
        let (_, stdout, _) = run_php(&format!(
            "<?php try {{ new PDO('pgsql:host=127.0.0.1;port={tls_port};sslmode={mode}', 'u', 'secret'); }}
            catch (PDOException $e) {{ echo $e->getCode(), ' ', $e->getMessage(); }}"
        ));
        assert!(
            stdout.starts_with("08006 ") && stdout.contains("SSL"),
            "{mode}: {stdout}"
        );
    }
    srv.join().unwrap();
}

fn serve(script: &str) -> (RunningHttpServer, TempDir) {
    let dir = TempDir::new();
    let root = dir.0.join("www");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("index.php"), script).unwrap();
    let server = start_http_server(HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: root,
        router: None,
        session_dir: dir.0.join("sessions"),
        ..HttpServerConfig::default()
    })
    .expect("start server");
    (server, dir)
}

fn request(addr: &str, head: &str) -> String {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    // The server may answer and close before reading everything.
    let _ = s.write_all(format!("{head}\r\n\r\n").as_bytes());
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[test]
fn setcookie_headers_match_php() {
    let (server, _dir) = serve(
        r#"<?php
        setcookie('full', 'b c+;', ['expires' => 4000000000, 'path' => '/x', 'domain' => 'e.com',
            'secure' => true, 'httponly' => true, 'samesite' => 'Lax']);
        setcookie('plain', 'v');
        setcookie('named', 'v', httponly: true);
        setcookie('gone', '');
        try { setcookie('evil', 'v', ['path' => "/\r\nX-Injected: 1"]); } catch (ValueError $e) { echo 'V'; }
        setcookie('split', "v\r\nX-Injected: 1");
        echo $_COOKIE['in'];"#,
    );
    let resp = request(
        &server.addr,
        "GET / HTTP/1.1\r\nHost: x\r\nCookie: in=b%20c%2B%3B",
    );
    let cookies: Vec<&str> = resp
        .lines()
        .filter_map(|l| l.strip_prefix("Set-Cookie: "))
        .collect();
    assert_eq!(cookies.len(), 5, "{resp}");
    let (before_age, after_age) = cookies[0].split_once("; Max-Age=").expect("Max-Age");
    assert_eq!(
        before_age,
        "full=b%20c%2B%3B; expires=Tue, 02 Oct 2096 07:06:40 GMT"
    );
    let (_, attrs) = after_age.split_once("; ").unwrap();
    assert_eq!(
        attrs,
        "path=/x; domain=e.com; secure; HttpOnly; SameSite=Lax"
    );
    assert_eq!(cookies[1], "plain=v");
    assert_eq!(cookies[2], "named=v; HttpOnly");
    assert_eq!(
        cookies[3],
        "gone=deleted; expires=Thu, 01 Jan 1970 00:00:01 GMT; Max-Age=0"
    );
    assert_eq!(cookies[4], "split=v%0D%0AX-Injected%3A%201");
    assert!(!resp.contains("\nX-Injected"), "{resp}");
    assert!(resp.ends_with("Vb c+;"), "{resp}");
}

#[test]
fn oversized_and_unsupported_requests_are_rejected() {
    let (server, _dir) = serve("<?php echo 'ok';");
    let endless_line = format!("GET /{} HTTP/1.1", "a".repeat(80 * 1024));
    assert!(request(&server.addr, &endless_line).starts_with("HTTP/1.1 431"));
    let big_header = format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(80 * 1024));
    assert!(request(&server.addr, &big_header).starts_with("HTTP/1.1 431"));
    let chunked = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked";
    assert!(request(&server.addr, chunked).starts_with("HTTP/1.1 501"));
    assert!(request(&server.addr, "GET / HTTP/1.1").ends_with("ok"));
}

#[test]
fn concurrent_requests_do_not_lose_session_updates() {
    let (server, _dir) = serve(
        "<?php session_start(); $n = $_SESSION['n'] ?? 0; usleep(2000);
        $_SESSION['n'] = $n + 1; echo 'n=', $n + 1;",
    );
    let first = request(&server.addr, "GET / HTTP/1.1");
    let sid = first
        .split("PHPXSESSID=")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .expect("session cookie");
    let get = format!("GET / HTTP/1.1\r\nCookie: PHPXSESSID={sid}");
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| request(&server.addr, &get));
        }
    });
    let last = request(&server.addr, &get);
    assert!(last.ends_with("n=18"), "{last}");
}

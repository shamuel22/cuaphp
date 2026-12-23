#![forbid(unsafe_code)]
//! H7: supervised service. Isolation on reused workers, faults, limits, drain, and reload.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_cphp");

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cuaphp_h7_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
}

struct Service {
    child: Child,
    addr: String,
    log: Arc<Mutex<String>>,
}

impl Service {
    fn start(root: &Path, options: &[&str]) -> Self {
        let mut child = Command::new(BIN)
            .args(["serve", "--host=127.0.0.1", "--port=0", "--worker-header"])
            .arg(format!("--root={}", root.display()))
            .arg(format!("--session-dir={}.sessions", root.display()))
            .args(options)
            .env("CUAPHP_TEST_SECRET", "hidden")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&log);
        let stderr = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let mut l = sink.lock().unwrap();
                l.push_str(&String::from_utf8_lossy(&line));
                l.push('\n');
            }
        });
        let mut s = Self {
            child,
            addr: String::new(),
            log,
        };
        let line = s.wait_log("listening on http://");
        let rest = line.split("listening on http://").nth(1).unwrap();
        s.addr = rest.split_whitespace().next().unwrap().to_string();
        s.wait_log(" started");
        s
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    /// Wait until the log contains `needle` and return its line.
    fn wait_log(&self, needle: &str) -> String {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(l) = self.log().lines().find(|l| l.contains(needle)) {
                return l.to_string();
            }
            assert!(
                Instant::now() < end,
                "no {needle:?} in log:\n{}",
                self.log()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn open(&self, path: &str) -> TcpStream {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        s
    }

    fn get(&self, path: &str) -> Response {
        Response::read(self.open(path))
    }

    fn signal(&self, sig: &str) {
        kill(sig, self.child.id());
    }

    fn stop(mut self) -> (i32, String) {
        self.signal("-TERM");
        let status = self.child.wait().unwrap();
        thread::sleep(Duration::from_millis(50));
        (status.code().unwrap_or(-1), self.log())
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn kill(sig: &str, pid: u32) {
    let ok = Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .unwrap();
    assert!(ok.success());
}

#[derive(Debug)]
struct Response {
    status: u16,
    head: String,
    body: String,
    /// The body ended as its framing announced.
    complete: bool,
}

impl Response {
    fn read(mut s: TcpStream) -> Self {
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut r = Self {
            status,
            head: head.to_string(),
            body: body.to_string(),
            complete: true,
        };
        if let Some(n) = r.header("Content-Length") {
            r.complete = n.parse::<usize>().unwrap() == body.len();
        } else if r.header("Transfer-Encoding").as_deref() == Some("chunked") {
            r.complete = body.ends_with("0\r\n\r\n");
            let mut out = String::new();
            let mut rest = body;
            while let Some((size, tail)) = rest.split_once("\r\n") {
                let n = usize::from_str_radix(size, 16).unwrap();
                if n == 0 || tail.len() < n + 2 {
                    break;
                }
                out.push_str(&tail[..n]);
                rest = &tail[n + 2..];
            }
            r.body = out;
        }
        r
    }

    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }

    fn worker(&self) -> String {
        self.header("X-CuaPHP-Worker")
            .unwrap_or_else(|| panic!("no worker header: {self:?}"))
    }

    fn worker_pid(&self) -> u32 {
        let w = self.worker();
        w.split(':').nth(1).unwrap().parse().unwrap()
    }
}

/// Reports every kind of state a previous request could have left behind, and optionally
/// changes all of it before ending in a given way.
const TENANT_APP: &str = r#"<?php
class Registry {
    public static $items = [];
    public static function counter() { static $n = 0; return ++$n; }
}
function calls() { static $n = 0; return ++$n; }

$tenant = $_GET['t'] ?? '-';
$state = [
    'items' => Registry::$items,
    'counter' => Registry::counter(),
    'calls' => calls(),
    'globals' => isset($GLOBALS['leaked']),
    'const' => defined('LEAKED'),
    'func' => function_exists('leaked_function'),
    'class' => class_exists('LeakedClass', false),
    'ini' => [ini_get('precision'), ini_get('memory_limit'), ini_get('display_errors')],
    'reporting' => error_reporting(),
    'tz' => date_default_timezone_get(),
    'locale' => setlocale(LC_ALL, 0),
    'ob' => ob_get_level(),
    'headers' => headers_list(),
    'code' => http_response_code(),
    'autoload' => count(spl_autoload_functions()),
    'last_error' => error_get_last(),
    'get' => $_GET,
    'post' => $_POST,
    'cookie' => $_COOKIE,
    'session' => isset($_SESSION),
    'included' => count(get_included_files()),
    'abort' => ignore_user_abort(),
    'cwd' => getcwd(),
    'gc' => gc_enabled(),
    'boot' => $boot ?? null,
    'booted' => class_exists('Boot') ? [Boot::$log, Boot::next(), Boot::LIMIT, boot_calls()] : null,
];
$db = new PDO('sqlite::memory:');
$state['tables'] = $db->query('SELECT count(*) FROM sqlite_master')->fetchColumn();
$body = json_encode($state) . "\n";

if (isset($_GET['dirty'])) {
    Registry::$items = ["secret of $tenant"];
    Registry::counter();
    calls();
    if (class_exists('Boot')) {
        Boot::$log[] = "secret of $tenant";
        Boot::next();
        boot_calls();
    }
    if (isset($boot)) {
        $boot['list'][] = "secret of $tenant";
        $boot['object']->secret = $tenant;
        $boot['shared'] = $tenant;
        ($boot['closure'])();
    }
    $GLOBALS['leaked'] = "secret of $tenant";
    $GLOBALS['cycle'] = new stdClass;
    $GLOBALS['cycle']->self = $GLOBALS['cycle'];
    define('LEAKED', $tenant);
    eval('function leaked_function() {} class LeakedClass {}');
    ini_set('precision', '5');
    ini_set('memory_limit', '64M');
    ini_set('display_errors', '1');
    error_reporting(0);
    date_default_timezone_set('Asia/Tokyo');
    set_error_handler(function () { echo 'LEAKED HANDLER'; return true; });
    set_exception_handler(function ($e) { echo 'handled ', $e->getMessage(); });
    register_shutdown_function(function () { echo ''; });
    spl_autoload_register(function ($c) { echo 'LEAKED AUTOLOADER'; });
    ignore_user_abort(true);
    gc_disable();
    header('X-Leaked: yes');
    http_response_code(418);
    setcookie('tenant', $tenant);
    session_start();
    $_SESSION['tenant'] = $tenant;
    $db->exec('CREATE TABLE leaked (x)');
    $db->beginTransaction();
    ob_start();
    echo "buffered secret of $tenant";
    switch ($_GET['dirty']) {
        case 'exception': throw new RuntimeException('boom');
        case 'exit': exit(3);
        case 'fatal': undefined_function_here();
        case 'timeout': while (true) {}
        case 'recursion': function deep($n) { return deep($n + 1) + 1; } deep(0);
        case 'abort':
            ignore_user_abort(false);
            while (ob_get_level()) ob_end_clean();
            for ($i = 0; $i < 100000; $i++) { echo str_repeat('x', 5000); flush(); usleep(1000); }
    }
    exit;
}
echo $body;
"#;

/// Leaves state of every kind for the script that runs after it.
const BOOTSTRAP: &str = r#"<?php
class Boot {
    const LIMIT = 2 * 21;
    public static $log = ['booted'];
    public static function next() { static $n = 100; return ++$n; }
}
function boot_calls() { static $n = 200; return ++$n; }
Boot::$log[] = Boot::next() + boot_calls();
$shared = 'original';
$boot = ['list' => [1, [2, 3]], 'object' => new stdClass, 'shared' => &$shared];
$boot['object']->self = $boot['object'];
$boot['closure'] = function () use (&$shared) { static $n = 0; $shared .= ++$n; };
($boot['closure'])();
$boot['object'] = (object) ['x' => json_decode('{"a":[1]}', true)];
unset($shared, $boot['closure']);
$boot['closure'] = fn() => null;
"#;

fn tenant_service(options: &[&str]) -> (Service, PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = temp_dir(&format!("tenant{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::write(dir.join("index.php"), TENANT_APP).unwrap();
    let mut opts = vec!["--workers=1", "--request-timeout=1"];
    opts.extend(options);
    let boot = dir.join(".boot.php").display().to_string();
    fs::write(&boot, BOOTSTRAP).unwrap();
    let cache = format!("{}.cache", dir.display());
    let opts: Vec<String> = opts
        .iter()
        .map(|o| o.replace("BOOT", &boot).replace("CACHE", &cache))
        .collect();
    let opts: Vec<&str> = opts.iter().map(String::as_str).collect();
    (Service::start(&dir, &opts), dir)
}

#[test]
fn a_b_a_on_one_reused_worker() {
    a_b_a(&[]);
}

/// Each optimization on its own and all together leave the isolation and the responses as they
/// are without them.
#[test]
fn a_b_a_with_optimizations() {
    let modes: [&[&str]; 7] = [
        &[],
        &["--code-cache=memory"],
        &["--code-cache=CACHE"],
        &["--bootstrap=BOOT"],
        &["--bootstrap=BOOT", "--snapshot"],
        &["--preload=BOOT"],
        &[
            "--bootstrap=BOOT",
            "--snapshot",
            "--preload=BOOT",
            "--code-cache=CACHE",
        ],
    ];
    let seen = thread::scope(|scope| {
        let runs = modes.map(|options| scope.spawn(move || a_b_a(options)));
        runs.map(|r| r.join().unwrap())
    });
    let [plain, memory, disk, booted, snapshot, preloaded, all] = seen;
    assert_eq!(memory, plain);
    assert_eq!(disk, plain);
    assert!(
        booted.contains("\"booted\":[[\"booted\",302],102,42,202]"),
        "{booted}"
    );
    assert_eq!(snapshot, booted);
    assert_eq!(all, booted);
    assert!(
        preloaded.contains("\"boot\":null,\"booted\":[[\"booted\"],101,42,201]"),
        "{preloaded}"
    );
}

/// Cached code and prepared state never outlive the files they come from, not even for files
/// that change within their first moments or keep their size and modification time.
#[test]
fn prepared_state_follows_the_files() {
    let dir = temp_dir("follow");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        let time = fs::metadata(&path).and_then(|m| m.modified()).ok();
        fs::write(&path, format!("<?php {text}")).unwrap();
        if let Some(time) = time {
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();
        }
    };
    write(
        "index.php",
        "require 'part.php'; echo part(), boot(), lib();",
    );
    write("part.php", "function part() { return 'p1'; }");
    write("lib.php", "function lib() { return 'l1'; }");
    write(
        "boot.php",
        "require 'sub.php'; if (is_file('absent')) { echo 'surprise'; }",
    );
    write("sub.php", "function boot() { return 'b1'; }");
    let boot = format!("--bootstrap={}", dir.join("boot.php").display());
    let lib = format!("--preload={}", dir.join("lib.php").display());
    let options = [
        "--workers=1",
        &boot,
        "--snapshot",
        &lib,
        "--code-cache=memory",
    ];
    let s = Service::start(&dir, &options);
    let mut expected = [1, 1, 1];
    let check = |expected: [u32; 3]| {
        let [p, b, l] = expected;
        assert_eq!(s.get("/").body, format!("p{p}b{b}l{l}"), "{}", s.log());
    };
    for round in 2..6 {
        check(expected);
        check(expected);
        expected[0] = round;
        write(
            "part.php",
            &format!("function part() {{ return 'p{round}'; }}"),
        );
        check(expected);
        expected[1] = round;
        write(
            "sub.php",
            &format!("function boot() {{ return 'b{round}'; }}"),
        );
        check(expected);
        expected[2] = round;
        write(
            "lib.php",
            &format!("function lib() {{ return 'l{round}'; }}"),
        );
        check(expected);
    }
    let (code, log) = s.stop();
    assert_eq!(code, 0, "{log}");
    assert!(
        log.contains("startup files changed, prepared again"),
        "{log}"
    );
    assert!(!log.contains("disabled"), "{log}");
}

/// Serve tenant A before and after requests of tenant B that end in every possible way. Returns
/// what A sees.
fn a_b_a(options: &[&str]) -> String {
    let (s, _dir) = tenant_service(options);
    let first = s.get("/?t=a");
    assert_eq!(first.status, 200, "{first:?}\n{}", s.log());
    assert!(first.body.contains("\"tables\":0"), "{}", first.body);
    let worker = first.worker();
    let mut end_states = Vec::new();
    for how in [
        "normal",
        "exit",
        "exception",
        "fatal",
        "recursion",
        "timeout",
        "abort",
    ] {
        // B is another tenant that dirties everything it can and then ends in some way.
        if how == "abort" {
            let mut c = s.open("/?t=b&dirty=abort");
            let mut some = [0u8; 2000];
            c.read_exact(&mut some)
                .unwrap_or_else(|e| panic!("{options:?}: {e}\n{}", s.log()));
            drop(c);
            s.wait_log("client=gone");
        } else {
            let b = s.get(&format!("/?t=b&dirty={how}"));
            assert_eq!(b.worker(), worker, "{how}");
            assert!(b.complete, "{how}");
            end_states.push((how, b.status));
        }
        // Everything up to the end of the script ran, and only the timeout took its time.
        if let Some((_, status)) = end_states.last().filter(|(h, _)| *h == how) {
            assert!(matches!(status, 418 | 500), "{how}: {status}\n{}", s.log());
        }
        let again = s.get("/?t=a");
        assert_eq!(again.worker(), worker, "same process after {how}");
        assert_eq!(again.body, first.body, "state leaked after {how}");
        assert_eq!(again.status, first.status);
        assert_eq!(again.head, first.head, "headers after {how}");
    }
    assert_eq!(end_states[1], ("exit", 418));
    let (code, log) = s.stop();
    assert_eq!(code, 0, "{log}");
    // The log ties every one of those requests to the same worker.
    let pid = worker.split(':').nth(1).unwrap();
    let served = log
        .lines()
        .filter(|l| l.contains(&format!("worker=1 pid={pid} \"GET /\"")))
        .count();
    assert_eq!(served, 15, "{log}");
    assert_eq!(log.matches(" started").count(), 1, "{log}");
    assert!(!log.contains("disabled"), "{log}");
    first.body
}

#[test]
fn a_b_a_under_concurrency_disconnects_and_reloads() {
    let dir = temp_dir("concurrent");
    fs::write(
        dir.join("index.php"),
        r#"<?php
class T { public static $who = null; }
if (T::$who !== null || isset($GLOBALS['who'])) { echo "LEAK"; exit; }
T::$who = $GLOBALS['who'] = $_GET['t'];
session_start();
$_SESSION['who'] = $_SESSION['who'] ?? $_GET['t'];
usleep(500);
if ($_GET['end'] === '1') throw new Exception('x');
echo T::$who, '|', $GLOBALS['who'], '|', $_SESSION['who'], '|', str_repeat($_GET['t'], 3000);
"#,
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=3", "--max-requests=40"]);
    let stop_reloads = Instant::now() + Duration::from_millis(1500);
    let workers = Mutex::new(std::collections::HashSet::new());
    thread::scope(|scope| {
        for client in 0..8 {
            let (s, workers) = (&s, &workers);
            scope.spawn(move || {
                for i in 0..60 {
                    let t = format!("c{client}r{i}");
                    if i % 7 == 3 {
                        drop(s.open(&format!("/?t={t}&end=0")));
                        continue;
                    }
                    let end = u8::from(i % 5 == 4);
                    let r = s.get(&format!("/?t={t}&end={end}"));
                    if end == 1 {
                        assert_eq!((r.status, r.body.as_str()), (500, ""));
                    } else {
                        assert_eq!(r.status, 200, "{r:?}");
                        assert!(r.complete);
                        assert_eq!(r.body, format!("{t}|{t}|{t}|{}", t.repeat(3000)));
                    }
                    workers.lock().unwrap().insert(r.worker());
                }
            });
        }
        scope.spawn(|| {
            while Instant::now() < stop_reloads {
                s.signal("-HUP");
                thread::sleep(Duration::from_millis(150));
            }
        });
    });
    let (code, log) = s.stop();
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("crashes=0 killed=0"), "{log}");
    assert!(
        workers.lock().unwrap().len() > 3,
        "workers were replaced on the way"
    );
}

#[test]
fn a_crash_is_logged_contained_and_never_retried() {
    let dir = temp_dir("crash");
    let ledger = dir.join("ledger.txt");
    fs::write(
        dir.join("index.php"),
        r#"<?php
if (isset($_GET['stream'])) { echo str_repeat('a', 10000); flush(); }
if (isset($_GET['slow'])) {
    file_put_contents(__DIR__ . '/ledger.txt', getmypid() . "\n", FILE_APPEND);
    sleep(10);
}
echo 'alive';
"#,
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=2"]);
    let mut effects = 0;
    for (path, status) in [("/?slow", 502), ("/?slow&stream", 200)] {
        let client = s.open(path);
        effects += 1;
        let pid = loop {
            let text = fs::read_to_string(&ledger).unwrap_or_default();
            if text.lines().count() == effects && text.ends_with('\n') {
                break text.lines().last().unwrap().parse().unwrap();
            }
            thread::sleep(Duration::from_millis(5));
        };
        kill("-KILL", pid);
        let r = Response::read(client);
        assert_eq!(r.status, status, "{r:?}");
        // A response that had begun must not look finished.
        assert_eq!(r.complete, status == 502, "{r:?}");
        s.wait_log(&format!("pid={pid} lost"));
        assert_eq!(s.get("/").body, "alive");
    }
    thread::sleep(Duration::from_millis(300));
    let text = fs::read_to_string(&ledger).unwrap();
    assert_eq!(text.lines().count(), 2, "one effect per request: {text}");
    let (_, log) = s.stop();
    assert!(
        log.contains("signal 9") && log.contains("crashes=2"),
        "{log}"
    );
}

#[test]
fn restarts_are_rate_limited() {
    let dir = temp_dir("storm");
    fs::write(dir.join("index.php"), "<?php echo getmypid();").unwrap();
    let s = Service::start(&dir, &["--workers=1"]);
    for _ in 0..7 {
        let pid = s.get("/").worker_pid();
        kill("-KILL", pid);
        s.wait_log(&format!("pid={pid} lost"));
    }
    s.wait_log("restarts limited");
    // It recovers by itself.
    assert_eq!(s.get("/").status, 200);
}

#[test]
fn a_call_blocked_outside_the_engine_is_killed() {
    let dir = temp_dir("blocked");
    let fifo = dir.join("pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        dir.join("index.php"),
        "<?php if (isset($_GET['b'])) fopen(__DIR__ . '/pipe', 'r'); echo 'ok';",
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=1", "--request-timeout=0.2"]);
    let first = s.get("/");
    assert_eq!(s.get("/?b").status, 504);
    let after = s.get("/");
    assert_eq!(after.body, "ok");
    assert_ne!(first.worker(), after.worker());
    assert!(s.stop().1.contains("killed=1"));
}

#[test]
fn the_queue_is_bounded_and_skips_absent_clients() {
    let dir = temp_dir("queue");
    fs::write(
        dir.join("index.php"),
        r#"<?php
file_put_contents(__DIR__ . '/ran.txt', $_GET['n'] . "\n", FILE_APPEND);
usleep((int) ($_GET['us'] ?? 0));
echo $_GET['n'];
"#,
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=1", "--queue=2", "--queue-timeout=0.6"]);
    let ran = || fs::read_to_string(dir.join("ran.txt")).unwrap_or_default();
    let step = || thread::sleep(Duration::from_millis(60));

    let running = s.open("/?n=1&us=400000");
    step();
    let absent = s.open("/?n=2");
    step();
    let waiting = s.open("/?n=3");
    step();
    let r = s.get("/?n=4");
    assert_eq!((r.status, r.header("Retry-After").is_some()), (503, true));
    drop(absent);
    assert_eq!(Response::read(running).body, "1");
    assert_eq!(Response::read(waiting).body, "3");
    assert_eq!(ran(), "1\n3\n", "neither 2 nor 4 may start");

    let running = s.open("/?n=5&us=1000000");
    step();
    assert_eq!(s.get("/?n=6").status, 503, "waited longer than allowed");
    assert_eq!(Response::read(running).body, "5");
    assert_eq!(ran(), "1\n3\n5\n");
    let (_, log) = s.stop();
    assert!(log.contains("QueueFull") && log.contains("QueueTimeout"));
    assert!(log.contains("ClientGone"));
}

#[test]
fn client_abort_follows_ignore_user_abort() {
    let dir = temp_dir("abort");
    fs::write(
        dir.join("index.php"),
        r#"<?php
register_shutdown_function(function () {
    file_put_contents(__DIR__ . '/' . $_GET['f'], '|shutdown' . connection_aborted(), FILE_APPEND);
});
ignore_user_abort($_GET['f'] === 'ignore');
for ($i = 0; $i < 60; $i++) { echo str_repeat('x', 100000); flush(); usleep(2000); }
file_put_contents(__DIR__ . '/' . $_GET['f'], 'end');
"#,
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=1"]);
    for (f, expected) in [("stop", "|shutdown1"), ("ignore", "end|shutdown1")] {
        let mut c = s.open(&format!("/?f={f}"));
        c.read_exact(&mut [0u8; 100]).unwrap();
        drop(c);
        // One worker: this answer means that the previous request is over.
        let _ = s.get("/missing.html");
        let got = fs::read_to_string(dir.join(f)).unwrap_or_default();
        assert_eq!(got, expected, "{}", s.log());
    }
}

#[test]
fn drain_finishes_accepted_requests_only() {
    let dir = temp_dir("drain");
    fs::write(
        dir.join("index.php"),
        "<?php usleep((int) $_GET['us']); echo 'done';",
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=1"]);
    let running = s.open("/?us=400000");
    thread::sleep(Duration::from_millis(60));
    let queued = s.open("/?us=1000");
    thread::sleep(Duration::from_millis(60));
    s.signal("-TERM");
    s.wait_log("draining");
    thread::sleep(Duration::from_millis(100));
    assert!(TcpStream::connect(&s.addr).is_err(), "listener is closed");
    assert_eq!(Response::read(running).body, "done");
    assert_eq!(Response::read(queued).body, "done");
    let mut s = s;
    assert_eq!(s.child.wait().unwrap().code(), Some(0));

    // Work beyond the drain timeout is reported, not silently dropped.
    let mut s = Service::start(&dir, &["--workers=1", "--drain-timeout=0.2"]);
    let _running = s.open("/?us=5000000");
    thread::sleep(Duration::from_millis(60));
    let pid = s
        .log()
        .split("pid=")
        .nth(1)
        .and_then(|t| t.split(' ').next().map(str::to_string))
        .unwrap();
    s.signal("-TERM");
    assert_eq!(s.child.wait().unwrap().code(), Some(1));
    s.wait_log("unfinished=1");
    thread::sleep(Duration::from_millis(100));
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "workers do not outlive the supervisor"
    );
}

#[test]
fn reload_switches_releases_and_rolls_back() {
    let dir = temp_dir("release");
    let release = |name: &str, code: &str| {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(
            dir.join(name).join("lib.php"),
            format!("<?php $v = '{name}';"),
        )
        .unwrap();
        fs::write(dir.join(name).join("index.php"), code).unwrap();
    };
    let app = "<?php usleep((int) ($_GET['us'] ?? 0)); require __DIR__ . '/lib.php'; echo $v;";
    release("v1", app);
    release("v2", app);
    release("v3", "<?php this is not php");
    let current = dir.join("current");
    let point = |name: &str| {
        let next = dir.join("next");
        std::os::unix::fs::symlink(dir.join(name), &next).unwrap();
        fs::rename(&next, &current).unwrap();
    };
    point("v1");
    let s = Service::start(&current, &["--workers=2"]);
    assert_eq!(s.get("/").body, "v1");
    point("v2");
    assert_eq!(s.get("/").body, "v1", "a moved link alone changes nothing");
    let running = s.open("/?us=300000");
    thread::sleep(Duration::from_millis(60));
    s.signal("-HUP");
    s.wait_log("generation 1 active");
    assert_eq!(s.get("/").body, "v2");
    assert_eq!(Response::read(running).body, "v1", "no mixed generations");

    point("v3");
    s.signal("-HUP");
    s.wait_log("reload rejected");
    assert_eq!(s.get("/").body, "v2", "a broken release never goes live");

    point("v1");
    s.signal("-HUP");
    s.wait_log("generation 2 active");
    assert_eq!(s.get("/").body, "v1", "rolled back");
    let (code, log) = s.stop();
    assert_eq!(code, 0);
    assert!(log.contains("crashes=0"), "{log}");
}

#[test]
fn restricted_profile_in_workers() {
    let dir = temp_dir("restricted");
    let data = temp_dir("restricted_data");
    fs::write(
        dir.join("index.php"),
        format!(
            r#"<?php
$data = '{}';
$out = [];
$out[] = @file_get_contents('/etc/hostname') === false;
$out[] = @file_put_contents(__DIR__ . '/x', '1') === false;
$out[] = file_put_contents("$data/x", '1') === 1;
$out[] = getenv('CUAPHP_TEST_SECRET') === false;
$out[] = @file_get_contents('/proc/self/environ') === false;
foreach (['sqlite:/tmp/cuaphp_denied.db', 'sqlite:file:/tmp/x?mode=rwc', 'pgsql:host=127.0.0.1;port=1'] as $dsn) {{
    try {{ new PDO($dsn); $out[] = false; }}
    catch (PDOException $e) {{ $out[] = str_contains($e->getMessage(), 'restricted profile denies'); }}
}}
$db = new PDO("sqlite:$data/ok.db");
foreach (["ATTACH '$data/other.db' AS o", "VACUUM INTO '$data/copy.db'"] as $sql) {{
    try {{ $db->exec($sql); $out[] = false; }} catch (PDOException $e) {{ $out[] = true; }}
}}
echo json_encode($out);
"#,
            data.display()
        ),
    )
    .unwrap();
    let s = Service::start(
        &dir,
        &[
            "--workers=1",
            "--profile=restricted",
            &format!("--allow-write={}", data.display()),
        ],
    );
    let r = s.get("/");
    let expected = format!("[{}]", ["true"; 10].join(","));
    assert_eq!(r.body, expected, "{}", s.log());
    let environ = fs::read(format!("/proc/{}/environ", r.worker_pid())).unwrap();
    assert!(!String::from_utf8_lossy(&environ).contains("CUAPHP_TEST_SECRET"));
}

/// Naming a startup file or a router allows that file, not what is next to it.
#[test]
fn startup_files_do_not_open_their_directory_to_restricted_workers() {
    let dir = temp_dir("startup_root");
    let boot = temp_dir("startup_boot");
    let route = temp_dir("startup_route");
    fs::write(boot.join("boot.php"), "<?php function booted() {}").unwrap();
    fs::write(boot.join("private"), "private").unwrap();
    fs::write(route.join("private"), "private").unwrap();
    let check = format!(
        "<?php echo json_encode([function_exists('booted'), @file_get_contents('{}/private'),
            @file_get_contents('{}/private')]);",
        boot.display(),
        route.display()
    );
    fs::write(route.join("router.php"), check).unwrap();
    for option in ["--bootstrap", "--preload"] {
        let options = [
            "--workers=1".to_string(),
            "--profile=restricted".to_string(),
            format!("{option}={}/boot.php", boot.display()),
            format!("--router={}/router.php", route.display()),
        ];
        let s = Service::start(&dir, &options.each_ref().map(String::as_str));
        assert_eq!(s.get("/").body, "[true,false,false]", "{}", s.log());
    }
}

#[test]
fn malformed_requests_do_not_reach_a_worker() {
    let dir = temp_dir("malformed");
    fs::write(dir.join("index.php"), "<?php echo json_encode($_GET);").unwrap();
    let s = Service::start(&dir, &["--workers=1", "--max-body=100"]);
    let send = |raw: &str| {
        let mut c = TcpStream::connect(&s.addr).unwrap();
        c.write_all(raw.as_bytes()).unwrap();
        Response::read(c).status
    };
    for (raw, status) in [
        ("GET\r\n\r\n", 400),
        ("POST / HTTP/1.1\r\nContent-Length: +5\r\n\r\nhello", 400),
        (
            "POST / HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello",
            400,
        ),
        ("POST / HTTP/1.1\r\nContent-Length: 101\r\n\r\n", 413),
    ] {
        assert_eq!(send(raw), status, "{raw:?}");
    }
    assert_eq!(
        s.get("/?a[]=1&a[]=2&b[k][x]=3&c.d=4").body,
        r#"{"a":["1","2"],"b":{"k":{"x":"3"}},"c_d":"4"}"#
    );
    assert!(s.stop().1.contains("requests=1 "));
}

/// Bodies of an acceptable size must not exhaust the memory of the supervisor together.
#[test]
fn request_bodies_share_one_limit() {
    let dir = temp_dir("bodies");
    let script = "<?php echo strlen(file_get_contents('php://input'));";
    fs::write(dir.join("index.php"), script).unwrap();
    let options = ["--workers=1", "--max-body=200000", "--max-bodies=300000"];
    let s = Service::start(&dir, &options);
    let start = |size: usize, now: usize| {
        let mut c = TcpStream::connect(&s.addr).unwrap();
        let head = format!(
            "POST / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {size}\r\n\r\n"
        );
        c.write_all(head.as_bytes()).unwrap();
        c.write_all(&vec![b'x'; now]).unwrap();
        c
    };
    // The first client keeps its place in memory for as long as it takes. If the second one is
    // faster, the first is refused, and they start again.
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < end, "never refused");
        let mut slow = start(200_000, 199_999);
        if !(0..20).any(|_| Response::read(start(150_000, 150_000)).status == 503) {
            continue;
        }
        assert_eq!(Response::read(start(5, 5)).body, "5");
        slow.write_all(b"x").unwrap();
        let answer = Response::read(slow);
        if answer.status == 200 {
            assert_eq!(answer.body, "200000");
            break;
        }
        assert_eq!(answer.status, 503);
    }
    // Everything has been given back.
    assert_eq!(Response::read(start(200_000, 200_000)).body, "200000");
    assert_eq!(s.stop().0, 0);
}

/// Read one HTTP response from a persistent connection without waiting for EOF.
fn read_framed_response(reader: &mut BufReader<TcpStream>) -> Response {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF while reading headers: {head:?}");
        if line == "\r\n" {
            break;
        }
        head.push_str(&line);
    }
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let cl = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.trim().parse::<usize>().unwrap());
    let mut body = Vec::new();
    if let Some(len) = cl {
        body.resize(len, 0);
        reader.read_exact(&mut body).unwrap();
    }
    Response {
        status,
        head: head.trim_end_matches("\r\n").to_string(),
        body: String::from_utf8_lossy(&body).into_owned(),
        complete: true,
    }
}

/// HTTP/1.1 keep-alive reuses the TCP socket across sequential and pipelined requests while
/// preserving strict A->B->A request isolation and closing cleanly on HTTP/1.0, `Connection: close`,
/// errors, or drain.
#[test]
fn http11_keep_alive_pipelining_isolation_and_drain() {
    let dir = temp_dir("keepalive");
    fs::write(
        dir.join("index.php"),
        r#"<?php
$id = $_GET['id'] ?? 'none';
if ($id === 'pollute') {
    $GLOBALS['leaked'] = 'secret';
    define('LEAKED_CONST', 1);
    ini_set('precision', '4');
    date_default_timezone_set('Asia/Tokyo');
    header('X-Tag: polluted');
    echo 'polluted';
} elseif ($id === 'close') {
    header('Connection: close');
    echo 'bye';
} else {
    $clean = !isset($GLOBALS['leaked'])
        && !defined('LEAKED_CONST')
        && ini_get('precision') !== '4'
        && date_default_timezone_get() !== 'Asia/Tokyo';
    echo json_encode(['id' => $id, 'clean' => $clean]);
}
"#,
    )
    .unwrap();
    let s = Service::start(&dir, &["--workers=1", "--drain-timeout=10"]);

    // 1. Sequential keep-alive reuse + A->B->A isolation over one TCP socket (including idle poll
    // parking between requests).
    let stream = TcpStream::connect(&s.addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    for (req_path, expect_body) in [
        ("/?id=a1", r#"{"id":"a1","clean":true}"#),
        ("/?id=pollute", "polluted"),
        ("/?id=a2", r#"{"id":"a2","clean":true}"#),
    ] {
        write!(
            reader.get_mut(),
            "GET {req_path} HTTP/1.1\r\nHost: test\r\n\r\n"
        )
        .unwrap();
        let r = read_framed_response(&mut reader);
        assert_eq!(r.status, 200);
        assert_eq!(r.body, expect_body);
        assert_eq!(
            r.header("Connection").as_deref(),
            Some("keep-alive"),
            "{}",
            r.head
        );
        // Pause briefly so the connection parks in `poll(2)` and wakes back up on the next request.
        thread::sleep(Duration::from_millis(40));
    }

    // 2. Pipelined HTTP/1.1 requests sent in a single write both succeed intact.
    reader
        .get_mut()
        .write_all(
            b"GET /?id=p1 HTTP/1.1\r\nHost: test\r\n\r\n\
              GET /?id=p2 HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let p1 = read_framed_response(&mut reader);
    let p2 = read_framed_response(&mut reader);
    assert_eq!(p1.body, r#"{"id":"p1","clean":true}"#);
    assert_eq!(p1.header("Connection").as_deref(), Some("keep-alive"));
    assert_eq!(p2.body, r#"{"id":"p2","clean":true}"#);
    assert_eq!(p2.header("Connection").as_deref(), Some("close"));
    let mut eof = [0u8; 1];
    assert_eq!(
        reader.read(&mut eof).unwrap(),
        0,
        "expected EOF after close"
    );

    // 3. HTTP/1.0 and script-requested `Connection: close` close immediately.
    let mut h10 = TcpStream::connect(&s.addr).unwrap();
    h10.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    h10.write_all(b"GET /?id=v10 HTTP/1.0\r\nHost: test\r\n\r\n")
        .unwrap();
    let r10 = Response::read(h10);
    assert_eq!(r10.status, 200);
    assert_eq!(r10.header("Connection").as_deref(), Some("close"));

    let mut hclose = TcpStream::connect(&s.addr).unwrap();
    hclose
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    hclose
        .write_all(b"GET /?id=close HTTP/1.1\r\nHost: test\r\n\r\n")
        .unwrap();
    let rclose = Response::read(hclose);
    assert_eq!(rclose.status, 200);
    assert_eq!(rclose.body, "bye");
    assert_eq!(rclose.header("Connection").as_deref(), Some("close"));

    // 4. Parked idle keep-alive sockets must NOT stall graceful drain (drain-timeout=10s).
    let idle_stream = TcpStream::connect(&s.addr).unwrap();
    idle_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut idle_reader = BufReader::new(idle_stream);
    idle_reader
        .get_mut()
        .write_all(b"GET /?id=parked HTTP/1.1\r\nHost: test\r\n\r\n")
        .unwrap();
    let parked = read_framed_response(&mut idle_reader);
    assert_eq!(parked.status, 200);
    assert_eq!(parked.header("Connection").as_deref(), Some("keep-alive"));
    thread::sleep(Duration::from_millis(50));

    let started_stop = Instant::now();
    let (code, log) = s.stop();
    let elapsed = started_stop.elapsed();
    assert_eq!(code, 0, "{log}");
    assert!(
        elapsed < Duration::from_secs(3),
        "idle keep-alive connection stalled drain: {elapsed:?}\n{log}"
    );
    assert!(log.contains("unfinished=0"), "{log}");
    // Peer receives EOF once drain closes the parked socket.
    let mut buf = [0u8; 1];
    assert_eq!(idle_reader.read(&mut buf).unwrap(), 0);
}

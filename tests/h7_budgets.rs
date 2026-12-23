#![forbid(unsafe_code)]
//! H7: independent budgets, and long-running CLI processes.

use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
    time: Duration,
}

fn run(options: &[&str], code: &str) -> Output {
    let start = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(options)
        .args(["-r", code])
        .output()
        .unwrap();
    Output {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        time: start.elapsed(),
    }
}

fn temp_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("cuaphp_h7_{name}_{}", std::process::id()))
}

#[test]
fn each_budget_ends_the_script_and_still_runs_shutdown_functions() {
    let shutdown = "register_shutdown_function(function () { echo 'shutdown'; });";
    let cases: &[(&[&str], &str, &str)] = &[
        (
            &["-d", "memory_limit=8M"],
            "while (true) $a[] = str_repeat('x', 1000);",
            "Allowed memory size of 8388608 bytes exhausted",
        ),
        (
            &["-d", "memory_limit=8M"],
            "$s = str_repeat('x', 50000000);",
            "Allowed memory size of 8388608 bytes exhausted",
        ),
        (
            &["-d", "memory_limit=8M"],
            "$s = 'x'; while (true) $s .= $s;",
            "Allowed memory size of 8388608 bytes exhausted",
        ),
        (
            &["-d", "max_execution_time=1"],
            "while (true) {}",
            "Maximum execution time of 1 second exceeded",
        ),
        (
            &["-d", "max_execution_time=1"],
            "function f() { return 1; } while (true) f();",
            "Maximum execution time of 1 second exceeded",
        ),
        (
            &["--max-wall-time=0.3"],
            "while (true) usleep(1000);",
            "Maximum wall-clock time",
        ),
        (
            &["--max-wall-time=0.3"],
            "try { sleep(60); echo 'after'; } catch (Throwable $e) { echo 'caught'; } finally { echo 'finally'; }",
            "Maximum wall-clock time",
        ),
    ];
    std::thread::scope(|s| {
        for (options, code, message) in cases {
            s.spawn(move || {
                let r = run(options, &format!("{shutdown} {code}"));
                assert_eq!(r.code, 255, "{code}: {}", r.stderr);
                assert!(r.stderr.contains(message), "{code}: {}", r.stderr);
                assert_eq!(r.stdout, "shutdown", "{code}");
                assert!(r.time < Duration::from_secs(8), "{code}: {:?}", r.time);
            });
        }
    });
}

#[test]
fn deep_recursion_and_long_expressions_do_not_abort_the_process() {
    let r = run(
        &["-d", "memory_limit=-1"],
        "function f($n) { return f($n + 1) + 1; } f(0);",
    );
    assert_eq!(r.code, 255, "{}", r.stderr);
    let r = run(
        &[],
        "function f($n) { return $n ? 1 + f($n - 1) : 0; } echo f(20000);",
    );
    assert_eq!(r.stdout, "20000", "{}", r.stderr);
    let sum = format!("echo {};", vec!["1"; 5000].join("+"));
    assert_eq!(run(&[], &sum).stdout, "5000");
    let r = run(&[], &format!("echo {};", vec!["1"; 30000].join("+")));
    assert!(
        r.code == 255 && r.stderr.contains("Parse error"),
        "{}",
        r.stderr
    );
}

#[test]
fn database_waits_end_at_the_wall_deadline() {
    let limit = &["--max-wall-time=0.4"];
    let r = run(
        limit,
        "$db = new PDO('sqlite::memory:');
         $db->query('WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c) SELECT count(*) FROM c');
         echo 'after';",
    );
    assert!(r.stderr.contains("Maximum wall-clock time"), "{}", r.stderr);
    assert_eq!(r.stdout, "");
    assert!(r.time < Duration::from_secs(4), "{:?}", r.time);

    // Another connection holds the lock. Repeated, as the wait must never end before the deadline.
    for _ in 0..10 {
        let db = temp_file("lock.db");
        let r = run(
            &["--max-wall-time=0.1"],
            &format!(
                "$a = new PDO('sqlite:{0}'); $a->exec('CREATE TABLE t (x)'); $a->exec('BEGIN EXCLUSIVE');
                 $b = new PDO('sqlite:{0}'); $b->exec('INSERT INTO t VALUES (1)'); echo 'after';",
                db.display()
            ),
        );
        let _ = fs::remove_file(&db);
        assert!(r.stderr.contains("Maximum wall-clock time"), "{}", r.stderr);
        assert!(r.stdout.is_empty() && r.time < Duration::from_secs(4));
    }

    // A server that accepts and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let r = run(
        limit,
        &format!("new PDO('pgsql:host=127.0.0.1;port={port};dbname=x', 'u', 'p'); echo 'after';"),
    );
    assert!(r.stderr.contains("Maximum wall-clock time"), "{}", r.stderr);
    assert!(r.stdout.is_empty() && r.time < Duration::from_secs(4));
}

#[test]
fn queue_worker_memory_does_not_grow() {
    let db = temp_file("jobs.db");
    let _ = fs::remove_file(&db);
    let r = run(
        &["-d", "memory_limit=32M"],
        &format!(
            r#"
class Job {{ public $links = []; public function __construct(public int $id, public string $payload) {{}} }}
class Failed extends Exception {{}}
function handle(Job $job): string {{
    $other = new Job(-$job->id, $job->payload);
    $job->links[] = $other;
    $other->links[] = $job; // garbage only the cycle collector can free
    if ($job->id % 10 === 0) throw new Failed("job {{$job->id}}");
    return strtoupper($job->payload);
}}
$db = new PDO('sqlite:{}');
$db->exec('CREATE TABLE jobs (id INTEGER PRIMARY KEY, payload TEXT, state TEXT)');
$db->beginTransaction();
$insert = $db->prepare('INSERT INTO jobs (payload, state) VALUES (?, ?)');
for ($i = 0; $i < 6000; $i++) $insert->execute([str_repeat('p', 100), 'new']);
$db->commit();
$samples = [];
$done = $failed = 0;
$db->beginTransaction();
while ($row = $db->query("SELECT id, payload FROM jobs WHERE id = " . ($done + $failed + 1))->fetch(PDO::FETCH_ASSOC)) {{
    try {{
        handle(new Job((int) $row['id'], $row['payload']));
        $state = 'done';
        $done++;
    }} catch (Failed $e) {{
        $state = 'failed';
        $failed++;
    }}
    $db->prepare('UPDATE jobs SET state = ? WHERE id = ?')->execute([$state, $row['id']]);
    if (($done + $failed) % 1000 === 0) {{ gc_collect_cycles(); $samples[] = memory_get_usage(); }}
}}
$db->commit();
echo json_encode([$done, $failed, $samples, memory_get_peak_usage()]);
"#,
            db.display()
        ),
    );
    let _ = fs::remove_file(&db);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let numbers: Vec<i64> = r
        .stdout
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect();
    assert_eq!(numbers[..2], [5400, 600], "{}", r.stdout);
    let samples = &numbers[2..8];
    // After warm-up, 4000 more jobs may not cost more than a few bytes each.
    let slope = (samples[5] - samples[1]) as f64 / 4000.0;
    assert!(slope < 4.0, "{slope} bytes per job: {}", r.stdout);
}

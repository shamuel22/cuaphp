//! Regression tests for the remaining core engine & PDO contracts:
//! - User classes extending `Exception` / `RuntimeException`
//! - Shared variable scope in `include`/`require` + `global $x`
//! - Array destructuring (`[$a, $b] = ...`, `list(...)`, keyed, skipped, nested)
//! - Argument unpacking (`...$args`) across functions, methods, constructors, built-ins, generators
//! - Property array append & nested writes (`$this->items[] = $x`, `$obj->map['k'][] = $v`)
//! - User `Iterator` & `IteratorAggregate` objects in `foreach`
//! - `PDOStatement::bindParam()` by reference vs `bindValue()` eager
//! - Real PostgreSQL 18 TLS (`require`, `verify-ca`, `verify-full`) + SCRAM-SHA-256 auth

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cuaphp::host::BufferHost;
use cuaphp::vm::{ExecutionBudget, Vm};
use cuaphp::{compile, source_from_bytes};

static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run PHP code through cuaPHP and assert zero live heap leaks after shutdown.
fn run_clean(code: &str) -> String {
    let src = source_from_bytes("test.php", code.as_bytes().to_vec());
    let prog = compile(&src).expect("compile");
    let mut vm = Vm::new(ExecutionBudget::default());
    let mut host = BufferHost::default();
    let outcome = vm.execute(&prog, &mut host).expect("execute");
    assert_eq!(
        outcome.exit_code,
        0,
        "stderr: {}",
        String::from_utf8_lossy(&host.stderr)
    );
    let h = vm.heap();
    assert_eq!(
        (
            h.live_arrays(),
            h.live_refs(),
            h.live_objects(),
            h.live_closures(),
            h.live_generators(),
        ),
        (0, 0, 0, 0, 0),
        "heap leaked live values after VM shutdown"
    );
    String::from_utf8_lossy(&host.stdout).into_owned()
}

#[test]
fn user_exception_subclasses_inheritance_callbacks_and_generators() {
    let out = run_clean(
        r#"<?php
class AppException extends RuntimeException {
    public string $tag;
    public function __construct(string $msg, int $code = 0, ?Throwable $prev = null, string $tag = 'app') {
        parent::__construct($msg, $code, $prev);
        $this->tag = $tag;
    }
    public function label(): string {
        return $this->tag . ':' . $this->getMessage() . '#' . $this->getCode();
    }
}

class BillingException extends AppException {}
class SimpleEx extends Exception {}

// 1. Direct throw/catch with identity, instanceof, custom properties/methods, previous chain
$root = new SimpleEx('root cause', 7);
$orig = new BillingException('declined', 402, $root, 'billing');
try {
    throw $orig;
} catch (BillingException $e) {
    echo ($e === $orig ? 'same' : 'diff'), "\n";
    echo ($e instanceof BillingException ? '1' : '0'),
         ($e instanceof AppException ? '1' : '0'),
         ($e instanceof RuntimeException ? '1' : '0'),
         ($e instanceof Exception ? '1' : '0'),
         ($e instanceof Throwable ? '1' : '0'), "\n";
    echo $e->label(), "\n";
    echo $e->getPrevious()->getMessage(), '|', $e->getPrevious()->getCode(), "\n";
}

// 2. Caught as base Exception
try {
    throw new SimpleEx('plain', 99);
} catch (Exception $e) {
    echo $e->getMessage(), '|', $e->getCode(), "\n";
}

// 3. Built-in Exception wrapping user subclass as $previous
try {
    throw new RuntimeException('outer', 500, new BillingException('inner', 402, null, 'pay'));
} catch (Throwable $e) {
    echo $e->getMessage(), '->', $e->getPrevious()->label(), "\n";
}

// 4. Crossing native callback (`array_map`)
try {
    array_map(function ($x) {
        if ($x === 2) {
            throw new BillingException('boom', 2, null, 'cb');
        }
        return $x;
    }, [1, 2, 3]);
} catch (AppException $e) {
    echo 'cb:', $e->label(), "\n";
}

// 5. Thrown into generator via `Generator::throw()`
function gen() {
    try {
        yield 'ready';
    } catch (AppException $e) {
        yield 'caught:' . $e->label();
    }
}
$g = gen();
echo $g->current(), "\n";
echo $g->throw(new BillingException('injected', 3, null, 'gen')), "\n";
"#,
    );
    assert_eq!(
        out,
        "same\n11111\nbilling:declined#402\nroot cause|7\nplain|99\nouter->pay:inner#402\ncb:cb:boom#2\nready\ncaught:gen:injected#3\n"
    );
}

#[test]
fn shared_include_scope_and_global_keyword() {
    let dir = TempDir::new("cuaphp_include_scope");
    fs::write(
        dir.0.join("inc_a.php"),
        r#"<?php
$counter += 5;
$from_a = "hello_$name";
include __DIR__ . '/inc_b.php';
return $counter * 2;
"#,
    )
    .unwrap();
    fs::write(
        dir.0.join("inc_b.php"),
        r#"<?php
$from_b = $from_a . '_nested';
$counter += 1;
"#,
    )
    .unwrap();
    fs::write(
        dir.0.join("inc_method.php"),
        r#"<?php
$result = $this->prefix . ':' . $local;
"#,
    )
    .unwrap();

    let main_path = dir.0.join("main.php");
    let main_code = r#"<?php
$counter = 10;
$name = 'phpx';
$ret = include __DIR__ . '/inc_a.php';
echo "$counter|$from_a|$from_b|$ret\n";

$g = 100;
function bump(): void {
    global $g, $from_b, $created_in_fn;
    $g += 23;
    $from_b .= '!';
    $created_in_fn = 'born';
}
bump();
echo "$g|$from_b|$created_in_fn\n";

class Greeter {
    private string $prefix = 'HI';
    public function run(string $local): string {
        $result = '';
        include __DIR__ . '/inc_method.php';
        return $result;
    }
}
$gr = new Greeter();
echo $gr->run('world'), "\n";
"#;
    fs::write(&main_path, main_code).unwrap();

    let src = source_from_bytes(main_path, main_code.as_bytes().to_vec());
    let prog = compile(&src).expect("compile");
    let mut vm = Vm::new(ExecutionBudget::default());
    let mut host = BufferHost::default();
    vm.execute(&prog, &mut host).expect("execute");
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        "16|hello_phpx|hello_phpx_nested|32\n123|hello_phpx_nested!|born\nHI:world\n"
    );
    let h = vm.heap();
    assert_eq!(
        (h.live_arrays(), h.live_refs(), h.live_objects()),
        (0, 0, 0),
        "include/global leaked heap objects"
    );
}

#[test]
fn destructuring_unpacking_property_array_append_and_user_iterator() {
    let out = run_clean(
        r#"<?php
// 1. Array destructuring: positional, list(), skipped, keyed, nested, into properties
[$a, $b] = [10, 20];
list(, $second, , $fourth) = ['x', 'y', 'z', 'w'];
['host' => $h, 'port' => $p] = ['port' => 5432, 'host' => 'db'];
[$head, [$m1, $m2]] = [1, [2, 3]];
echo "$a,$b|$second,$fourth|$h:$p|$head,$m1,$m2\n";

// 2. Argument unpacking (functions, methods, constructors, built-ins, named keys, generator)
function combine(int $a, int $b, int $c = 0): string {
    return "$a-$b-$c";
}
echo combine(...[1, 2, 3]), "\n";
echo combine(...['c' => 9, 'a' => 4, 'b' => 5]), "\n";
echo max(...[3, 19, 7]), "\n";

function nums() {
    yield 6;
    yield 7;
    yield 8;
}
echo combine(...nums()), "\n";

class Box {
    public array $items = [];
    public array $map = [];
    public function __construct(public string $label, int $x, int $y) {
        $this->items[] = $x;
        $this->items[] = $y;
    }
    public function addAll(int ...$vals): void {
        foreach ($vals as $v) {
            $this->items[] = $v;
        }
    }
}
$box = new Box(...['b1', 10, 20]);
$box->addAll(...[30, 40]);
$box->map['a'][] = 'one';
$box->map['a'][] = 'two';
$box->map['n'] = 5;
$box->map['n'] += 3;
$box->map['n']++;
$box->map['opt'] ??= 'set';
$box->map['opt'] ??= 'ignored';
$copy = $box->items;
$box->items[] = 50;
unset($box->map['a'][0]);
echo $box->label, ':', implode(',', $box->items), '|copy:', implode(',', $copy), "\n";
echo $box->map['n'], '|', $box->map['opt'], '|', (isset($box->map['a'][0]) ? 'y' : 'n'), '|', $box->map['a'][1], "\n";

// 3. User Iterator & IteratorAggregate in foreach
class RangeIter implements Iterator {
    private int $cur;
    public function __construct(private int $start, private int $end) {
        $this->cur = $start;
    }
    public function rewind(): void { $this->cur = $this->start; }
    public function valid(): bool { return $this->cur <= $this->end; }
    public function current(): mixed { return $this->cur * 10; }
    public function key(): mixed { return 'k' . $this->cur; }
    public function next(): void { $this->cur++; }
}

class RangeAggregate implements IteratorAggregate {
    public function __construct(private int $s, private int $e) {}
    public function getIterator(): Traversable {
        return new RangeIter($this->s, $this->e);
    }
}

$pairs = [];
foreach (new RangeIter(1, 3) as $k => $v) {
    $pairs[] = "$k=$v";
}
echo implode(',', $pairs), "\n";

$pairs2 = [];
foreach (new RangeAggregate(2, 4) as $k => $v) {
    $pairs2[] = "$k=$v";
    if ($v === 30) {
        break;
    }
}
echo implode(',', $pairs2), "\n";

// 4. Unpacking non-iterable throws TypeError
try {
    combine(...42);
} catch (TypeError $e) {
    echo "unpack_type_error\n";
}
"#,
    );
    assert_eq!(
        out,
        "10,20|y,w|db:5432|1,2,3\n1-2-3\n4-5-9\n19\n6-7-8\nb1:10,20,30,40,50|copy:10,20,30,40\n9|set|n|two\nk1=10,k2=20,k3=30\nk2=20,k3=30\nunpack_type_error\n"
    );
}

#[test]
fn pdo_bind_param_by_reference_and_rejects_literal() {
    let out = run_clean(
        r#"<?php
$pdo = new PDO('sqlite::memory:');
$pdo->exec('CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, qty INT)');

// bindParam binds by reference (value read at execute() time!)
$stmt = $pdo->prepare('INSERT INTO items (name, qty) VALUES (:name, :qty)');
$name = 'ignored_initial';
$qty = 0;
$stmt->bindParam(':name', $name);
$stmt->bindParam(':qty', $qty);

$name = 'apple';
$qty = 3;
$stmt->execute();

$name = 'banana';
$qty = 7;
$stmt->execute();

// bindValue captures eagerly at bindValue() time
$stmt2 = $pdo->prepare('INSERT INTO items (name, qty) VALUES (?, ?)');
$vname = 'cherry';
$vqty = 11;
$stmt2->bindValue(1, $vname);
$stmt2->bindValue(2, $vqty);
$vname = 'mutated_after_bind';
$vqty = 999;
$stmt2->execute();

$rows = $pdo->query('SELECT name, qty FROM items ORDER BY id')->fetchAll(PDO::FETCH_ASSOC);
foreach ($rows as $r) {
    echo $r['name'], ':', $r['qty'], "\n";
}

// Passing a literal to bindParam throws Error
try {
    $stmt2->bindParam(1, 'literal');
    echo "unexpected\n";
} catch (Error $e) {
    echo "ref_error\n";
}
"#,
    );
    assert_eq!(out, "apple:3\nbanana:7\ncherry:11\nref_error\n");
}

fn find_pg_bin() -> Option<PathBuf> {
    let entries = fs::read_dir("/usr/lib/postgresql").ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path().join("bin")))
        .filter(|p| p.join("initdb").is_file() && p.join("pg_ctl").is_file())
        .collect();
    versions.sort();
    versions.pop()
}

struct PgTlsGuard {
    pg_ctl: PathBuf,
    pgdata: PathBuf,
    _tmp: TempDir,
}

impl Drop for PgTlsGuard {
    fn drop(&mut self) {
        let _ = Command::new(&self.pg_ctl)
            .args([
                "-D",
                self.pgdata.to_str().unwrap(),
                "-m",
                "immediate",
                "stop",
            ])
            .output();
    }
}

fn generate_self_signed_cert(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let key = dir.join("server.key");
    let crt = dir.join("server.crt");
    let status = Command::new("openssl")
        .args([
            "req",
            "-new",
            "-x509",
            "-days",
            "1",
            "-nodes",
            "-newkey",
            "rsa:2048",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            key.to_str().unwrap(),
            "-out",
            crt.to_str().unwrap(),
        ])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&key, fs::Permissions::from_mode(0o600));
    }
    Some((key, crt))
}

#[test]
fn pgsql_real_tls_and_scram_sha_256() {
    let Some(pg_bin) = find_pg_bin() else {
        eprintln!("skipping pgsql_real_tls_and_scram_sha_256: PostgreSQL not installed");
        return;
    };
    let tmp = TempDir::new("cuaphp_pg_tls_scram");
    let pgdata = tmp.0.join("pgdata");
    let pwfile = tmp.0.join("pw.txt");
    fs::write(&pwfile, "s3cr3t_scram_pass\n").unwrap();

    let init = Command::new(pg_bin.join("initdb"))
        .args([
            "-D",
            pgdata.to_str().unwrap(),
            "-U",
            "cuaphp_tls",
            "--auth=scram-sha-256",
            "--pwfile",
            pwfile.to_str().unwrap(),
            "--no-sync",
        ])
        .output()
        .expect("initdb");
    assert!(
        init.status.success(),
        "initdb failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let Some((key, crt)) = generate_self_signed_cert(&pgdata) else {
        eprintln!("skipping pgsql_real_tls_and_scram_sha_256: openssl CLI unavailable");
        return;
    };

    // Enforce SCRAM-SHA-256 over SSL for TCP connections!
    let hba = "hostssl all all 127.0.0.1/32 scram-sha-256\nhostssl all all ::1/128 scram-sha-256\n";
    fs::write(pgdata.join("pg_hba.conf"), hba).unwrap();

    let sock = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    drop(sock);

    let pg_conf = format!(
        "listen_addresses = '127.0.0.1'\nport = {port}\nunix_socket_directories = '{}'\nssl = on\nssl_cert_file = '{}'\nssl_key_file = '{}'\n",
        tmp.0.display(),
        crt.display(),
        key.display()
    );
    fs::OpenOptions::new()
        .append(true)
        .open(pgdata.join("postgresql.conf"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, pg_conf.as_bytes()))
        .unwrap();

    let log_path = tmp.0.join("pg.log");
    let start = Command::new(pg_bin.join("pg_ctl"))
        .args([
            "-D",
            pgdata.to_str().unwrap(),
            "-l",
            log_path.to_str().unwrap(),
            "-w",
            "start",
        ])
        .output()
        .expect("pg_ctl start");
    assert!(
        start.status.success(),
        "pg_ctl start failed: {} {}",
        String::from_utf8_lossy(&start.stderr),
        fs::read_to_string(&log_path).unwrap_or_default()
    );

    let _guard = PgTlsGuard {
        pg_ctl: pg_bin.join("pg_ctl"),
        pgdata,
        _tmp: tmp,
    };

    // Wait briefly until port accepts connections.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let crt_str = crt.to_string_lossy();
    let script = format!(
        r#"<?php
// 1. sslmode=require + SCRAM-SHA-256 succeeds
$p1 = new PDO("pgsql:host=127.0.0.1;port={port};dbname=postgres;sslmode=require", "cuaphp_tls", "s3cr3t_scram_pass");
echo "req:", $p1->query("SELECT 21 + 21")->fetchColumn(), "\n";

// 2. sslmode=verify-ca with matching CA succeeds
$p2 = new PDO("pgsql:host=127.0.0.1;port={port};dbname=postgres;sslmode=verify-ca;sslrootcert={crt_str}", "cuaphp_tls", "s3cr3t_scram_pass");
echo "ca:", $p2->query("SELECT 'tls_ok'")->fetchColumn(), "\n";

// 3. sslmode=verify-full with localhost SAN succeeds
$p3 = new PDO("pgsql:host=localhost;port={port};dbname=postgres;sslmode=verify-full;sslrootcert={crt_str}", "cuaphp_tls", "s3cr3t_scram_pass");
echo "full:", $p3->query("SELECT current_user")->fetchColumn(), "\n";

// 4. sslmode=verify-ca WITHOUT trusted CA must fail (never silently bypass verification!)
try {{
    new PDO("pgsql:host=127.0.0.1;port={port};dbname=postgres;sslmode=verify-ca", "cuaphp_tls", "s3cr3t_scram_pass");
    echo "BAD_CA_PASS\n";
}} catch (PDOException $e) {{
    echo "ca_rejected:", $e->getCode(), "\n";
}}

// 5. Wrong SCRAM password must fail with SQLSTATE 28P01
try {{
    new PDO("pgsql:host=127.0.0.1;port={port};dbname=postgres;sslmode=require", "cuaphp_tls", "wrong_pass");
    echo "BAD_PW_PASS\n";
}} catch (PDOException $e) {{
    echo "pw_rejected:", $e->getCode(), "\n";
}}
"#
    );

    let out = run_clean(&script);
    assert_eq!(
        out,
        "req:42\nca:tls_ok\nfull:cuaphp_tls\nca_rejected:08006\npw_rejected:28P01\n"
    );

    // The elapsed-time limit also ends a wait for a reply inside TLS.
    let started = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["--max-wall-time=1", "-r"])
        .arg(format!(
            "$p = new PDO('pgsql:host=127.0.0.1;port={port};dbname=postgres;sslmode=require', 'cuaphp_tls', 's3cr3t_scram_pass');
             echo 'connected'; $p->query('SELECT pg_sleep(30)'); echo 'after';"
        ))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.stdout, b"connected", "{stderr}");
    assert!(stderr.contains("Maximum wall-clock time"), "{stderr}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

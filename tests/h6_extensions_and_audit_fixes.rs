#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use phpx::host::BufferHost;
use phpx::http::{HttpServerConfig, start_http_server};
use phpx::vm::ExecutionBudget;
use phpx::{execute_source, source_from_bytes};

fn run_php(code: &[u8]) -> (i32, String, String) {
    let src = source_from_bytes("h6_ext_audit.php", code.to_vec());
    let mut host = BufferHost::default();
    let outcome = execute_source(&src, &mut host, ExecutionBudget::default()).expect("exec ok");
    (
        outcome.exit_code,
        String::from_utf8_lossy(&host.stdout).into_owned(),
        String::from_utf8_lossy(&host.stderr).into_owned(),
    )
}

#[test]
fn composer_laravel_extensions_pcre_hash_mb_ctype_filter_date_zlib_dom_tokenizer() {
    let code = r#"<?php
// 1. ext-pcre (libpcre2-8)
$m = [];
$ok = preg_match('/(?P<key>[a-z]+)=(\d+)/i', 'Order=42', $m);
echo $ok, ':', $m['key'], ':', $m[2], "\n";

$rep = preg_replace('/(\w+)=(\d+)/', '$1:$2!', 'a=1 b=2');
echo $rep, "\n";

$cb = preg_replace_callback('/\d+/', static fn($x) => (string)((int)$x[0] * 10), 'x=3 y=7');
echo $cb, "\n";

$parts = preg_split('/\s*,\s*/', 'one, two , ,three', -1, PREG_SPLIT_NO_EMPTY);
echo implode('|', $parts), "\n";

// 2. ext-hash + CSPRNG + base64/hex
echo hash('sha256', 'abc'), "\n";
echo hash_hmac('sha256', 'msg', 'secret'), "\n";
echo hash_equals('abc', 'abc') ? 'eq' : 'ne', ':', hash_equals('abc', 'abd') ? 'eq' : 'ne', "\n";
echo strlen(random_bytes(16)), ':', (random_int(10, 20) >= 10 ? 'ok' : 'bad'), "\n";
echo base64_decode(base64_encode('phpx-rocks')), ':', hex2bin(bin2hex('hi')), "\n";

// 3. ext-mbstring & ext-ctype & ext-filter
echo mb_strlen('ñandú'), ':', mb_substr('ñandú', 1, 3), ':', mb_strtoupper('ñandú'), "\n";
echo ctype_digit('12345') ? 'd' : 'n', ':', ctype_alpha('abc') ? 'a' : 'n', "\n";
echo filter_var('dev@phpx.io', FILTER_VALIDATE_EMAIL), ':', filter_var('bad@@', FILTER_VALIDATE_EMAIL) === false ? 'no' : 'yes', "\n";

// 4. ext-zlib
$gz = gzencode('hello world hello world hello world');
echo gzdecode($gz), "\n";

// 5. ext-date
$dt = new DateTimeImmutable('2026-12-21T10:30:00Z');
$dt2 = $dt->add(new DateInterval('P2DT1H'));
echo $dt->format('Y-m-d H:i'), ' -> ', $dt2->format('Y-m-d H:i'), "\n";

// 6. ext-dom & ext-tokenizer
$dom = new DOMDocument();
$dom->loadXML('<root><item>alpha</item><item>beta</item></root>');
$items = $dom->getElementsByTagName('item');
echo count($items), ':', $items[0]->textContent, ',', $items[1]->textContent, "\n";

$toks = token_get_all('<?php echo 1;');
echo count($toks) >= 2 ? 'tok_ok' : 'tok_bad', "\n";
"#;

    let (rc, out, err) = run_php(code.as_bytes());
    assert_eq!(rc, 0, "stderr: {err}");
    assert!(err.is_empty(), "unexpected stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "1:Order:42");
    assert_eq!(lines[1], "a:1! b:2!");
    assert_eq!(lines[2], "x=30 y=70");
    assert_eq!(lines[3], "one|two|three");
    assert_eq!(
        lines[4],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        lines[5],
        "fe4f9c418f683f034f6af90d1dd5b86ac0355dd96332c59cc74598d0736107f6"
    );
    assert_eq!(lines[6], "eq:ne");
    assert_eq!(lines[7], "16:ok");
    assert_eq!(lines[8], "phpx-rocks:hi");
    assert_eq!(lines[9], "5:and:ÑANDÚ");
    assert_eq!(lines[10], "d:a");
    assert_eq!(lines[11], "dev@phpx.io:no");
    assert_eq!(lines[12], "hello world hello world hello world");
    assert_eq!(lines[13], "2026-12-21 10:30 -> 2026-12-23 11:30");
    assert_eq!(lines[14], "2:alpha,beta");
    assert_eq!(lines[15], "tok_ok");
}

#[test]
fn engine_hooks_casts_bitwise_ob_and_interfaces() {
    let code = r#"<?php
class Box implements ArrayAccess, Countable, JsonSerializable, IteratorAggregate {
    private array $data;
    public function __construct(array $d) { $this->data = $d; }
    public function offsetGet(mixed $k): mixed { return $this->data[$k] ?? null; }
    public function offsetExists(mixed $k): bool { return isset($this->data[$k]); }
    public function offsetSet(mixed $k, mixed $v): void { $this->data[$k] = $v; }
    public function offsetUnset(mixed $k): void { unset($this->data[$k]); }
    public function count(): int { return count($this->data); }
    public function __toString(): string { return 'Box(' . count($this->data) . ')'; }
    public function jsonSerialize(): array { return ['box' => $this->data]; }
    public function __invoke(int $x): int { return $x * 2; }
    public function getIterator(): Iterator { yield from $this->data; }
}

ob_start();
$b = new Box(['a' => 10, 'b' => 20]);
echo $b['a'], '|', count($b), '|', $b, '|', $b(21), '|', json_encode($b), "\n";
$sum = 0;
foreach ($b as $v) { $sum += $v; }
echo $sum, "\n";
$captured = ob_get_clean();

// Bitwise, casts, ??, ?:, <=>, **
$x = null;
$x ??= (int)'42';
$bits = ((0x0F & 0x06) | 0x10) ^ 0x02;
$pow = 2 ** 8;
$cmp = (3 <=> 5) . ':' . (5 <=> 5) . ':' . (7 <=> 5);
$elvis = '' ?: 'elvis_ok';
echo $captured, $x, '|', $bits, '|', $pow, '|', $cmp, '|', $elvis, "\n";
"#;

    let (rc, out, err) = run_php(code.as_bytes());
    assert_eq!(rc, 0, "stderr: {err}");
    assert_eq!(
        out,
        "10|2|Box(2)|42|{\"box\":{\"a\":10,\"b\":20}}\n30\n42|20|256|-1:0:1|elvis_ok\n"
    );
}

#[test]
fn opus_audit_p0_regressions_vm_gc_exit_pdo_and_visibility() {
    // 1. exit() inside array_map callback MUST immediately stop execution
    let (rc, out, err) = run_php(
        br#"<?php
echo "before\n";
array_map(static function ($x) {
    echo "in_cb\n";
    exit(7);
    echo "after_exit_in_cb\n";
}, [1, 2]);
echo "after_map\n";
"#,
    );
    assert_eq!(rc, 7, "stderr: {err}");
    assert_eq!(out, "before\nin_cb\n");

    // 2. GC must NEVER free live enum cases, define() constants, or $_SERVER!
    // 3. json_encode must NOT leak private/protected properties!
    // 4. A::privateStatic() must throw Error!
    // 5. Array copy after foreach by-ref + unset must NOT alias!
    // 6. catch (LogicException) catches InvalidArgumentException!
    // 7. PDO preserves UTF-8 'ñandú' and throws HY093 on missing bind!
    let (rc2, out2, err2) = run_php(
        r#"<?php
enum Status: string { case Open = 'open'; }
define('MY_CONST', ['keep' => 'alive']);
gc_collect_cycles();
$noise = new stdClass();
$noise->name = 'HIJACK';
echo Status::Open->name, '|', MY_CONST['keep'], "\n";

class SecretUser {
    public string $name = 'Alice';
    private string $password = 's3cr3t';
    protected string $token = 'tok';
    private static function hidden(): string { return 'NOPE'; }
}
echo json_encode(new SecretUser()), "\n";
try {
    SecretUser::hidden();
    echo "static_leaked\n";
} catch (Error $e) {
    echo "static_blocked\n";
}

$a = [1, 2];
foreach ($a as &$v) {}
unset($v);
$b = $a;
$b[0] = 99;
echo $a[0], ',', $b[0], "\n";

try {
    throw new InvalidArgumentException('bad');
} catch (LogicException $e) {
    echo "caught_logic\n";
}

$pdo = new PDO('sqlite::memory:');
$pdo->exec("CREATE TABLE t (n TEXT); INSERT INTO t (n) VALUES ('ñandú');");
echo $pdo->query("SELECT n FROM t")->fetchColumn(), "\n";
try {
    $st = $pdo->prepare("SELECT * FROM t WHERE n = :missing");
    $st->execute([]);
    echo "hy093_missed\n";
} catch (PDOException $e) {
    echo $e->getCode(), "\n";
}
"#
        .as_bytes(),
    );
    assert_eq!(rc2, 0, "stderr: {err2}");
    assert_eq!(
        out2,
        "Open|alive\n{\"name\":\"Alice\"}\nstatic_blocked\n1,99\ncaught_logic\nñandú\nHY093\n"
    );
}

#[test]
fn opus_audit_p0_http_path_traversal_dos_and_header_splitting_blocked() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("phpx_http_sec_{uniq}"));
    let sess = std::env::temp_dir().join(format!("phpx_http_sec_sess_{uniq}"));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("index.php"),
        b"<?php header(\"X-Bad: ok\\r\\nSet-Cookie: hacked=1\"); echo 'safe';",
    )
    .unwrap();
    fs::write(root.join(".env"), b"SECRET=123").unwrap();
    fs::write(root.join("avatar.jpg"), b"<?php echo 'PWNED';").unwrap();

    let srv = start_http_server(HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: root.clone(),
        router: None,
        session_dir: sess.clone(),
        ..HttpServerConfig::default()
    })
    .expect("start server");

    let send_raw = |raw: &str| -> String {
        let mut s = TcpStream::connect(&srv.addr).expect("connect");
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        s.write_all(raw.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    };

    // 1. Path traversal blocked
    let r_trav = send_raw("GET /../../../etc/hostname HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(
        r_trav.starts_with("HTTP/1.1 404"),
        "traversal resp: {r_trav}"
    );

    // 2. Dotfile `.env` blocked
    let r_env = send_raw("GET /.env HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(r_env.starts_with("HTTP/1.1 404"), ".env resp: {r_env}");

    // 3. Non-PHP `avatar.jpg` NOT executed as PHP
    let r_jpg = send_raw("GET /avatar.jpg HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(!r_jpg.contains("PWNED"), "jpg executed: {r_jpg}");

    // 4. Huge Content-Length rejected cleanly with 413 (server does NOT abort!)
    let r_dos = send_raw(
        "POST /index.php HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4611686018427387904\r\n\r\n",
    );
    assert!(r_dos.starts_with("HTTP/1.1 413"), "dos resp: {r_dos}");

    // 5. Server still alive + CRLF response splitting rejected!
    let r_ok = send_raw("GET /index.php HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(r_ok.starts_with("HTTP/1.1 200"), "ok resp: {r_ok}");
    assert!(!r_ok.contains("hacked=1"), "CRLF split leaked: {r_ok}");
    assert!(r_ok.ends_with("safe"));

    srv.stop();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&sess);
}

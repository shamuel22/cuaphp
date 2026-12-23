#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cuaphp::host::BufferHost;
use cuaphp::http::{HttpServerConfig, start_http_server};
use cuaphp::vm::ExecutionBudget;
use cuaphp::{execute_source, source_from_bytes};

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn send_http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).expect("connect to http server");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write request");
    stream.flush().expect("flush request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body_part) = text.split_once("\r\n\r\n").expect("valid http response");
    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .expect("numeric status");
    let mut resp_headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    HttpResponse {
        status,
        headers: resp_headers,
        body: body_part.to_string(),
    }
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_php_script(code: &str) -> (i32, String, String) {
    let src = source_from_bytes("h6_inline.php", code.as_bytes().to_vec());
    let mut host = BufferHost::default();
    let outcome = execute_source(&src, &mut host, ExecutionBudget::default()).expect("php run ok");
    (
        outcome.exit_code,
        String::from_utf8_lossy(&host.stdout).into_owned(),
        String::from_utf8_lossy(&host.stderr).into_owned(),
    )
}

#[test]
fn classic_http_cookies_escaping_redirects_sessions_and_isolation() {
    let sess_dir = unique_temp_dir("cuaphp_h6_http_sess");
    let router =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/invoice-app/public/index.php");
    let server = start_http_server(HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: router.parent().unwrap().to_path_buf(),
        router: Some(router),
        session_dir: sess_dir.clone(),
        ..HttpServerConfig::default()
    })
    .expect("start http server");

    // 1. Multi-Set-Cookie preserved without folding + HTML escaping
    let r1 = send_http(
        &server.addr,
        "GET",
        "/?company=%3Cscript%3EA%26B%3C%2Fscript%3E",
        &[],
        "",
    );
    assert_eq!(r1.status, 200);
    assert_eq!(
        r1.body,
        "<h1>Invoices for &lt;script&gt;A&amp;B&lt;/script&gt;</h1>"
    );
    let set_cookies: Vec<&str> = r1
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        set_cookies.len(),
        2,
        "Set-Cookie headers must not be folded: {set_cookies:?}"
    );
    assert!(set_cookies[0].starts_with("theme=dark"));
    assert!(set_cookies[1].starts_with("locale=en"));

    // 2. Redirect 302
    let r2 = send_http(&server.addr, "GET", "/redirect", &[], "");
    assert_eq!(r2.status, 302);
    assert!(
        r2.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("location") && v == "/")
    );

    // 3. 404 Not Found
    let r404 = send_http(&server.addr, "GET", "/does-not-exist", &[], "");
    assert_eq!(r404.status, 404);
    assert_eq!(r404.body, "{\"error\":\"not_found\"}");

    // 4. Session A -> B -> A isolation check
    let s_a1 = send_http(
        &server.addr,
        "POST",
        "/session",
        &[("Content-Type", "application/json")],
        "{\"company\":\"CompanyA\"}",
    );
    assert_eq!(s_a1.status, 200);
    assert_eq!(s_a1.body, "{\"company\":\"CompanyA\"}");
    let sess_cookie = s_a1
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.split(';').next().unwrap().to_string())
        .expect("session cookie emitted");

    // Request B without cookie must NOT see CompanyA!
    let s_b = send_http(&server.addr, "GET", "/session", &[], "");
    assert_eq!(s_b.status, 200);
    assert_eq!(s_b.body, "{\"company\":null}");

    // Request A returns with its cookie and recovers CompanyA!
    let s_a2 = send_http(
        &server.addr,
        "GET",
        "/session",
        &[("Cookie", &sess_cookie)],
        "",
    );
    assert_eq!(s_a2.status, 200);
    assert_eq!(s_a2.body, "{\"company\":\"CompanyA\"}");

    server.stop();
    let _ = fs::remove_dir_all(&sess_dir);
}

#[test]
fn invoice_app_sqlite_scenarios_1_2_3_and_validation() {
    let tmp = unique_temp_dir("cuaphp_h6_sqlite_inv");
    let db_path = tmp.join("invoices.sqlite");
    let dsn = format!("sqlite:{}", db_path.display());

    // Initialize schema & seed Company A with 10 units @ 12,500 cents
    let init_php = format!(
        r#"<?php
$pdo = new PDO('{dsn}');
$pdo->exec('CREATE TABLE products (id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL, sku TEXT NOT NULL, unit_price_cents INTEGER NOT NULL, stock_qty INTEGER NOT NULL)');
$pdo->exec('CREATE TABLE invoices (id INTEGER PRIMARY KEY AUTOINCREMENT, company_id INTEGER NOT NULL, idempotency_key TEXT NOT NULL, total_cents INTEGER NOT NULL, qty INTEGER NOT NULL, UNIQUE(company_id, idempotency_key))');
$pdo->exec('CREATE TABLE invoice_lines (id INTEGER PRIMARY KEY AUTOINCREMENT, invoice_id INTEGER NOT NULL, product_id INTEGER NOT NULL, qty INTEGER NOT NULL, unit_price_cents INTEGER NOT NULL, line_total_cents INTEGER NOT NULL)');
$pdo->exec("INSERT INTO products (id, company_id, sku, unit_price_cents, stock_qty) VALUES (1, 1, 'WIDGET-A', 12500, 10)");
echo "seeded";
"#
    );
    let (rc, out, err) = run_php_script(&init_php);
    assert_eq!(rc, 0, "stderr: {err}");
    assert_eq!(out, "seeded");

    // Run Scenarios 1, 2, 3 through a dedicated wrapper script setting DSN explicitly (safe across parallel tests)
    let wrapper = tmp.join("router.php");
    let app_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/invoice-app/public/index.php");
    fs::write(
        &wrapper,
        format!(
            "<?php\nfunction open_db(): PDO {{ $p = new PDO('{}'); $p->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION); return $p; }}\n",
            dsn
        ),
    )
    .expect("write");
    // Better: pass INVOICE_DB_DSN via query/env? Even cleaner: test directly via a router that puts DSN in a dedicated script.
    // Let's write a tiny router that sets `$dsn`? Actually `examples/invoice-app/public/index.php` reads `getenv('INVOICE_DB_DSN')`.
    // For single-process Rust tests without mutating process env (unsafe in Rust 2024!), spawn `cphp` release/debug CLI or test via a wrapper file?
    // Wait: we can spawn `env::current_exe`? No, Cargo exposes `env!("CARGO_BIN_EXE_cphp")`! That tests the REAL `cphp -S` CLI binary in its own process with its own `INVOICE_DB_DSN` env var!
    let _ = fs::remove_file(&wrapper);

    // Pick a free ephemeral port cleanly.
    let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let addr = format!("127.0.0.1:{port}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-S", &addr, "-t"])
        .arg(app_path.parent().unwrap())
        .arg(&app_path)
        .env("INVOICE_DB_DSN", &dsn)
        .spawn()
        .expect("spawn cphp -S");

    // Wait for server socket to become ready.
    for _ in 0..50 {
        if TcpStream::connect(&addr).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    // Scenario 3 FIRST (on 10 units): fail after inventory deduction before COMMIT -> full rollback!
    let s3 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"idem-fail","fail_before_commit":true}"#,
    );
    assert_eq!(s3.status, 500, "body: {}", s3.body);
    assert!(s3.body.contains("transaction_rolled_back"));
    let inv_after_s3 = send_http(&addr, "GET", "/inventory?product_id=1", &[], "");
    assert_eq!(
        inv_after_s3.body,
        r#"{"product_id":1,"stock_qty":10,"unit_price_cents":12500,"invoice_count":0,"line_count":0}"#
    );

    // Scenario 1: Company A, 10 units -> invoice 2 @ 12,500 cents -> HTTP 201, total 25,000, 8 left
    let s1 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"idem-001"}"#,
    );
    assert_eq!(s1.status, 201, "body: {}", s1.body);
    assert_eq!(
        s1.body,
        r#"{"id":1,"company_id":1,"idempotency_key":"idem-001","total_cents":25000,"qty":2,"remaining_stock":8,"idempotent_replay":false}"#
    );
    let inv_after_s1 = send_http(&addr, "GET", "/inventory?product_id=1", &[], "");
    assert_eq!(
        inv_after_s1.body,
        r#"{"product_id":1,"stock_qty":8,"unit_price_cents":12500,"invoice_count":1,"line_count":1}"#
    );

    // Scenario 2: Repeat request with same idempotency key -> returns existing invoice, still 1 invoice & 8 left
    let s2 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"idem-001"}"#,
    );
    assert_eq!(s2.status, 200, "body: {}", s2.body);
    assert_eq!(
        s2.body,
        r#"{"id":1,"company_id":1,"idempotency_key":"idem-001","total_cents":25000,"qty":2,"remaining_stock":8,"idempotent_replay":true}"#
    );
    let inv_after_s2 = send_http(&addr, "GET", "/inventory?product_id=1", &[], "");
    assert_eq!(
        inv_after_s2.body,
        r#"{"product_id":1,"stock_qty":8,"unit_price_cents":12500,"invoice_count":1,"line_count":1}"#
    );

    // Validation 422
    let bad = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":0,"idempotency_key":""}"#,
    );
    assert_eq!(bad.status, 422);

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn pgsql_commit_drop_reports_uncertain_08006_and_never_retries() {
    // Brief §8 Scenario 5: Simulate a PostgreSQL v3.0 server that accepts Startup + BEGIN,
    // then abruptly drops the TCP connection when it receives COMMIT.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock pg");
    let port = listener.local_addr().unwrap().port();
    let commit_count = Arc::new(AtomicUsize::new(0));
    let commit_count_srv = Arc::clone(&commit_count);

    let srv = thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept pg client");
        // Read StartupMessage: 4-byte length + rest
        let mut len_buf = [0u8; 4];
        s.read_exact(&mut len_buf).unwrap();
        let mut len = i32::from_be_bytes(len_buf) as usize;
        let mut rest = vec![0u8; len - 4];
        s.read_exact(&mut rest).unwrap();
        // If client sent PostgreSQL SSLRequest (code 80877103), reply 'N' and read StartupMessage.
        if len == 8 && rest == 80_877_103i32.to_be_bytes() {
            s.write_all(b"N").unwrap();
            s.flush().unwrap();
            s.read_exact(&mut len_buf).unwrap();
            len = i32::from_be_bytes(len_buf) as usize;
            rest = vec![0u8; len - 4];
            s.read_exact(&mut rest).unwrap();
        }

        // Send AuthenticationOk ('R', len=8, 0) + ReadyForQuery ('Z', len=5, 'I')
        s.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]).unwrap();
        s.write_all(&[b'Z', 0, 0, 0, 5, b'I']).unwrap();
        s.flush().unwrap();

        loop {
            let mut hdr = [0u8; 5];
            if s.read_exact(&mut hdr).is_err() {
                break;
            }
            let tag = hdr[0];
            let mlen = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            let mut payload = vec![0u8; mlen.saturating_sub(4)];
            if !payload.is_empty() && s.read_exact(&mut payload).is_err() {
                break;
            }
            if tag == b'Q' {
                let sql = String::from_utf8_lossy(&payload);
                if sql.starts_with("BEGIN") {
                    // CommandComplete("BEGIN\0") + ReadyForQuery('T')
                    let cc = b"BEGIN\0";
                    let mut resp = vec![b'C'];
                    resp.extend_from_slice(&((cc.len() + 4) as i32).to_be_bytes());
                    resp.extend_from_slice(cc);
                    resp.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'T']);
                    s.write_all(&resp).unwrap();
                    s.flush().unwrap();
                } else if sql.starts_with("COMMIT") {
                    commit_count_srv.fetch_add(1, Ordering::SeqCst);
                    // Drop TCP connection immediately without replying!
                    drop(s);
                    break;
                }
            }
        }
    });

    let code = format!(
        r#"<?php
$pdo = new PDO('pgsql:host=127.0.0.1;port={port};dbname=test', 'tester', '');
$pdo->beginTransaction();
echo $pdo->inTransaction() ? "in_tx\n" : "no_tx\n";
try {{
    $pdo->commit();
    echo "unexpected_ok\n";
}} catch (PDOException $e) {{
    echo $e->getCode(), '|', ($pdo->inTransaction() ? 'still_tx' : 'tx_cleared'), '|', (str_contains($e->getMessage(), 'uncertain') ? 'uncertain' : 'other'), "\n";
}}
"#
    );

    let (rc, out, err) = run_php_script(&code);
    srv.join().expect("mock pg thread");

    assert_eq!(rc, 0, "stderr: {err}");
    assert_eq!(out, "in_tx\n08006|tx_cleared|uncertain\n");
    assert_eq!(
        commit_count.load(Ordering::SeqCst),
        1,
        "runtime must NEVER auto-retry COMMIT!"
    );
}

fn find_postgres_bin_dir() -> Option<PathBuf> {
    let base = Path::new("/usr/lib/postgresql");
    if let Ok(entries) = fs::read_dir(base) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("bin"))
            .filter(|p| p.join("initdb").is_file() && p.join("pg_ctl").is_file())
            .collect();
        versions.sort();
        return versions.pop();
    }
    None
}

#[test]
fn invoice_app_real_postgresql_all_scenarios_including_concurrent_contention() {
    let Some(pg_bin) = find_postgres_bin_dir() else {
        // CI environments without local PostgreSQL server skip only this live-PG test.
        return;
    };

    let tmp = unique_temp_dir("cuaphp_h6_real_pg");
    let pgdata = tmp.join("pgdata");
    let sock_dir = tmp.join("sock");
    fs::create_dir_all(&sock_dir).expect("sock dir");

    let probe_pg = TcpListener::bind("127.0.0.1:0").expect("bind pg probe");
    let pg_port = probe_pg.local_addr().unwrap().port();
    drop(probe_pg);

    let init_status = Command::new(pg_bin.join("initdb"))
        .args([
            "-D",
            &pgdata.to_string_lossy(),
            "-A",
            "trust",
            "-U",
            "cuaphp_test",
            "--encoding=UTF8",
        ])
        .output()
        .expect("run initdb");
    assert!(
        init_status.status.success(),
        "initdb failed: {}",
        String::from_utf8_lossy(&init_status.stderr)
    );

    let pg_log = tmp.join("pg.log");
    let start_out = Command::new(pg_bin.join("pg_ctl"))
        .args([
            "-D",
            &pgdata.to_string_lossy(),
            "-l",
            &pg_log.to_string_lossy(),
            "-o",
            &format!(
                "-h 127.0.0.1 -p {pg_port} -k {}",
                sock_dir.to_string_lossy()
            ),
            "start",
        ])
        .output()
        .expect("start postgres");
    assert!(
        start_out.status.success(),
        "pg_ctl start failed: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );

    // Ensure PostgreSQL is always stopped cleanly even if an assertion fails.
    struct PgGuard {
        pg_ctl: PathBuf,
        pgdata: PathBuf,
        tmp: PathBuf,
    }
    impl Drop for PgGuard {
        fn drop(&mut self) {
            let _ = Command::new(&self.pg_ctl)
                .args([
                    "-D",
                    &self.pgdata.to_string_lossy(),
                    "-m",
                    "immediate",
                    "stop",
                ])
                .output();
            let _ = fs::remove_dir_all(&self.tmp);
        }
    }
    let _guard = PgGuard {
        pg_ctl: pg_bin.join("pg_ctl"),
        pgdata: pgdata.clone(),
        tmp: tmp.clone(),
    };

    let dsn = format!("pgsql:host=127.0.0.1;port={pg_port};dbname=postgres");

    // Seed PostgreSQL schema with product 1 (10 units) and product 2 (1 unit for Scenario 4 contention!)
    let seed_php = format!(
        r#"<?php
$pdo = new PDO('{dsn}', 'cuaphp_test', '');
$pdo->exec('CREATE TABLE products (id INT PRIMARY KEY, company_id INT NOT NULL, sku TEXT NOT NULL, unit_price_cents INT NOT NULL, stock_qty INT NOT NULL)');
$pdo->exec('CREATE TABLE invoices (id SERIAL PRIMARY KEY, company_id INT NOT NULL, idempotency_key TEXT NOT NULL, total_cents INT NOT NULL, qty INT NOT NULL, UNIQUE(company_id, idempotency_key))');
$pdo->exec('CREATE TABLE invoice_lines (id SERIAL PRIMARY KEY, invoice_id INT NOT NULL, product_id INT NOT NULL, qty INT NOT NULL, unit_price_cents INT NOT NULL, line_total_cents INT NOT NULL)');
$pdo->exec("INSERT INTO products (id, company_id, sku, unit_price_cents, stock_qty) VALUES (1, 1, 'WIDGET-A', 12500, 10), (2, 1, 'LAST-UNIT', 5000, 1)");
echo "pg_seeded";
"#
    );
    let (rc, out, err) = run_php_script(&seed_php);
    assert_eq!(rc, 0, "seed failed: {err}");
    assert_eq!(out, "pg_seeded");

    // Start cuaPHP HTTP server connected to REAL PostgreSQL 18
    let app_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/invoice-app/public/index.php");
    let probe_http = TcpListener::bind("127.0.0.1:0").expect("bind http probe");
    let http_port = probe_http.local_addr().unwrap().port();
    drop(probe_http);
    let addr = format!("127.0.0.1:{http_port}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-S", &addr, "-t"])
        .arg(app_path.parent().unwrap())
        .arg(&app_path)
        .env("INVOICE_DB_DSN", &dsn)
        .env("INVOICE_DB_USER", "cuaphp_test")
        .env("INVOICE_DB_PASS", "")
        .spawn()
        .expect("spawn cphp -S");

    for _ in 0..50 {
        if TcpStream::connect(&addr).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    // Scenarios 1, 2, 3 on real PostgreSQL
    let s3 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"pg-fail","fail_before_commit":true}"#,
    );
    assert_eq!(s3.status, 500, "body: {}", s3.body);

    let s1 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"pg-001"}"#,
    );
    assert_eq!(s1.status, 201, "body: {}", s1.body);
    assert!(s1.body.contains("\"total_cents\":25000"));
    assert!(s1.body.contains("\"remaining_stock\":8"));

    let s2 = send_http(
        &addr,
        "POST",
        "/invoices",
        &[("Content-Type", "application/json")],
        r#"{"company_id":1,"product_id":1,"qty":2,"idempotency_key":"pg-001"}"#,
    );
    assert_eq!(s2.status, 200, "body: {}", s2.body);
    assert!(s2.body.contains("\"idempotent_replay\":true"));

    // Scenario 4 (REAL PostgreSQL concurrent contention for the LAST 1 unit with distinct keys!):
    // Both threads race with `hold_ms: 150` while holding `SELECT ... FOR UPDATE` row lock.
    let addr_a = addr.clone();
    let addr_b = addr.clone();
    let t1 = thread::spawn(move || {
        send_http(
            &addr_a,
            "POST",
            "/invoices",
            &[("Content-Type", "application/json")],
            r#"{"company_id":1,"product_id":2,"qty":1,"idempotency_key":"race-key-1","hold_ms":150}"#,
        )
    });
    let t2 = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        send_http(
            &addr_b,
            "POST",
            "/invoices",
            &[("Content-Type", "application/json")],
            r#"{"company_id":1,"product_id":2,"qty":1,"idempotency_key":"race-key-2","hold_ms":150}"#,
        )
    });
    let r_a = t1.join().expect("thread 1");
    let r_b = t2.join().expect("thread 2");

    let mut statuses = vec![r_a.status, r_b.status];
    statuses.sort();
    assert_eq!(
        statuses,
        vec![201, 409],
        "expected exactly one 201 Created and one 409 Conflict; got A={} ({}), B={} ({})",
        r_a.status,
        r_a.body,
        r_b.status,
        r_b.body
    );

    // Final PostgreSQL state: product 2 has 0 units left, total 2 invoices across product 1 + 2 (0 oversell!)
    let final_p2 = send_http(&addr, "GET", "/inventory?product_id=2", &[], "");
    assert_eq!(
        final_p2.body,
        r#"{"product_id":2,"stock_qty":0,"unit_price_cents":5000,"invoice_count":2,"line_count":2}"#
    );

    let _ = child.kill();
    let _ = child.wait();
}

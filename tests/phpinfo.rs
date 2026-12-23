//! Integration tests for built-in `phpinfo()` across CLI and HTTP SAPIs.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

use cuaphp::host::BufferHost;
use cuaphp::http::{HttpServerConfig, start_http_server};
use cuaphp::vm::ExecutionBudget;
use cuaphp::{execute_source, source_from_bytes};

#[test]
fn phpinfo_cli_plain_text_and_output_buffering() {
    let code = br#"<?php
ob_start();
$ok = phpinfo(INFO_GENERAL | INFO_MODULES);
$out = ob_get_clean();
echo $ok ? "OK\n" : "FAIL\n";
echo str_contains($out, "PHP Version => 8.5.14") ? "VER\n" : "NOVER\n";
echo str_contains($out, "PDO => enabled") ? "PDO\n" : "NOPDO\n";
echo str_contains($out, "<!DOCTYPE html>") ? "HTML\n" : "TEXT\n";
"#;
    let src = source_from_bytes("phpinfo_cli.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).expect("phpinfo cli run");
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        "OK\nVER\nPDO\nTEXT\n"
    );
}

#[test]
fn phpinfo_http_html_and_xss_escaping() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/phpinfo");
    let cfg = HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: root.clone(),
        router: Some(root.join("index.php")),
        session_dir: std::env::temp_dir().join("cuaphp_test_phpinfo_sess"),
        ..HttpServerConfig::default()
    };
    let server = start_http_server(cfg).expect("spawn server");
    let addr = server.addr.clone();

    let mut stream = TcpStream::connect(&addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let req = format!(
        "GET /?probe=%3Cscript%3Ealert(1)%3C/script%3E HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).expect("write");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read");
    let text = String::from_utf8_lossy(&raw);
    server.stop();

    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "got: {text}");
    assert!(text.contains("Content-Type: text/html; charset=UTF-8"));
    assert!(text.contains("<!DOCTYPE html>"));
    assert!(text.contains("PHP Version 8.5.14"));
    assert!(text.contains("data:image/png;base64,"));
    assert!(text.contains("https://github.com/shamuel22/cuaphp"));
    assert!(!text.contains("Zero Zend"));
    assert!(!text.contains("#![forbid(unsafe_code)]"));
    assert!(text.contains("pdo_pgsql"));
    assert!(text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(
        !text.contains("<script>alert(1)</script>"),
        "unescaped script tag found in phpinfo HTML"
    );
}

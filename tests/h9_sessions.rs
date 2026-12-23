#![forbid(unsafe_code)]
//! Sessions over HTTP, and errors of `goto`.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;

use cuaphp::host::BufferHost;
use cuaphp::http::{HttpServerConfig, RunningHttpServer, start_http_server};
use cuaphp::vm::ExecutionBudget;
use cuaphp::{execute_source, source_from_bytes};

const APP: &str = r#"<?php
class User { public function __construct(public string $name, private DateTime $since) {} function age() { return $this->since->format('Y'); } }
switch ($_GET['do']) {
    case 'login':
        session_start();
        $old = session_id();
        var_dump(session_regenerate_id(true), $old !== session_id());
        $_SESSION['user'] = new User('ana', new DateTime('2020-01-01'));
        break;
    case 'show':
        session_start();
        echo isset($_SESSION['user']) ? $_SESSION['user']->name . $_SESSION['user']->age() : 'nobody';
        break;
    case 'visit': session_start(); echo $_SESSION['n'] = ($_SESSION['n'] ?? 0) + 1; break;
    case 'logout': session_start(); $_SESSION = []; var_dump(session_destroy(), session_status()); break;
    case 'close': session_start(); $_SESSION['n'] = 50; session_write_close(); $_SESSION['n'] = 60; break;
    case 'overwrite': session_start(); $_SESSION = 5; break;
    case 'exit': session_start(); $_SESSION['n'] = 70; exit('bye');
    case 'throw': session_start(); $_SESSION['n'] = 80; throw new Exception('x');
    case 'gc': session_start(['gc_maxlifetime' => 0]); usleep(20000); echo session_gc(); break;
    case 'secure': session_name('app'); session_set_cookie_params(['secure' => true, 'samesite' => 'Lax', 'lifetime' => 60]); session_start(); break;
}
"#;

struct Site {
    dir: PathBuf,
    server: Option<RunningHttpServer>,
}

impl Site {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cuaphp_h9_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("public")).unwrap();
        fs::write(dir.join("public/index.php"), APP).unwrap();
        let server = start_http_server(HttpServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            doc_root: dir.join("public"),
            session_dir: dir.join("sessions"),
            ..HttpServerConfig::default()
        })
        .expect("server starts");
        Self {
            dir,
            server: Some(server),
        }
    }

    /// Head and body.
    fn get(&self, action: &str, id: &str) -> (String, String) {
        let mut stream = TcpStream::connect(&self.server.as_ref().unwrap().addr).unwrap();
        let cookie = if id.is_empty() {
            String::new()
        } else {
            format!("Cookie: CPHPSESSID={id}\r\n")
        };
        write!(
            stream,
            "GET /?do={action} HTTP/1.1\r\nHost: x\r\n{cookie}\r\n"
        )
        .unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.to_string(), body.to_string())
    }

    fn files(&self) -> Vec<String> {
        let entries = fs::read_dir(self.dir.join("sessions")).unwrap();
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.stop();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn cookies(head: &str) -> Vec<&str> {
    let of = |l: &'_ str| l.split_once("CPHPSESSID=").map(|_| ());
    head.lines()
        .filter(|l| l.starts_with("Set-Cookie: ") && of(l).is_some())
        .map(|l| {
            let (_, id) = l.split_once('=').unwrap();
            id.split(';').next().unwrap()
        })
        .collect()
}

#[test]
fn login_changes_the_id_and_keeps_objects() {
    let site = Site::new("login");
    let (head, body) = site.get("visit", "");
    assert_eq!(body, "1");
    assert!(head.contains("HttpOnly"), "{head}");
    assert!(head.contains("Cache-Control: no-store"), "{head}");
    let before = cookies(&head)[0].to_string();

    let (head, body) = site.get("login", &before);
    assert_eq!(body, "bool(true)\nbool(true)\n");
    let ids = cookies(&head);
    assert_eq!(ids.len(), 1, "{head}");
    let after = ids[0].to_string();
    assert_ne!(before, after);
    assert_eq!(site.get("show", &after).1, "ana2020");

    // The ID from before the login is worth nothing, not even as the name of a new session.
    let (head, body) = site.get("show", &before);
    assert_eq!(body, "nobody");
    assert_ne!(cookies(&head), [before.as_str()]);

    assert_eq!(site.get("logout", &after).1, "bool(true)\nint(1)\n");
    assert_eq!(site.get("show", &after).1, "nobody");
}

#[test]
fn ids_chosen_by_clients_are_refused() {
    let site = Site::new("fixation");
    for id in ["chosen", "../../etc/passwd", "%2e%2e%2fx", "a.lock"] {
        let (head, _) = site.get("visit", id);
        let given = cookies(&head);
        assert_eq!(given.len(), 1, "{id}: {head}");
        assert_ne!(given[0], id);
    }
    let plain = |n: &String| n.starts_with("sess_") && !n.contains("..") && !n.contains("chosen");
    assert!(site.files().iter().all(plain), "{:?}", site.files());
}

#[test]
fn data_is_written_however_the_script_ends() {
    let site = Site::new("ends");
    let (head, _) = site.get("visit", "");
    let id = cookies(&head)[0].to_string();
    for (action, next) in [
        ("close", "51"),
        ("exit", "71"),
        ("throw", "81"),
        ("overwrite", "82"),
    ] {
        site.get(action, &id);
        assert_eq!(site.get("visit", &id).1, next, "{action}");
    }
}

#[test]
fn abandoned_sessions_are_deleted() {
    let site = Site::new("gc");
    for _ in 0..3 {
        site.get("visit", "");
    }
    fs::write(site.dir.join("sessions/sess_x.1-1.tmp"), "").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let (head, body) = site.get("gc", "");
    // A random collection at the start may have come first.
    assert!(matches!(body.as_str(), "3" | "0"), "{body}");
    let id = cookies(&head)[0];
    let mut files = site.files();
    files.sort();
    assert_eq!(files, [format!("sess_{id}"), format!("sess_{id}.lock")]);
}

#[test]
fn the_cookie_follows_its_settings() {
    let site = Site::new("cookie");
    let (head, _) = site.get("secure", "");
    let line = head.lines().find(|l| l.starts_with("Set-Cookie: app="));
    let line = line.unwrap_or_else(|| panic!("{head}"));
    assert!(line.contains("; Max-Age=60; path=/; secure; HttpOnly; SameSite=Lax"));
}

#[test]
fn goto_into_what_is_not_running_is_a_compile_error() {
    for (code, message) in [
        (
            "goto x; while (0) { x: echo 1; }",
            "'goto' into loop or switch statement is disallowed",
        ),
        (
            "goto x; switch (1) { case 1: x: echo 1; }",
            "'goto' into loop or switch statement is disallowed",
        ),
        ("goto nope;", "'goto' to undefined label 'nope'"),
        ("a: echo 1; a: echo 2;", "Label 'a' already defined"),
        (
            "goto x; try { } finally { x: echo 1; }",
            "jump into a finally block is disallowed",
        ),
        (
            "x: try { } finally { goto x; }",
            "jump out of a finally block is disallowed",
        ),
        (
            "function f() { goto x; } x: echo 1;",
            "'goto' to undefined label 'x'",
        ),
    ] {
        let src = source_from_bytes("goto.php", format!("<?php {code}").into_bytes());
        let mut host = BufferHost::default();
        let error = execute_source(&src, &mut host, ExecutionBudget::default()).unwrap_err();
        assert_eq!(error.message, message, "{code}");
    }
}

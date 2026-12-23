//! Regression tests for the high-severity findings of the independent security audit.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use phpx::http::{HttpServerConfig, start_http_server};

/// Fresh directory for one test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("phpx_h10_{name}_{}", std::process::id()));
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

/// Standard output of a script that must end normally.
fn run(code: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_phpx"))
        .args(["-r", code])
        .output()
        .expect("run phpx");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}: {stderr}", out.status);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// F-8f7aa80a6a: an offset that is not ASCII is an ordinary invalid zone.
#[test]
fn malformed_zone_offsets_throw_instead_of_ending_the_process() {
    let out = run(r#"
        foreach (["+\xFF", "-\xC3\xA91", "+1\xC3\xA9", "+12\xC3\xA9", "+\xC3\xA9\xC3\xA91\x31", "+1:\xC3\xA9"] as $zone) {
            try { new DateTimeZone($zone); echo 'accepted '; }
            catch (DateInvalidTimeZoneException $e) { echo 'refused '; }
        }
        echo (new DateTimeZone('+0230'))->getName();"#);
    assert_eq!(out, "refused ".repeat(6) + "+02:30");
}

/// The names of the files in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A session directory with a subdirectory that no session ID may reach.
fn session_dir(name: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(name);
    let inner = dir.0.join("sess_inner");
    fs::create_dir(&inner).unwrap();
    fs::write(inner.join("keep"), "kept").unwrap();
    (dir, inner)
}

/// F-bd15222c7f: user code that runs while `$_SESSION` is encoded cannot redirect the write.
#[test]
fn session_writes_stay_with_the_session_that_was_locked() {
    let (dir, inner) = session_dir("write");
    let code = |new_id: &str| {
        format!(
            r#"class Swap {{
                function __serialize(): array {{ session_abort(); session_id('{new_id}'); return ['v' => 1]; }}
            }}
            session_save_path('{}');
            session_id('first');
            session_start();
            $_SESSION['o'] = new Swap;
            session_write_close();
            echo session_status();"#,
            dir.0.display()
        )
    };
    assert_eq!(run(&code("inner/new")), "1");
    assert_eq!(names(&inner), ["keep"]);
    // Nor to another valid session, whose lock is not held.
    assert_eq!(run(&code("second")), "1");
    assert!(!names(&dir.0).contains(&"sess_second".to_string()));
    assert_eq!(fs::read(dir.0.join("sess_first")).unwrap(), b"");
}

/// F-bd15222c7f: the same for user code that runs while the session is decoded.
#[test]
fn session_reads_stay_with_the_session_that_was_locked() {
    let (dir, inner) = session_dir("read");
    // Not an array, so the session is destroyed after it is decoded.
    fs::write(dir.0.join("sess_first"), r#"O:4:"Swap":0:{}"#).unwrap();
    let out = run(&format!(
        r#"class Swap {{
            function __unserialize(array $data): void {{ session_abort(); session_id('inner/keep'); }}
        }}
        session_save_path('{}');
        session_id('first');
        var_dump(session_start());
        echo session_status();"#,
        dir.0.display()
    ));
    assert_eq!(out, "bool(false)\n1");
    assert_eq!(names(&inner), ["keep"]);
}

/// Sessions still work when the callbacks behave.
#[test]
fn session_objects_with_callbacks_are_kept() {
    let dir = TempDir::new("kept");
    let out = run(&format!(
        r#"class Box {{
            public $v = 0;
            function __serialize(): array {{ return ['v' => $this->v]; }}
            function __unserialize(array $data): void {{ $this->v = $data['v'] + 1; }}
        }}
        session_save_path('{}');
        session_id('first');
        session_start();
        $_SESSION['o'] = new Box;
        session_write_close();
        session_start();
        echo $_SESSION['o']->v;
        var_dump(session_regenerate_id(), session_id() !== 'first');
        session_write_close();
        session_start();
        echo $_SESSION['o']->v;"#,
        dir.0.display()
    ));
    assert_eq!(out, "1bool(true)\nbool(true)\n2");
}

/// F-525bde796b: the request line has one reading only, that of the proxy in front.
#[test]
fn ambiguous_request_lines_are_refused() {
    let dir = TempDir::new("line");
    let root = dir.0.join("www");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("index.php"),
        "<?php echo 'index:', $_GET['q'] ?? '';",
    )
    .unwrap();
    fs::write(root.join("page.php"), "<?php echo 'page';").unwrap();
    let server = start_http_server(HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: root,
        session_dir: dir.0.join("sessions"),
        ..HttpServerConfig::default()
    })
    .expect("start server");
    let send = |line: &str| {
        let mut s = TcpStream::connect(&server.addr).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(format!("{line}\r\nHost: x\r\n\r\n").as_bytes())
            .unwrap();
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    };
    for separator in [
        "\u{a0}", "\u{85}", "\u{2003}", "\u{b}", "\u{c}", "\t", "\r", "  ", " x ",
    ] {
        let line = format!("GET /page.php{separator}HTTP/1.1");
        assert!(send(&line).starts_with("HTTP/1.1 400 "), "{line:?}");
        let line = format!("GET /page.php{separator} HTTP/1.1");
        assert!(send(&line).starts_with("HTTP/1.1 400 "), "{line:?}");
    }
    for line in [
        "GET /page.php",
        "GET  /page.php HTTP/1.1",
        " GET /page.php HTTP/1.1",
        "GET /page.php HTTP/1.1 ",
        "GET /page.php\u{e9} HTTP/1.1",
        "GET /page.php\u{7f} HTTP/1.1",
        "G\u{e9}T /page.php HTTP/1.1",
        "GET /page.php FTP/1.1",
    ] {
        assert!(send(line).starts_with("HTTP/1.1 400 "), "{line:?}");
    }
    assert!(send("GET /page.php HTTP/2.0").starts_with("HTTP/1.1 505 "));
    assert!(send("GET /page.php HTTP/1.1").ends_with("page"));
    assert!(send("GET /page.php HTTP/1.0").ends_with("page"));
    assert!(send("GET /?q=%C3%A9%20a HTTP/1.1").ends_with("index:\u{e9} a"));
    server.stop();
}

/// The restricted profile lets scripts use their directory normally and refuses every way out of
/// it, by name, through a link, or with `..`. That a path cannot be exchanged between the check
/// and its use is tested in `src/capability.rs`.
#[test]
fn restricted_file_functions_stay_in_their_directory() {
    let dir = TempDir::new("files");
    let base = fs::canonicalize(&dir.0).unwrap();
    let (rw, out) = (base.join("rw"), base.join("out"));
    fs::create_dir(&rw).unwrap();
    fs::create_dir_all(out.join("empty")).unwrap();
    fs::write(out.join("keep"), "keep").unwrap();
    std::os::unix::fs::symlink(&out, rw.join("out")).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/restricted");
    let run = Command::new(env!("CARGO_BIN_EXE_phpx"))
        .arg("--profile=restricted")
        .arg(format!("--allow-write={}", rw.display()))
        .arg(fixtures.join("files.php"))
        .args([&rw, &out])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout);
    let expected = fs::read_to_string(fixtures.join("files.out")).unwrap();
    for (want, got) in expected.lines().zip(stdout.lines()) {
        assert_eq!(want, got);
    }
    assert_eq!(expected.lines().count(), stdout.lines().count());
    assert_eq!(names(&out), ["empty", "keep"]);
    assert_eq!(fs::read(out.join("keep")).unwrap(), b"keep");
}

/// SQLite databases work in the restricted profile, and a side file that is a link out of the
/// directory is never written through. The file system layer itself is tested in its crate.
#[test]
fn restricted_sqlite_stays_in_its_directory() {
    let dir = TempDir::new("sqlite");
    let base = fs::canonicalize(&dir.0).unwrap();
    let (rw, out) = (base.join("rw"), base.join("out"));
    fs::create_dir(&rw).unwrap();
    fs::create_dir(&out).unwrap();
    fs::write(out.join("keep"), "keep").unwrap();
    for side in ["journal", "wal", "shm"] {
        std::os::unix::fs::symlink(out.join("keep"), rw.join(format!("{side}.db-{side}"))).unwrap();
    }
    let script = base.join("t.php");
    fs::write(
        &script,
        r#"<?php
foreach (['plain', 'journal', 'wal', 'shm'] as $name) {
    try {
        $db = new PDO("sqlite:$argv[1]/$name.db");
        $db->exec('pragma journal_mode = ' . ($name === 'shm' ? 'wal' : 'delete'));
        $db->exec('create table t (a)');
        $db->exec('insert into t values (1)');
        echo $name, ' ', $db->query('select count(*) from t')->fetchColumn(), "\n";
    } catch (PDOException) {
        echo $name, " refused\n";
    }
}
"#,
    )
    .unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_phpx"))
        .arg("--profile=restricted")
        .arg(format!("--allow-write={}", rw.display()))
        .args([&script, &rw])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout);
    // Whether SQLite removes a stale link or refuses the database is up to its version.
    assert!(stdout.starts_with("plain 1\n"), "{stdout}");
    assert_eq!(stdout.lines().count(), 4, "{stdout}");
    assert_eq!(names(&out), ["keep"]);
    assert_eq!(fs::read(out.join("keep")).unwrap(), b"keep");
}

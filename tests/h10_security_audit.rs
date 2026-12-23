//! Regression tests for the findings of the independent security audit.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use cuaphp::http::{HttpServerConfig, start_http_server};

/// Fresh directory for one test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cuaphp_h10_{name}_{}", std::process::id()));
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
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-r", code])
        .output()
        .expect("run cphp");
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
    let run = Command::new(env!("CARGO_BIN_EXE_cphp"))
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
    let run = Command::new(env!("CARGO_BIN_EXE_cphp"))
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

/// Output of `tests/fixtures/security/<name>.php`, which must be that of PHP 8.5.14.
fn check_fixture(name: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/security");
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .arg(dir.join(format!("{name}.php")))
        .output()
        .unwrap();
    let expected = fs::read_to_string(dir.join(format!("{name}.out"))).unwrap();
    let shown = String::from_utf8_lossy(&out.stdout);
    for (want, got) in expected.lines().zip(shown.lines()) {
        assert_eq!(want, got);
    }
    assert_eq!(expected.lines().count(), shown.lines().count(), "{shown}");
}

/// A parameter that named arguments skip has its default value, not null.
#[test]
fn skipped_parameters_of_built_ins_have_their_defaults() {
    check_fixture("named_arguments");
}

/// Names that come from data reach neither the global scope nor, unless they are names of
/// classes, an autoloader.
#[test]
fn names_from_data_stay_names() {
    check_fixture("names");
}

#[test]
fn stack_traces_hide_secrets_given_to_built_ins() {
    check_fixture("sensitive");
}

/// Serialized data sets no state that built-in classes keep for themselves.
#[test]
fn unserialize_accepts_what_php_accepts() {
    check_fixture("unserialize");
}

/// Data whose reading used to take quadratic time.
#[test]
fn unserialize_takes_linear_time() {
    let out = run(r#"$n = 60000;
        $props = $same = '';
        for ($i = 0; $i < $n; $i++) { $props .= "i:$i;i:1;"; $same .= 'i:0;i:1;'; }
        $start = hrtime(true);
        $a = unserialize("O:8:\"stdClass\":$n:{" . $props . '}');
        $b = unserialize("a:$n:{" . $same . '}');
        echo count((array) $a), ' ', count($b), ' ', hrtime(true) - $start < 5e9 ? 'fast' : 'slow';"#);
    assert_eq!(out, "60000 1 fast");
}

/// `X_Real_IP` and `X-Real-IP` have the same key in `$_SERVER`, and only the second is what a
/// reverse proxy sets.
#[test]
fn header_names_cannot_pass_for_others() {
    let dir = TempDir::new("headers");
    let root = dir.0.join("public");
    fs::create_dir_all(&root).unwrap();
    let script = "<?php echo json_encode(array_filter($_SERVER, fn ($k) => str_starts_with($k, 'HTTP_X'), 2));";
    fs::write(root.join("index.php"), script).unwrap();
    let server = start_http_server(HttpServerConfig {
        port: 0,
        doc_root: root,
        session_dir: dir.0.join("sessions"),
        ..HttpServerConfig::default()
    })
    .unwrap();
    let send = |headers: &str| {
        let mut stream = TcpStream::connect(&server.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let request = format!("GET /index.php HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    };
    for headers in [
        "X-Real-IP: proxy\r\nX_Real_IP: client\r\n",
        "X_Real_IP: client\r\nX-Real-IP: proxy\r\nX_Real-IP: client\r\n",
    ] {
        let answer = send(headers);
        assert!(
            answer.ends_with(r#"{"HTTP_X_REAL_IP":"proxy"}"#),
            "{answer}"
        );
    }
    assert!(send("X_Other: a\r\n").ends_with("[]"));
    for headers in [
        "X-Real-IP : a\r\n",
        " X-Real-IP: a\r\n",
        "X-Real-IP: a\r\n b: c\r\n",
        "X(Real): a\r\n",
        "no colon\r\n",
        ": a\r\n",
    ] {
        assert!(send(headers).starts_with("HTTP/1.1 400"), "{headers:?}");
    }
    server.stop();
}

/// Run `code` against a server that sends `messages` to whoever connects, one per message it
/// receives. Returns the output and whether the client sent the password in any form.
fn with_fake_postgres(options: &str, messages: &[Vec<u8>], code: &str) -> (String, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let messages = messages.to_vec();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let timeout = Some(Duration::from_secs(10));
        stream.set_read_timeout(timeout).unwrap();
        let mut answers = 0;
        for (i, message) in messages.iter().enumerate() {
            // The first message of a client has no type.
            let mut head = vec![0; if i == 0 { 4 } else { 5 }];
            if stream.read_exact(&mut head).is_err() {
                break;
            }
            let size = u32::from_be_bytes(head[head.len() - 4..].try_into().unwrap());
            let mut body = vec![0; size as usize - 4];
            stream.read_exact(&mut body).unwrap();
            answers += i;
            stream.write_all(message).unwrap();
        }
        answers
    });
    let code = format!(
        r#"try {{ $db = new PDO('pgsql:host=127.0.0.1;port={port};sslmode=disable;{options}', 'u', 's3cret'); {code} }}
        catch (PDOException $e) {{ echo $e->getMessage(); }}"#
    );
    (run(&code), server.join().unwrap())
}

/// A message of a PostgreSQL server.
fn pg(kind: u8, body: &[u8]) -> Vec<u8> {
    let size = (body.len() as u32 + 4).to_be_bytes();
    [&[kind][..], &size, body].concat()
}

fn pg_auth(code: u32, rest: &[u8]) -> Vec<u8> {
    pg(b'R', &[&code.to_be_bytes()[..], rest].concat())
}

#[test]
fn postgres_servers_cannot_choose_a_weaker_authentication() {
    let ready = [pg_auth(0, b""), pg(b'Z', b"I")].concat();
    let scram = pg_auth(10, b"SCRAM-SHA-256\0\0");
    let clear = pg_auth(3, b"");
    let md5 = pg_auth(5, b"salt");
    let connected = "echo 'connected';";
    let (out, _) = with_fake_postgres("", &[clear.clone(), ready.clone()], connected);
    assert_eq!(out, "connected");
    // After SCRAM has started, neither another method nor success without proof.
    for next in [&clear, &md5, &ready] {
        let (out, _) = with_fake_postgres("", &[scram.clone(), next.clone()], connected);
        assert!(out.contains("half-way") || out.contains("proving"), "{out}");
    }
    let forged = [pg_auth(12, b"v="), ready.clone()].concat();
    let (out, _) = with_fake_postgres("", &[scram.clone(), forged], connected);
    assert!(out.contains("Unexpected AuthenticationSASLFinal"), "{out}");
    // `require_auth` refuses before anything is sent.
    for first in [&clear, &md5, &ready] {
        let options = "require_auth=scram-sha-256";
        let (out, sent) = with_fake_postgres(options, std::slice::from_ref(first), connected);
        assert!(out.contains("require_auth does not allow"), "{out}");
        assert_eq!(sent, 0);
    }
}

/// Options that would be ignored are refused, and nobody is contacted.
#[test]
fn postgres_options_are_not_ignored() {
    let out = run(
        r#"foreach (['sslmode', 'sslmode = bogus', 'ssl_mode=require', 'channel_binding=require', 'sslcert=x', "sslmode='require"] as $o) {
            try { new PDO("pgsql:host=127.0.0.1 port=1 $o"); } catch (PDOException $e) { echo $e->getMessage(), "\n"; }
        }"#,
    );
    assert_eq!(out.lines().count(), 6, "{out}");
    assert!(!out.contains("connect failed"), "{out}");
}

/// Quoted text ends where the server thinks it does.
#[test]
fn postgres_literals_follow_the_settings_of_the_server() {
    let quote = r#"echo $db->quote("a\\' b");"#;
    for (setting, expected) in [("on", r"'a\'' b'"), ("off", r"'a\\'' b'")] {
        let status = format!("standard_conforming_strings\0{setting}\0");
        let ready = [pg_auth(0, b""), pg(b'S', status.as_bytes()), pg(b'Z', b"I")];
        let (out, _) = with_fake_postgres("", &[ready.concat()], quote);
        assert_eq!(out, expected);
    }
}

/// Standard output and error of a script, and how long it took. It may end with a fatal error,
/// but not with a signal.
fn attempt(options: &[&str], code: &str) -> (String, Duration) {
    let started = std::time::Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(options)
        .args(["-r", code])
        .output()
        .expect("run cphp");
    assert!(out.status.code().is_some(), "{:?}: {code}", out.status);
    let text = [out.stdout, out.stderr].concat();
    (
        String::from_utf8_lossy(&text).into_owned(),
        started.elapsed(),
    )
}

/// Each of these runs for minutes or longer without a limit.
#[test]
fn time_limits_apply_within_built_in_functions() {
    let shared = "$f = function () { $a = [1]; for ($i = 0; $i < 60; $i++) $a = [$a, $a]; return $a; }; $x = $f(); $y = $f();";
    let scripts = [
        "$a = range(1, 60000); array_udiff($a, range(60001, 120000), 'strcmp');".to_string(),
        "$a = range(1, 60000); array_diff_ukey($a, array_fill(70000, 60000, 1), 'strcmp');"
            .to_string(),
        "hash_pbkdf2('sha256', 'p', 's', 2000000000);".to_string(),
        "hash_pbkdf2('sha256', 'p', str_repeat('s', 1000000), 1, 50000000);".to_string(),
        "preg_match('/[ab]{1,50000}[bc]/', str_repeat('a', 1000000));".to_string(),
        "preg_split('/(*UTF)(?:x|[ab]{1,50000})[bc]/', str_repeat('a', 1000000));".to_string(),
        "strtr(str_repeat('a', 1000000), ['b' => 1, str_repeat('b', 500000) => 2]);".to_string(),
        "$x = str_repeat('x', 8000000); $a = []; for ($i = 0; $i < 100000; $i++) $a[] = &$x; in_array($x . 'y', $a) || in_array(substr($x, 1) . 'y', $a, true);".to_string(),
        "$x = str_repeat('x', 8000000); $a = []; for ($i = 0; $i < 100000; $i++) $a[] = &$x; sort($a);".to_string(),
        "$x = str_repeat('x', 8000000); $a = []; for ($i = 0; $i < 100000; $i++) $a[] = &$x; array_unique($a);".to_string(),
        "$x = str_repeat('a', 2000000); similar_text($x . 'b', $x . 'c'); similar_text($x, str_repeat('b', 2000000));".to_string(),
        "levenshtein(str_repeat('a', 2000000), str_repeat('b', 2000000));".to_string(),
        format!("{shared} $x == $y;"),
        format!("{shared} $x <=> $y;"),
        format!("{shared} $x === $y;"),
        format!("{shared} in_array($x, [$y]);"),
        format!("{shared} $z = [$x, $y]; sort($z);"),
    ];
    std::thread::scope(|scope| {
        for script in &scripts {
            scope.spawn(move || {
                let options = ["-d", "max_execution_time=1", "-d", "memory_limit=512M"];
                let (text, time) = attempt(&options, script);
                let expected = "Maximum execution time of 1 second exceeded";
                assert!(text.contains(expected), "{script}: {text}");
                assert!(time < Duration::from_secs(30), "{script}: {time:?}");
            });
        }
    });
}

/// These took time in proportion to the product of two lengths.
#[test]
fn searches_and_string_offsets_take_linear_time() {
    let (text, _) = attempt(
        &["-d", "max_execution_time=20"],
        r#"
        $n = 400000;
        $text = str_repeat('a', 2 * $n);
        $needle = str_repeat('a', $n) . 'b';
        $back = 'b' . str_repeat('a', $n);
        var_dump(str_contains($text, $needle), strpos($text, $needle), stripos($text, $needle),
            strrpos($text, $back), strstr($text, $needle), substr_count($text, $needle),
            count(explode($needle, $text)), mb_strpos($text, $needle), mb_strrpos($text, $back),
            mb_stristr($text, $needle), mb_substr_count($text, $needle));
        wordwrap($text, 2 * $n, $needle, true) === $text and print("wrapped\n");
        for ($i = 0; $i < 300000; $i++) $text[$i] = 'c';
        echo substr_count($text, 'c'), "\n";
        date_parse(str_repeat('a-', 200000));
        strlen(hash_pbkdf2('sha256', str_repeat('p', 500000), 's', 1000)) === 64 and print("done\n");"#,
    );
    let expected = "bool(false)\nbool(false)\nbool(false)\nbool(false)\nbool(false)\nint(0)\nint(1)\nbool(false)\nbool(false)\nbool(false)\nint(0)\nwrapped\n300000\ndone\n";
    assert_eq!(text, expected);
}

/// The process must end with the usual error, not because the allocator gave up.
#[test]
fn memory_limits_apply_within_built_in_functions() {
    let dir = TempDir::new("memory");
    let path = dir.0.join("lines");
    fs::write(&path, vec![b'\n'; 8_000_000]).unwrap();
    let path = path.display();
    let scripts = [
        format!("count(file('{path}'));"),
        "str_getcsv(str_repeat(',', 8000000), ',', '\"', '');".to_string(),
        "$f = fopen('php://memory', 'w+'); fwrite($f, str_repeat(',', 8000000)); rewind($f); fgetcsv($f, null, ',', '\"', '');".to_string(),
        "str_word_count(str_repeat('a ', 4000000), 1);".to_string(),
        "preg_split('/(,)/', str_repeat(',', 8000000), -1, PREG_SPLIT_DELIM_CAPTURE);".to_string(),
        "preg_match_all('/,/', str_repeat(',', 8000000), $m);".to_string(),
        "ob_start(); pack('H*', str_repeat('z', 8000000));".to_string(),
    ];
    std::thread::scope(|scope| {
        for script in &scripts {
            scope.spawn(move || {
                let options = ["-d", "memory_limit=32M", "-d", "display_errors=1"];
                let (text, _) = attempt(&options, script);
                assert!(
                    text.contains("Allowed memory size of 33554432 bytes exhausted"),
                    "{script}: {}",
                    text.chars().take(300).collect::<String>()
                );
            });
        }
    });
}

#[test]
fn built_in_functions_follow_php_on_hostile_text() {
    check_fixture("hostile_text");
}

/// The supervisor ends a worker that sends it a response head it cannot accept.
#[test]
fn response_heads_stay_acceptable() {
    let out = run(r#"
        ini_set('display_errors', '1');
        for ($i = 0; $i < 20000; $i++) @header("X-$i: " . str_repeat('v', 100));
        echo count(headers_list()) < 3000 ? 'cut ' : 'all ';
        @header('HTTP/1.1 99 Low'); @header('X: y', true, 7);
        echo json_encode(error_get_last()['message']);"#);
    assert_eq!(out, "cut \"The headers of the response are too large\"");
}

/// A certificate that any public authority signed says nothing about the server if its name is not
/// checked.
#[test]
fn verify_ca_needs_a_root_certificate() {
    let server = [b"S".to_vec()];
    let (out, _) = with_fake_postgres("sslmode=verify-ca", &server, "echo 'connected';");
    assert!(out.contains("verify-ca needs sslrootcert"), "{out}");
}

/// F-62c525fc7b: what the operator sets is the most a restricted script can have.
#[test]
fn restricted_scripts_cannot_lift_their_limits() {
    let dir = TempDir::new("limits");
    let script = dir.0.join("limits.php");
    let run = |profile: &str, code: &str| {
        fs::write(&script, format!("<?php {code}")).unwrap();
        let started = std::time::Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
            .args([
                profile,
                "-d",
                "memory_limit=32M",
                "-d",
                "max_execution_time=2",
            ])
            .args(["-d", "display_errors=1"])
            .arg(&script)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (text, started.elapsed())
    };
    let (restricted, classic) = ("--profile=restricted", "--profile=classic");
    let code = "
        $show = fn () => print(ini_get('memory_limit') . ' ' . ini_get('max_execution_time') . \"\\n\");
        foreach (['64M', '-1', '16M', '32M', '33M'] as $v) echo json_encode(@ini_set('memory_limit', $v)), ' ';
        foreach (['3', '0', '-1', '1', '2'] as $v) echo json_encode(@ini_set('max_execution_time', $v)), ' ';
        echo json_encode([@set_time_limit(0), @set_time_limit(3), set_time_limit(1)]), ' ';
        $show(); ini_restore('memory_limit'); ini_restore('max_execution_time'); $show();";
    assert_eq!(
        run(restricted, code).0,
        "false false \"32M\" \"16M\" false false false false \"2\" \"1\" [false,false,true] 32M 1\n32M 2\n"
    );
    assert_eq!(
        run(classic, code).0,
        "\"32M\" \"64M\" \"-1\" \"16M\" \"32M\" \"2\" \"3\" \"0\" \"-1\" \"1\" [true,true,true] 33M 1\n32M 2\n"
    );
    let warning = "The restricted profile does not allow raising max_execution_time";
    assert!(run(restricted, "set_time_limit(0);").0.contains(warning));
    // Starting the time again does not add to it.
    for restart in [
        "set_time_limit(2)",
        "ini_set('max_execution_time', '2')",
        "ini_restore('max_execution_time')",
    ] {
        let code = format!(
            "register_shutdown_function(function () {{ {restart}; echo 'bye'; }}); while (true) {restart};"
        );
        let (text, time) = run(restricted, &code);
        assert!(
            text.contains("Maximum execution time of 2 seconds"),
            "{text}"
        );
        assert!(text.ends_with("bye"), "{text}");
        assert!(time < Duration::from_secs(15), "{time:?}");
    }
}

/// The interactions between components, which the reviews of single files did not see.
#[test]
fn replacing_text_takes_linear_time() {
    // With a comparison at every place, each of these takes more than ten minutes.
    let out = run(r#"
        ini_set('memory_limit', '1G');
        $n = 4000000; $text = str_repeat('a', 2 * $n);
        foreach (['str_replace', 'str_ireplace'] as $f) {
            echo strlen($f(str_repeat('a', $n - 1) . 'b', 'x', $text)), ' ';
            echo $f(['Ab', 'b'], ['b', '-'], 'AbabABxb', $n1), $n1, ' ';
            echo json_encode($f('aa', 'a', ['k' => 'aaaaa', 'aA'], $n2)), $n2, ' ';
        }"#);
    let same = r#"8000000 -a-ABx-4 {"k":"aaa","0":"aA"}2 "#;
    let folded = r#"8000000 ---x-7 {"k":"aaa","0":"a"}3 "#;
    assert_eq!(out, [same, folded].concat());
}

/// `fprintf()` gave its first argument away without counting it, so that it was freed twice.
#[test]
fn a_wrong_stream_argument_is_not_freed_twice() {
    let out = run(r#"
        foreach (['fprintf', 'vfprintf'] as $f) {
            $stream = [1]; $other = [$stream];
            try { $f($stream, 'x', []); } catch (TypeError) { echo 'error '; }
            $new = [2]; $more = [3];
            echo json_encode([$stream, $other, $new, $more]), ' ';
        }"#);
    assert_eq!(out, "error [[1],[[1]],[2],[3]] ".repeat(2));
}

/// Programs put search terms of their users into patterns. The compiled ones take memory that no
/// limit of a request counts.
#[test]
fn compiled_patterns_kept_for_later_take_little_memory() {
    let (out, _) = attempt(
        &[],
        r#"
        $size = function () {
            preg_match('/VmRSS:\s+(\d+)/', file_get_contents('/proc/self/status'), $m);
            return $m[1] >> 10;
        };
        $before = $size();
        for ($i = 0; $i < 1000; $i++) preg_match('/' . str_repeat('ab', 14000) . $i . '/i', 'text');
        $grown = $size() - $before;
        echo $grown < 50 ? 'bounded' : "$grown MiB";"#,
    );
    assert_eq!(out, "bounded");
}

/// F-1606fca679, and what came of it: with the time over for one part of the engine and not for
/// another, comparisons were cut short and reported as too deep.
#[test]
fn a_snapshot_keeps_the_time_limit_of_its_bootstrap_file() {
    let dir = TempDir::new("snapshot-limit");
    fs::write(
        dir.0.join("boot.php"),
        "<?php set_time_limit(1); $ready = 1;",
    )
    .unwrap();
    let main = "<?php
        echo $ready, ini_get('max_execution_time');
        $a = array_fill(0, 20000, [1, 2]); $b = $a; $b[19999] = [1, 3];
        while (true) if ($a == $b) echo 'wrong';";
    fs::write(dir.0.join("main.php"), main).unwrap();
    for options in [
        &["--bootstrap=boot.php"][..],
        &["--bootstrap=boot.php", "--snapshot"],
    ] {
        let started = std::time::Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
            .current_dir(&dir.0)
            .args(["-d", "display_errors=1", "--max-wall-time=20"])
            .args(options)
            .arg("main.php")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("11"), "{options:?}: {text}");
        let limit = "Maximum execution time of 1 second exceeded";
        assert!(text.contains(limit), "{options:?}: {text}");
        assert!(started.elapsed() < Duration::from_secs(15), "{options:?}");
    }
}

/// A3: formatting a chain of exceptions that share a long message must fail with the normal
/// memory-limit error instead of aborting the worker process.
#[test]
fn exception_chain_to_string_respects_memory_limit() {
    let normal = run(r#"
        $a = new RuntimeException('inner');
        $b = new LogicException('outer', 0, $a);
        $text = (string)$b;
        echo str_contains($text, 'RuntimeException: inner')
            && str_contains($text, "\n\nNext LogicException: outer")
            ? 'ok' : $text;"#);
    assert_eq!(normal, "ok");

    let build_chain = r#"
        $msg = str_repeat('A', 1024 * 1024);
        $pre = ''; $suf = '';
        for ($i = 0; $i < 150; $i++) {
            if ($i === 0) {
                $pre .= 'O:9:"Exception":2:{s:10:"' . "\0*\0message" . '";s:' . strlen($msg) . ':"' . $msg . '";s:19:"' . "\0Exception\0previous" . '";';
            } else {
                $pre .= 'O:9:"Exception":2:{s:10:"' . "\0*\0message" . '";R:2;s:19:"' . "\0Exception\0previous" . '";';
            }
            $suf .= '}';
        }
        $e = unserialize($pre . 'N;' . $suf);
    "#;
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "memory_limit=16M", "-r"])
        .arg(format!("{build_chain} echo strlen((string)$e);"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255), "{:?}", out.status);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Allowed memory size"), "{stderr}");

    let uncaught = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "memory_limit=16M", "-r"])
        .arg(format!("{build_chain} throw $e;"))
        .output()
        .unwrap();
    assert_eq!(uncaught.status.code(), Some(255), "{:?}", uncaught.status);
    let err = String::from_utf8_lossy(&uncaught.stderr);
    assert!(err.contains("Uncaught Exception"), "{err}");
}

/// A4: copying large strings across variables, arrays, calls, properties, CoW separation, or
/// cloning — and trying to lower `memory_limit` below live usage — must not abort the worker.
#[test]
fn large_copies_and_lowering_memory_limit_do_not_abort() {
    let lower = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "memory_limit=128M", "-r"])
        .arg(
            r#"
            $a = str_repeat('x', 90 * 1024 * 1024);
            $r1 = ini_set('memory_limit', '1M');
            echo json_encode([$r1, ini_get('memory_limit')]), ' ';
            $b = str_repeat('y', 1024);
            echo strlen($b);
        "#,
        )
        .output()
        .unwrap();
    assert!(
        lower.status.success(),
        "{:?} {}",
        lower.status,
        String::from_utf8_lossy(&lower.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&lower.stdout),
        r#"[false,"128M"] 1024"#
    );
    let warn = String::from_utf8_lossy(&lower.stderr);
    assert!(
        warn.contains("Failed to set memory limit to 1048576 bytes"),
        "{warn}"
    );

    let restore = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "memory_limit=16M", "-r"])
        .arg(
            r#"
            ini_set('memory_limit', '128M');
            $a = str_repeat('x', 40 * 1024 * 1024);
            ini_restore('memory_limit');
            echo ini_get('memory_limit');
        "#,
        )
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "{:?} {}",
        restore.status,
        String::from_utf8_lossy(&restore.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&restore.stdout), "128M");
    let rwarn = String::from_utf8_lossy(&restore.stderr);
    assert!(
        rwarn.contains("Failed to set memory limit to 16777216 bytes"),
        "{rwarn}"
    );

    // Shared CoW strings do not duplicate bytes on read/copy, matching PHP 8.5.
    for (label, limit, code) in [
        (
            "var copies share CoW buffer",
            "16M",
            "$s = str_repeat('x', 12*1024*1024); $a=$s; $b=$s; $c=$s; $d=$s; $e=$s; $f=$s; $g=$s; $h=$s; echo strlen($h);",
        ),
        (
            "array literal copies share CoW buffer",
            "32M",
            "$s = str_repeat('x', 24*1024*1024); $a = [$s,$s,$s,$s,$s,$s,$s,$s]; echo strlen($a[7]);",
        ),
        (
            "call arg copies share CoW buffer",
            "32M",
            "function f($a,$b,$c,$d,$e,$f,$g,$h) { return strlen($a); } $s = str_repeat('x', 24*1024*1024); echo f($s,$s,$s,$s,$s,$s,$s,$s);",
        ),
        (
            "property copies share CoW buffer",
            "32M",
            "$s = str_repeat('x', 24*1024*1024); $o = new stdClass(); $o->a=$s; $o->b=$s; $o->c=$s; $o->d=$s; $o->e=$s; $o->f=$s; echo strlen($o->f);",
        ),
        (
            "cow array separation shares CoW string",
            "32M",
            "$s = str_repeat('x', 24*1024*1024); $a = [$s]; $b=$a; $b[]=1; $c=$a; $c[]=2; $d=$a; $d[]=3; $e=$a; $e[]=4; echo strlen($e[0]);",
        ),
        (
            "clone object shares CoW string",
            "32M",
            "$o = new stdClass(); $o->s = str_repeat('x', 24*1024*1024); $a = [clone $o, clone $o, clone $o, clone $o, clone $o, clone $o]; echo strlen($a[5]->s);",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
            .args(["-d", &format!("memory_limit={limit}"), "-r", code])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{label}: {:?} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Mutating a shared large string (CoW copy) or concatenating beyond memory_limit must raise
    // PHP's fatal memory error cleanly rather than aborting at the hard allocator ceiling.
    for (label, limit, code) in [
        (
            "cow offset write on shared string",
            "32M",
            "$s = str_repeat('x', 20*1024*1024); $a = $s; $a[0] = 'y';",
        ),
        (
            "cow append on shared string",
            "32M",
            "$s = str_repeat('x', 20*1024*1024); $a = $s; $a .= 'y';",
        ),
        (
            "large concat exceeds memory limit",
            "32M",
            "$s = str_repeat('x', 20*1024*1024); $a = $s . $s;",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
            .args(["-d", &format!("memory_limit={limit}"), "-r", code])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(255), "{label}: {:?}", out.status);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Allowed memory size"), "{label}: {stderr}");
    }
}

/// A6: unknown PDO driver errors must not echo the DSN (which may carry a password).
#[test]
fn unknown_pdo_driver_error_does_not_leak_dsn() {
    let out = run(r#"
        try {
            new PDO('nosuchdriver:host=127.0.0.1;password=SUPERSECRET_TOKEN');
        } catch (PDOException $e) {
            echo $e->getMessage();
        }"#);
    assert_eq!(out, "could not find driver");
    assert!(!out.contains("SUPERSECRET_TOKEN"));
}

/// A7: `isset()` and `unset()` with NUL-prefixed property names must never touch mangled private
/// or readonly properties of a parent class.
#[test]
fn nul_prefixed_property_names_cannot_reach_parent_privates() {
    let out = run(r#"
        class Base {
            private string $sec = 'top';
            private readonly string $ro;
            public function __construct() { $this->ro = 'fixed'; }
            public function values(): array { return [$this->sec, $this->ro]; }
        }
        class Sub extends Base {}
        $s = new Sub();
        $k1 = "\0Base\0sec";
        $k2 = "\0Base\0ro";
        $res = [isset($s->$k1), empty($s->$k1), isset($s->$k2), empty($s->$k2)];
        foreach ([$k1, $k2] as $k) {
            try {
                unset($s->$k);
                $res[] = 'unset-allowed';
            } catch (Error $e) {
                $res[] = $e->getMessage();
            }
        }
        $res[] = $s->values();

        class BaseMagic {
            private string $sec = 'kept';
            public array $calls = [];
            public function __isset(string $n): bool { $this->calls[] = ['isset', bin2hex($n)]; return false; }
            public function __unset(string $n): void { $this->calls[] = ['unset', bin2hex($n)]; }
            public function secret(): string { return $this->sec; }
        }
        class SubMagic extends BaseMagic {}
        $m = new SubMagic();
        $km = "\0BaseMagic\0sec";
        $res[] = isset($m->$km);
        unset($m->$km);
        $res[] = $m->calls;
        $res[] = $m->secret();
        echo json_encode($res);
    "#);
    let expected = r#"[false,true,false,true,"Cannot access property starting with \"\\0\"","Cannot access property starting with \"\\0\"",["top","fixed"],false,[["isset","00426173654d6167696300736563"],["unset","00426173654d6167696300736563"]],"kept"]"#;
    assert_eq!(out, expected);
}

/// Strict CRLF framing and keep-alive safety: reject bare LF, refuse `Transfer-Encoding` alongside
/// `Content-Length`, and never execute a script on premature EOF before `\r\n\r\n`.
#[test]
fn http_strict_crlf_and_premature_eof_prevent_smuggling() {
    let dir = TempDir::new("smuggle");
    let root = dir.0.join("www");
    fs::create_dir(&root).unwrap();
    let marker = dir.0.join("executed");
    fs::write(
        root.join("side.php"),
        format!(
            "<?php file_put_contents({}, 'ran', FILE_APPEND); echo 'ran';",
            serde_like_php_string(&marker)
        ),
    )
    .unwrap();
    let server = start_http_server(HttpServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        doc_root: root,
        session_dir: dir.0.join("sessions"),
        ..HttpServerConfig::default()
    })
    .expect("start server");

    let send_raw = |raw: &[u8]| {
        let mut s = TcpStream::connect(&server.addr).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(raw).unwrap();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    };

    // Bare LF in request line or header line must be rejected with 400 and Connection: close.
    for bad in [
        b"GET /side.php HTTP/1.1\nHost: x\n\n".as_slice(),
        b"GET /side.php HTTP/1.1\r\nHost: x\n\r\n".as_slice(),
        b"GET /side.php HTTP/1.1\r\nHost: x\r\n\n".as_slice(),
    ] {
        let resp = send_raw(bad);
        assert!(resp.starts_with("HTTP/1.1 400 "), "{bad:?} -> {resp:?}");
        assert!(resp.contains("Connection: close\r\n"), "{resp:?}");
    }

    // Transfer-Encoding alongside Content-Length must be rejected with 501 and Connection: close.
    let te_cl = send_raw(
        b"POST /side.php HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    );
    assert!(te_cl.starts_with("HTTP/1.1 501 "), "{te_cl:?}");
    assert!(te_cl.contains("Connection: close\r\n"), "{te_cl:?}");

    // Premature EOF before the blank CRLF terminator must NOT execute the script.
    let truncated = send_raw(b"GET /side.php HTTP/1.1\r\nHost: x\r\n");
    assert!(
        truncated.is_empty(),
        "expected closed without response: {truncated:?}"
    );
    assert!(
        !marker.exists(),
        "script executed on premature EOF or invalid request!"
    );

    // Valid CRLF request executes normally.
    let ok = send_raw(b"GET /side.php HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(
        ok.starts_with("HTTP/1.1 200 ") && ok.ends_with("ran"),
        "{ok:?}"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "ran");

    server.stop();
}

fn serde_like_php_string(path: &Path) -> String {
    let s = path.display().to_string();
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

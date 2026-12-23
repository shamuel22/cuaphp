#![forbid(unsafe_code)]
//! H8: code cache, preload, and startup snapshots. Isolation between requests with them is
//! tested in `h7_service.rs`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cuaphp_h8_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
}

/// Exit code, standard output, and standard error.
fn run(dir: &Path, options: &[&str], script: &str) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(options)
        .arg(script)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn stdout(dir: &Path, options: &[&str], script: &str) -> String {
    let (code, out, err) = run(dir, options, script);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    out
}

fn entries(cache: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(cache)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    found.sort();
    found
}

#[test]
fn cache_entries_are_private_reused_and_never_trusted() {
    let dir = temp_dir("cache");
    fs::write(
        dir.join("a.php"),
        "<?php include 'b.php'; echo f(2), __FILE__;",
    )
    .unwrap();
    fs::write(
        dir.join("b.php"),
        "<?php function f($x) { return $x * 21; }",
    )
    .unwrap();
    let cache = dir.join("cache");
    let on = ["--code-cache=cache"];
    let want = format!("42{}", dir.join("a.php").display());
    assert_eq!(stdout(&dir, &on, "a.php"), want);
    let files = entries(&cache);
    assert_eq!(files.len(), 2);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&cache), 0o700);
    assert!(files.iter().all(|f| mode(f) == 0o600));

    // A second run changes nothing.
    let inode = |p: &Path| std::os::unix::fs::MetadataExt::ino(&fs::metadata(p).unwrap());
    let before: Vec<u64> = files.iter().map(|f| inode(f)).collect();
    assert_eq!(stdout(&dir, &on, "a.php"), want);
    let after: Vec<u64> = files.iter().map(|f| inode(f)).collect();
    assert_eq!(before, after);

    // Damage of any kind costs a compilation, nothing else.
    let good: Vec<Vec<u8>> = files.iter().map(|f| fs::read(f).unwrap()).collect();
    type Damage = fn(&mut Vec<u8>);
    let damages: [Damage; 6] = [
        |d| d.clear(),
        |d| d.truncate(50),
        |d| d.truncate(d.len() - 1),
        |d| d.push(0),
        |d| *d.last_mut().unwrap() ^= 1,
        |d| d[10] ^= 1,
    ];
    for damage in damages {
        for (file, data) in files.iter().zip(&good) {
            let mut data = data.clone();
            damage(&mut data);
            fs::write(file, data).unwrap();
        }
        assert_eq!(stdout(&dir, &on, "a.php"), want);
        for (file, data) in files.iter().zip(&good) {
            assert_eq!(&fs::read(file).unwrap(), data, "rewritten, byte for byte");
        }
    }

    // The entry of one file under the name of the other, and an entry others could have written.
    fs::copy(&files[0], &files[1]).unwrap();
    assert_eq!(stdout(&dir, &on, "a.php"), want);
    fs::set_permissions(&files[0], fs::Permissions::from_mode(0o622)).unwrap();
    assert_eq!(stdout(&dir, &on, "a.php"), want);
    assert_eq!(mode(&files[0]), 0o600);
    assert_eq!(entries(&cache), files);
}

#[test]
fn cache_follows_source_path_and_configuration() {
    let dir = temp_dir("key");
    let cache = dir.join("cache");
    let on = ["--code-cache=cache"];
    fs::write(dir.join("a.php"), "<?php echo 'one', basename(__FILE__);").unwrap();
    assert_eq!(stdout(&dir, &on, "a.php"), "onea.php");
    // Same size, and the same modification time.
    let modified = fs::metadata(dir.join("a.php")).unwrap().modified().unwrap();
    fs::write(dir.join("a.php"), "<?php echo 'two', basename(__FILE__);").unwrap();
    let file = fs::File::options().write(true).open(dir.join("a.php"));
    file.unwrap().set_modified(modified).unwrap();
    assert_eq!(stdout(&dir, &on, "a.php"), "twoa.php");
    // Same content elsewhere.
    fs::copy(dir.join("a.php"), dir.join("b.php")).unwrap();
    assert_eq!(stdout(&dir, &on, "b.php"), "twob.php");
    assert_eq!(entries(&cache).len(), 3);
    // Profiles do not share entries.
    let restricted = ["--profile=restricted", "--code-cache=cache"];
    assert_eq!(stdout(&dir, &restricted, "a.php"), "twoa.php");
    assert_eq!(entries(&cache).len(), 4);
    // Errors are reported every time and not kept.
    fs::write(dir.join("bad.php"), "<?php echo 1 +;").unwrap();
    for _ in 0..2 {
        assert_eq!(run(&dir, &on, "bad.php").0, 255);
    }
    assert_eq!(entries(&cache).len(), 4);
}

#[test]
fn unsafe_cache_directories_are_refused() {
    let dir = temp_dir("refuse");
    fs::write(dir.join("a.php"), "<?php echo 'ran';").unwrap();
    fs::create_dir(dir.join("open")).unwrap();
    fs::set_permissions(dir.join("open"), fs::Permissions::from_mode(0o755)).unwrap();
    let (code, out, err) = run(&dir, &["--code-cache=open"], "a.php");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("mode 0700"), "{err}");
    let (code, _, err) = run(&dir, &["--code-cache=a.php"], "a.php");
    assert_eq!(code, 1);
    assert!(err.contains("not a directory"), "{err}");
    // A script that may write there could supply its own bytecode.
    let options = [
        "--profile=restricted",
        "--allow-write=.",
        "--code-cache=cache",
    ];
    let (code, _, err) = run(&dir, &options, "a.php");
    assert_eq!(code, 1);
    assert!(err.contains("scripts may write to it"), "{err}");
}

#[test]
fn preload_keeps_declarations_only() {
    let dir = temp_dir("preload");
    fs::write(
        dir.join("lib.php"),
        "<?php
        namespace Lib;
        interface Named { const PREFIX = 'n' . \\MODE; }
        abstract class Base implements Named {
            public static $made = [];
            public function __construct(public string $name) { static::$made[] = $name; }
        }
        function make($n) { static $calls = 0; $calls++; return new class($n . $calls) extends Base {}; }",
    )
    .unwrap();
    fs::write(
        dir.join("preload.php"),
        "<?php require_once 'lib.php'; class User extends Lib\\Base {} const MODE = 'preload';
        new User('gone'); Lib\\make('gone'); $global = 1;",
    )
    .unwrap();
    fs::write(
        dir.join("main.php"),
        "<?php
        spl_autoload_register(function ($c) { require_once 'lib.php'; if ($c === 'User') { eval('class User extends Lib\\Base {}'); } });
        define('MODE', 'main');
        $u = new User('u');
        require_once 'lib.php';
        $m = Lib\\make('m');
        var_dump(isset($global), $m->name, Lib\\Base::$made, User::PREFIX, $m instanceof Lib\\Named);
        class Local extends User {} echo (new Local('l'))->name, count(Local::$made), get_class($u);",
    )
    .unwrap();
    let plain = stdout(&dir, &[], "main.php");
    assert!(
        plain.contains("nmain") && plain.ends_with("l3User"),
        "{plain}"
    );
    assert_eq!(stdout(&dir, &["--preload=preload.php"], "main.php"), plain);
    let cached = ["--preload=preload.php", "--code-cache=cache"];
    for _ in 0..2 {
        assert_eq!(stdout(&dir, &cached, "main.php"), plain);
    }
    // Usable without any loading, unlike the variables of the preload file.
    fs::write(
        dir.join("bare.php"),
        "<?php define('MODE', ''); echo (new User('x'))->name;",
    )
    .unwrap();
    assert_eq!(stdout(&dir, &["--preload=preload.php"], "bare.php"), "x");
}

/// Enum cases stay the only object of their kind in every copy of a snapshot.
#[test]
fn snapshots_keep_the_identity_of_enum_cases() {
    let dir = temp_dir("enums");
    fs::write(
        dir.join("boot.php"),
        "<?php enum Mode: string { case On = 'on'; case Off = 'off'; const DEFAULT = self::On; }
        final class Box { public function __construct(public readonly Mode $mode) {} }
        $box = new Box(Mode::from('off')); $map = ['on' => Mode::On, 'box' => $box];",
    )
    .unwrap();
    fs::write(
        dir.join("main.php"),
        "<?php var_dump($box->mode === Mode::Off, $map['on'] === Mode::DEFAULT,
            Mode::tryFrom('on') === $map['on'], $map['box'] === $box,
            match ($box->mode) { Mode::On => 1, Mode::Off => 2 }, count(Mode::cases()));",
    )
    .unwrap();
    let plain = stdout(&dir, &["--bootstrap=boot.php"], "main.php");
    assert_eq!(plain.matches("bool(true)").count(), 4, "{plain}");
    let snapshot = ["--bootstrap=boot.php", "--snapshot", "--code-cache=cache"];
    for _ in 0..2 {
        assert_eq!(stdout(&dir, &snapshot, "main.php"), plain);
    }
}

/// Everything that rules a snapshot out is noticed before it happens, and the script then runs
/// as it does without a snapshot.
#[test]
fn unclean_startup_work_is_not_kept() {
    let dir = temp_dir("unclean");
    fs::write(
        dir.join("main.php"),
        "<?php echo 'main', isset($x) ? 'x' : '';",
    )
    .unwrap();
    let cases = [
        (
            "file_put_contents('effect', 'x', FILE_APPEND);",
            "file_put_contents()",
        ),
        ("$x = new PDO('sqlite:effect');", "pdo object"),
        ("$x = time();", "time()"),
        ("$x = random_int(1, 2);", "random_int()"),
        ("$x = getenv('PATH');", "getenv()"),
        ("$x = $_SERVER['argc'];", "superglobals"),
        ("function f() { return $_GET; } $x = f();", "superglobals"),
        ("$n = 'microtime'; $x = $n(true);", "microtime()"),
        (
            "$x = array_map('uniqid_or_time', [1]); function uniqid_or_time() { return hrtime(true); }",
            "hrtime()",
        ),
        ("$x = new DateTime();", "datetime object"),
        ("$x = fopen('main.php', 'r');", "fopen()"),
        (
            "$x = file_get_contents('php://stdin');",
            "file_get_contents()",
        ),
        ("session_start(); $x = 1;", "session_start()"),
        ("header('X-A: b'); $x = 1;", "header()"),
        ("ob_start(); $x = 1; ob_get_contents();", "output buffer"),
        (
            "function g() { yield 1; yield 2; } $x = g(); foreach ($x as $v) { break; }",
            "generator",
        ),
        ("$x = 1; set_time_limit(5);", "set_time_limit()"),
    ];
    for (code, why) in cases {
        fs::write(dir.join("boot.php"), format!("<?php {code}")).unwrap();
        let effect = dir.join("effect");
        let (code_off, off, err_off) = run(&dir, &["--bootstrap=boot.php"], "main.php");
        let once = fs::read(&effect).ok();
        let _ = fs::remove_file(&effect);
        let on = ["--bootstrap=boot.php", "--snapshot"];
        let (code_on, out, err) = run(&dir, &on, "main.php");
        assert_eq!((code_on, &out), (code_off, &off), "{code}");
        let note = err.lines().next().unwrap_or("");
        assert!(
            note.contains("snapshot disabled") && note.contains(why),
            "{code}: {err}"
        );
        assert_eq!(
            err.lines().count(),
            err_off.lines().count() + 1,
            "{code}: {err}"
        );
        assert!(out.starts_with("main"), "{code}: {out}");
        assert_eq!(
            fs::read(&effect).ok().map(|d| d.len()),
            once.map(|d| d.len()),
            "{code}: effects happen once"
        );
        let _ = fs::remove_file(&effect);
        // Nothing of an unclean preload file is used either.
        let (_, _, err) = run(&dir, &["--preload=boot.php"], "main.php");
        assert!(
            err.contains("preload disabled") || why == "generator",
            "{code}: {err}"
        );
        assert!(!effect.exists(), "{code}: a trial has no effects");
    }
    for (code, why) in [
        ("echo 'hi';", "output"),
        ("echo $undefined;", "output"),
        ("exit;", "exit()"),
        ("throw new Exception('no');", "Uncaught"),
    ] {
        fs::write(dir.join("boot.php"), format!("<?php {code}")).unwrap();
        let off = run(&dir, &["--bootstrap=boot.php"], "main.php");
        let on = run(&dir, &["--bootstrap=boot.php", "--snapshot"], "main.php");
        assert_eq!((on.0, &on.1), (off.0, &off.1), "{code}");
        assert!(on.2.contains(why), "{code}: {}", on.2);
    }
}

#[test]
fn language_fixtures_are_the_same_with_every_optimization() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/language");
    let dir = temp_dir("fixtures");
    let boot = dir.join("boot.php");
    fs::write(
        &boot,
        "<?php class H8Boot { public static $x = [1]; } function h8_boot() { static $n = 0; return ++$n; } h8_boot(); H8Boot::$x[] = h8_boot();",
    )
    .unwrap();
    let bootstrap = format!("--bootstrap={}", boot.display());
    let preload = format!("--preload={}", boot.display());
    let cache = format!("--code-cache={}", dir.join("cache").display());
    let modes: [&[&str]; 6] = [
        &[&cache],
        &[&cache],
        &[&bootstrap],
        &[&bootstrap, "--snapshot"],
        &[&preload],
        &[&bootstrap, "--snapshot", &preload, &cache],
    ];
    for name in ["syntax", "values", "magic", "offsets", "throwables"] {
        let script = format!("{name}.php");
        let plain = run(&fixtures, &["-d", "display_errors=1"], &script);
        for mode in modes {
            let options = [&["-d", "display_errors=1"][..], mode].concat();
            let (code, out, err) = run(&fixtures, &options, &script);
            for (n, (want, got)) in plain.1.lines().zip(out.lines()).enumerate() {
                assert_eq!(want, got, "{name} {mode:?} line {}", n + 1);
            }
            assert_eq!(
                (code, out.len(), &err),
                (plain.0, plain.1.len(), &plain.2),
                "{name} {mode:?}"
            );
        }
    }
}

/// Naming a startup file allows that file, not what is next to it.
#[test]
fn startup_files_do_not_open_their_directory_to_restricted_scripts() {
    let dir = temp_dir("startup_access");
    fs::create_dir(dir.join("app")).unwrap();
    fs::create_dir(dir.join("boot")).unwrap();
    fs::write(dir.join("boot/config.txt"), "private").unwrap();
    fs::write(dir.join("boot/part.php"), "<?php function part() {}").unwrap();
    fs::write(dir.join("boot/one.php"), "<?php function one() {}").unwrap();
    fs::write(
        dir.join("boot/two.php"),
        "<?php require __DIR__ . '/part.php';",
    )
    .unwrap();
    let check = "<?php echo json_encode([function_exists('one'), function_exists('part'),
        @file_get_contents(dirname(__DIR__) . '/boot/config.txt')]);";
    fs::write(dir.join("app/index.php"), check).unwrap();
    let with = |options: &[&str]| {
        let options = [&["--profile=restricted"], options].concat();
        run(&dir, &options, "app/index.php")
    };
    for option in ["--bootstrap=boot/one.php", "--preload=boot/one.php"] {
        let (code, out, err) = with(&[option]);
        assert_eq!((code, out.as_str()), (0, "[true,false,false]"), "{err}");
    }
    // What a startup file includes needs its own permission, and the refusal is reported.
    let (_, out, err) = with(&["--bootstrap=boot/two.php"]);
    assert!(
        (out + &err).contains("restricted profile denies reading"),
        "{err}"
    );
    let (code, out, err) = with(&["--bootstrap=boot/two.php", "--allow-read=boot/part.php"]);
    assert_eq!((code, out.as_str()), (0, "[false,true,false]"), "{err}");
}

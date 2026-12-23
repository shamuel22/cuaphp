//! Scripts whose expected output was recorded with PHP 8.5.14
//! (`php -n -d display_errors=1 -d error_reporting=-1 name.php > name.out`),
//! with the directory replaced by `%DIR%`.

use std::path::Path;
use std::process::Command;

/// Drop what depends on the engine's allocation order (`#12 (` -> `#N (`) or on where the
/// repository is (`string(52) "%DIR%...` -> `string "%DIR%...`).
fn normalized(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(")#") {
        out.push_str(&rest[..at + 2]);
        rest = rest[at + 2..].trim_start_matches(|c: char| c.is_ascii_digit());
        out.push('N');
    }
    out += rest;
    let line = |l: &str| match l.split_once("string(") {
        Some((before, after)) if after.contains(") \"%DIR%") => {
            let digits = after.find(')').unwrap_or(0);
            format!("{before}string{}", &after[digits + 1..])
        }
        _ => l.to_string(),
    };
    out.lines().map(line).collect::<Vec<_>>().join("\n")
}

fn check(name: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/language");
    let run = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "display_errors=1", "-d", "error_reporting=-1"])
        .arg(format!("{name}.php"))
        .current_dir(&dir)
        .output()
        .unwrap();
    let expected =
        String::from_utf8_lossy(&std::fs::read(dir.join(format!("{name}.out"))).unwrap())
            .into_owned();
    let actual = String::from_utf8_lossy(&run.stdout).replace(dir.to_str().unwrap(), "%DIR%");
    let (expected, actual) = (normalized(&expected), normalized(&actual));
    for (n, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "{name}.php, output line {}", n + 1);
    }
    assert_eq!(expected.len(), actual.len(), "{name}.php: output length");
}

#[test]
fn syntax() {
    check("syntax");
}

#[test]
fn values() {
    check("values");
}

#[test]
fn magic() {
    check("magic");
}

#[test]
fn offsets() {
    check("offsets");
}

#[test]
fn throwables() {
    check("throwables");
}

#[test]
fn round_urls_sorting() {
    check("round_urls_sorting");
}

#[test]
fn globals_array() {
    check("globals_array");
}

#[test]
fn string_functions() {
    check("string_functions");
}

#[test]
fn str_replace() {
    check("str_replace");
}

#[test]
fn files_and_streams() {
    check("files_and_streams");
}

#[test]
fn packing_and_passwords() {
    check("packing_and_passwords");
}

#[test]
fn output_buffers() {
    check("output_buffers");
}

#[test]
fn regex() {
    check("regex");
}

#[test]
fn spl_containers() {
    check("spl_containers");
}

#[test]
fn spl_iterators() {
    check("spl_iterators");
}

#[test]
fn spl_files() {
    check("spl_files");
}

#[test]
fn json() {
    check("json");
}

#[test]
fn filter_hash_zlib() {
    check("filter_hash_zlib");
}

#[test]
fn mbstring() {
    check("mbstring");
}

#[test]
fn date() {
    check("date");
}

#[test]
fn syntax_and_streams() {
    check("syntax_and_streams");
}

#[test]
fn strict_callbacks() {
    check("strict_callbacks");
}

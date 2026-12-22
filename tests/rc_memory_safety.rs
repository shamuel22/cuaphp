//! Scripts from the official corpus that once hung or consumed gigabytes.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn run(code: &str, limit: &str) -> Output {
    let start = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_phpx"))
        .args(["-d", &format!("memory_limit={limit}"), "-r", code])
        .output()
        .expect("run phpx");
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "too slow: {code}"
    );
    out
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Output plus diagnostics, which the CLI prints to stderr by default.
fn everything(out: &Output) -> String {
    stdout(out) + &String::from_utf8_lossy(&out.stderr)
}

#[test]
fn dumping_a_self_referencing_object_terminates() {
    let out = run(
        "$a = new stdClass; $a->a = $a; $a->b = $a; var_dump($a); print_r($a); var_export($a);",
        "32M",
    );
    let text = everything(&out);
    assert!(text.contains(
        "object(stdClass)#1 (2) {\n  [\"a\"]=>\n  *RECURSION*\n  [\"b\"]=>\n  *RECURSION*\n}\n"
    ));
    assert!(text.contains("    [a] => stdClass Object\n *RECURSION*\n"));
    assert!(text.contains("var_export does not handle circular references"));
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn dumping_exponential_output_stops_at_the_memory_limit() {
    let out = run(
        "$a = ['0123456789']; for ($i = 0; $i < 40; $i++) { $a = [$a, $a]; } print_r($a);",
        "32M",
    );
    assert_eq!(out.status.code(), Some(255));
    assert!(everything(&out).contains("Allowed memory size of 33554432 bytes exhausted"));
}

#[test]
fn cyclic_interface_declaration_terminates() {
    let out = run("interface I extends I {} echo 'done';", "32M");
    assert!(out.status.code().is_some());
}

#[test]
fn comparing_cyclic_objects_is_a_fatal_error() {
    let out = run(
        "$a = new stdClass; $a->x = $a; $b = new stdClass; $b->x = $b; var_dump($a == $b);",
        "64M",
    );
    assert_eq!(out.status.code(), Some(255));
    assert!(everything(&out).contains("Nesting level too deep - recursive dependency?"));
}

#[test]
fn object_handles_are_shared_by_every_object_kind() {
    let out = run(
        "$a = new stdClass; $b = function () {}; $c = new Exception('x'); $d = new stdClass; \
         echo spl_object_id($a), spl_object_id($b), spl_object_id($c), spl_object_id($d); \
         unset($b); $e = new stdClass; echo spl_object_id($e);",
        "32M",
    );
    assert_eq!(stdout(&out), "12342");
}

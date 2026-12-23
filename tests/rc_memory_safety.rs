//! Scripts from the official corpus that once hung or consumed gigabytes.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn run(code: &str, limit: &str) -> Output {
    let start = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", &format!("memory_limit={limit}"), "-r", code])
        .output()
        .expect("run cphp");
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
fn comparing_cyclic_objects_throws_an_error() {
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

// --- Adversarial inputs in 512 MiB of address space ---

/// Run `code` with a 512 MiB address space, 256 MiB of which is the PHP stack, and require that
/// cuaPHP itself ends the script: a native stack overflow, a runaway allocation, and a hang all
/// end the process by a signal instead.
fn capped(code: &str) -> String {
    let out = Command::new("sh")
        .args(["-c", "ulimit -v 524288; ulimit -t 60; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_cphp"))
        .args(["-d", "memory_limit=48M", "-r", code])
        .output()
        .expect("run cphp");
    let text = everything(&out);
    assert!(
        matches!(out.status.code(), Some(0 | 255)),
        "{:?} for {code}\n{}",
        out.status,
        text.chars().take(2_000).collect::<String>()
    );
    text
}

const MEMORY: &str = "Allowed memory size of 50331648 bytes exhausted";

/// Every script must end with (or print) the given text.
fn check(cases: &[(&str, &str)]) {
    for (code, expected) in cases {
        let text = capped(code);
        assert!(
            text.contains(expected),
            "expected {expected:?} from {code}\n{}",
            text.chars().take(2_000).collect::<String>()
        );
    }
}

#[test]
fn compressed_bombs_stop_at_the_memory_limit() {
    let zeros = "$one = str_repeat(\"\\0\", 8 << 20);";
    for (pack, unpack) in [
        ("gzencode", "gzdecode"),
        ("gzcompress", "gzuncompress"),
        ("gzdeflate", "gzinflate"),
    ] {
        let code = format!(
            "{zeros} $z = {pack}($one, 9); $all = {unpack}($z) . 'x'; unset($one, $all);
             ini_set('memory_limit', '6M'); {unpack}($z); echo 'not reached';"
        );
        let text = capped(&code);
        assert!(
            text.contains("Allowed memory size of 6291456 bytes"),
            "{text}"
        );
        assert!(!text.contains("not reached"), "{text}");
        let code = format!(
            "{zeros} $z = {pack}($one, 9); unset($one);
             var_dump(@{unpack}($z, 1000)); echo memory_get_peak_usage() < 40 << 20 ? 'small' : 'big';"
        );
        assert!(capped(&code).contains("bool(false)\nsmall"));
    }
}

#[test]
fn json_survives_cycles_sharing_and_depth() {
    check(&[
        (
            "$a = []; $a['a'] = &$a; var_dump(json_encode($a)); echo json_last_error_msg();",
            "bool(false)\nRecursion detected",
        ),
        (
            "$o = new stdClass; $o->o = $o; var_dump(json_encode([$o])); echo json_last_error_msg();",
            "bool(false)\nRecursion detected",
        ),
        (
            "$a = ['0123456789']; for ($i = 0; $i < 40; $i++) { $a = [$a, $a]; } json_encode($a);",
            MEMORY,
        ),
        (
            "class J implements JsonSerializable { function jsonSerialize(): mixed { return [new J]; } }
             var_dump(json_encode(new J)); echo json_last_error_msg();",
            "bool(false)\nMaximum stack depth exceeded",
        ),
        (
            "$s = str_repeat('[', 3000000); var_dump(json_decode($s)); echo json_last_error_msg();",
            "NULL\nMaximum stack depth exceeded",
        ),
        (
            "$n = 50000; $s = str_repeat('[', $n) . str_repeat(']', $n);
             $v = json_decode($s, true, $n + 1); echo gettype($v), strlen(json_encode($v, 0, $n + 1));",
            "array100000",
        ),
        (
            "$s = str_repeat('{\"a\":', 3000000); var_dump(json_decode($s, false, PHP_INT_MAX >> 32));",
            "",
        ),
        ("json_decode('[' . str_repeat('[],', 2000000) . '[]]');", MEMORY),
    ]);
}

#[test]
fn comparisons_and_array_functions_survive_cycles() {
    let cycle = "$a = [1]; $a[] = &$a; $b = [1]; $b[] = &$b;";
    let nested = "Nesting level too deep";
    for op in [
        "$a == $b",
        "$a <=> $b",
        "in_array($a, [$b])",
        "array_search($a, [$b])",
    ] {
        let text = capped(&format!("{cycle} {op};"));
        assert!(text.contains(nested), "{op}: {text}");
    }
    for call in [
        "$l = [$a, $b, $a]; sort($l)",
        "$l = [$a, $b, $a]; usort($l, fn($x, $y) => $x <=> $y)",
        "max($a, $b)",
        "array_unique([$a, $b], SORT_REGULAR)",
        "count($a, COUNT_RECURSIVE)",
        "array_merge_recursive($a, $b)",
        "array_replace_recursive($a, $b)",
        "@implode(',', $a)",
        "serialize($a)",
        "http_build_query($a)",
        "filter_var($a, FILTER_VALIDATE_INT, FILTER_REQUIRE_ARRAY)",
        "mb_convert_encoding($a, 'UTF-8', 'UTF-8')",
        "array_walk_recursive($a, fn() => 1)",
    ] {
        capped(&format!("{cycle} {call}; echo 'end';"));
    }
    check(&[(
        "$a = []; for ($i = 0; $i < 100000; $i++) { $a = [$a]; }
         $b = []; for ($i = 0; $i < 100000; $i++) { $b = [$b]; } var_dump($a == $b);",
        "",
    )]);
}

#[test]
fn recursive_conversions_do_not_overflow_the_native_stack() {
    check(&[
        (
            "$a = 1; for ($i = 0; $i < 60000; $i++) { $a = ['k' => $a]; } http_build_query($a);",
            "",
        ),
        (
            "$a = 'x'; for ($i = 0; $i < 60000; $i++) { $a = [$a]; } mb_convert_encoding($a, 'UTF-8', 'UTF-8');",
            "Maximum call stack size",
        ),
        (
            "$a = 'x'; for ($i = 0; $i < 60000; $i++) { $a = [$a]; }
             filter_var($a, FILTER_DEFAULT, FILTER_REQUIRE_ARRAY);",
            "Maximum call stack size",
        ),
        (
            "$a = ['k' => 'v']; for ($i = 0; $i < 40; $i++) { $a = [$a, $a]; } http_build_query($a);",
            MEMORY,
        ),
        (
            "class A implements IteratorAggregate {
                 function getIterator(): Traversable { return new A; } }
             foreach (new A as $x) {}",
            "getIterator()",
        ),
    ]);
}

#[test]
fn magic_methods_that_recurse_end_with_an_error() {
    check(&[
        (
            "class A { function __toString(): string { return 'a' . $this; } } echo new A;",
            "exceeded",
        ),
        (
            "class A { function __toString(): string { return strtoupper($this); } } echo new A;",
            "exceeded",
        ),
        (
            "class A { function __destruct() { new A; } } new A; echo 'end';",
            "exceeded",
        ),
        (
            "class A { public $x; function __destruct() { $this->x = new A; } } $a = new A; unset($a);",
            "Infinite recursion?",
        ),
        (
            "class A { public $n; function __destruct() {} }
             $a = null; for ($i = 0; $i < 20000; $i++) { $b = new A; $b->n = $a; $a = $b; }
             unset($b); $a = null; echo 'end';",
            "end",
        ),
        (
            "class A { function __get($n) { return $this->{$n . 'x'}; } } (new A)->a;",
            "",
        ),
    ]);
}

#[test]
fn copies_of_large_values_are_budgeted() {
    check(&[
        ("array_fill(0, 1000, str_repeat('x', 1 << 20));", MEMORY),
        (
            "array_fill_keys(range(0, 999), str_repeat('x', 1 << 20));",
            MEMORY,
        ),
        ("array_pad([], 1000, str_repeat('x', 1 << 20));", MEMORY),
        ("unpack('C*', str_repeat('x', 8 << 20));", MEMORY),
        ("str_repeat('x', 1 << 40);", MEMORY),
        ("range(0, 1 << 40);", "range"),
        ("$s = 'x'; while (true) { $s .= $s; }", MEMORY),
        ("$a = []; while (true) { $a[] = new stdClass; }", MEMORY),
    ]);
}

#[test]
fn deeply_nested_source_is_rejected_or_compiled() {
    for (open, middle, close) in [
        ("(", "1", ")"),
        ("[", "1", "]"),
        ("-", "1", ""),
        ("!", "1", ""),
        ("1+(", "1", ")"),
        ("true ? 1 : (", "1", ")"),
        ("fn() => ", "1", ""),
        ("$a[", "1", "]"),
        ("$", "a", ""),
        ("f(", "1", ")"),
        ("new class { public $a = ", "1", "; }"),
    ] {
        let code = format!(
            "eval('$z = ' . str_repeat('{open}', 100000) . '{middle}' . str_repeat('{close}', 100000) . ';');"
        );
        capped(&code);
    }
    for (open, close) in [
        ("{", "}"),
        ("if (1) {", "}"),
        ("while (0) ", ";"),
        ("function f() {", "}"),
        ("if (1) ", ";"),
        ("try {", "} finally {}"),
    ] {
        capped(&format!(
            "eval(str_repeat('{open}', 100000) . str_repeat('{close}', 100000));"
        ));
    }
    // Left-deep chains nest in the tree without nesting in the source.
    for link in ["+1", ".\"a\"", "->a", "[0]", "??1", "&&1"] {
        capped(&format!(
            "eval('$z = @$a' . str_repeat('{link}', 100000) . ';');"
        ));
    }
}

#[test]
fn long_dates_and_sessions_are_bounded() {
    check(&[
        (
            "var_dump(strtotime(str_repeat(\"\\x01\", 1 << 21)));",
            "bool(false)",
        ),
        (
            "var_dump(strtotime(str_repeat('-', 1 << 17)));",
            "bool(false)",
        ),
        (
            "echo date_parse(str_repeat('(', 1 << 20))['error_count'] > 0 ? 'refused' : 'read';",
            "refused",
        ),
        (
            "var_dump(@DateTime::createFromFormat(str_repeat('Y', 1 << 20), str_repeat('1', 1 << 20)));",
            "bool(false)",
        ),
        ("echo strlen(date(str_repeat('c', 1 << 21)));", MEMORY),
        (
            "ob_start(); session_save_path(sys_get_temp_dir() . '/cuaphp_rc_' . getmypid()); session_start();
             $a = []; for ($i = 0; $i < 5000; $i++) $a = [$a]; $_SESSION['a'] = $a;
             try { session_write_close(); } catch (Error $e) { echo $e->getMessage(); }
             session_start(); var_dump(session_decode('a|' . str_repeat('a:1:{i:0;', 100000)));
             rmdir(session_save_path());",
            "Maximum nesting level of serialize() reachedbool(false)",
        ),
    ]);
}

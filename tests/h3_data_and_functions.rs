#![forbid(unsafe_code)]

use cuaphp::host::BufferHost;
use cuaphp::vm::{ExecutionBudget, Vm};
use cuaphp::{compile, execute_source, source_from_bytes};

#[test]
fn ordered_array_keys_coercion_and_reinsertion() {
    let code = br#"<?php
$a = ["8" => "a", "08" => "b", 8 => "c", -2 => "d"];
$a[] = "e";
unset($a["08"]);
$a["08"] = "re";
foreach ($a as $k => $v) { echo $k, ":", $v, ";"; }
echo "\n";
"#;
    let src = source_from_bytes("keys.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"8:c;-2:d;9:e;08:re;\n");
}

#[test]
fn cow_nested_arrays_and_preserved_inner_aliases() {
    let code = br#"<?php
$a = [1, 2];
$r =& $a[0];
$b = $a;
$b[0] = 9;
$b[1] = 8;
echo $a[0], $a[1], $b[0], $b[1], "|";

$m = [["n" => 10]];
$n = $m;
$n[0]["n"] += 5;
echo $m[0]["n"], "/", $n[0]["n"], "\n";
"#;
    let src = source_from_bytes("cow_alias.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"9298|10/15\n");
}

#[test]
fn foreach_by_ref_followed_by_foreach_by_value_and_break_cleanup() {
    let code = br#"<?php
$a = [1, 2, 3];
foreach ($a as &$v) {}
foreach ($a as $v) {}
unset($v);
echo $a[0], $a[1], $a[2], "|";

$sum = 0;
foreach ([10, 20, 30, 40] as $x) {
    if ($x === 30) break;
    $sum += $x;
}
echo $sum, "\n";
"#;
    let src = source_from_bytes("foreach.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"122|30\n");
}

#[test]
fn functions_closures_by_ref_params_variadics_named_args_and_recursion() {
    let code = br#"<?php
function bump(int &$v, int $by = 1): int {
    $v += $by;
    return $v;
}
function sum(int ...$xs): int {
    $t = 0;
    foreach ($xs as $x) { $t += $x; }
    return $t;
}
function fact(int $n): int {
    if ($n <= 1) return 1;
    return $n * fact($n - 1);
}

$x = 10;
$f = function (int $n = 1) use (&$x) { return $x += $n; };
echo $f(n: 2), "/", $f(), "/", $x, "|";
$y = 5;
echo bump($y, by: 3), "/", $y, "|", sum(1, 2, 3, 4), "|", fact(5), "\n";
"#;
    let src = source_from_bytes("funcs.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"12/13/13|8/8|10|120\n");
}

#[test]
fn strict_types_coercion_and_try_catch_finally_unwinding() {
    let strict_code = br#"<?php
declare(strict_types=1);
function take_int(int $n): int { return $n; }
function with_finally(): int {
    try {
        try { return 42; }
        finally { echo "inner;"; }
    } finally {
        echo "outer;";
    }
}
try {
    take_int("3");
    echo "bad";
} catch (TypeError $e) {
    echo "caught_type;";
} finally {
    echo "fin1;";
}
try {
    throw new RuntimeException("boom");
} catch (Exception $e) {
    echo "caught_exc;";
}
echo with_finally(), "\n";
"#;
    let src = source_from_bytes("strict.php", strict_code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"caught_type;fin1;caught_exc;inner;outer;42\n");

    // Non-strict file coerces "3" -> 3 cleanly.
    let weak_code = br#"<?php
function take_int(int $n): int { return $n + 1; }
echo take_int("3"), "\n";
"#;
    let weak_src = source_from_bytes("weak.php", weak_code.to_vec());
    let mut weak_host = BufferHost::default();
    execute_source(&weak_src, &mut weak_host, ExecutionBudget::default()).unwrap();
    assert_eq!(weak_host.stdout, b"4\n");
}

#[test]
fn memory_pressure_reclaims_arrays_and_refs_without_leaks() {
    let code = br#"<?php
$acc = 0;
for ($i = 0; $i < 2000; $i++) {
    $a = [$i, ["k" => $i + 1]];
    $r =& $a[0];
    $b = $a;
    $b[0] = $i * 2;
    $b[1]["k"]++;
    $acc += $a[0] + $b[1]["k"];
    unset($r, $b, $a);
}
echo $acc, "\n";
"#;
    let src = source_from_bytes("pressure.php", code.to_vec());
    let program = compile(&src).unwrap();
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    let out = vm.execute(&program, &mut host).unwrap();
    assert_eq!(out.exit_code, 0);
    // Sum_{i=0..1999} (2*i + (i + 2)) = Sum(3*i + 2) = 3*(1999*2000/2) + 4000 = 5_997_000 + 4_000 = 6_001_000
    assert_eq!(host.stdout, b"6001000\n");
    assert_eq!(vm.heap().live_arrays(), 0, "all temporary arrays reclaimed");
    assert_eq!(vm.heap().live_refs(), 0, "all temporary refs reclaimed");
}

#[test]
fn in_place_array_shift_unshift_and_splice_match_php_edge_cases() {
    let code = br#"<?php
// Empty array preserves next_int_key on shift, resets on unshift/splice.
$a = [5 => "x"]; unset($a[5]);
var_dump(array_shift($a)); $a[] = "y"; echo implode(",", array_keys($a)), "\n";
$a = [5 => "x"]; unset($a[5]);
echo array_unshift($a), ":"; $a[] = "y"; echo implode(",", array_keys($a)), "\n";
$a = [5 => "x"]; unset($a[5]);
echo count(array_splice($a, 0, 0)), ":"; $a[] = "y"; echo implode(",", array_keys($a)), "\n";

// Mixed int/string keys, cursor reset, and negative keys after draining to zero int keys.
$a = [5 => "a", "k" => "b", 10 => "c"]; next($a);
echo key($a), ":", array_shift($a), ":", key($a), ":"; $a[] = "d";
echo implode(",", array_keys($a)), "=", implode(",", $a), "\n";
$a = [5 => "a"]; array_shift($a); $a[-5] = "x"; $a[] = "y";
echo implode(",", array_keys($a)), "\n";

// Unshift with gaps and self-argument.
$a = [0 => "a", 1 => "b", 2 => "c"]; unset($a[1]); next($a);
echo array_unshift($a, "p", "q"), ":", key($a), ":", implode(",", $a), "\n";
$a = [1, 2]; array_unshift($a, $a);
echo count($a), ":", count($a[0]), ":", $a[1], ",", $a[2], "\n";

// Splice with references, gaps, and self-argument.
$x = 10; $y = 20;
$a = [2 => &$x, "s" => &$y, 9 => "z"];
unset($a[9]); $a[15] = "w";
$rem = array_splice($a, 0, 2, ["r1", "r2"]);
$x = 99; $y = 88;
echo $rem[0], ",", $rem["s"], "|", implode(",", $a), "\n";
$a = [1, 2, 3]; $rem = array_splice($a, 1, 1, $a);
echo implode(",", $rem), "|", implode(",", $a), "\n";

// Copy-on-write during foreach by value.
$a = [10, 20, 30, 40]; $b = $a; $out = [];
foreach ($a as $k => $v) { $out[] = "$k:$v"; if ($k === 1) array_shift($a); }
echo implode(",", $out), "|", implode(",", $a), "|", implode(",", $b), "\n";
unset($a, $b, $rem, $out, $x, $y);
"#;
    let src = source_from_bytes("array_in_place.php", code.to_vec());
    let program = compile(&src).unwrap();
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    let out = vm.execute(&program, &mut host).unwrap();
    assert_eq!(out.exit_code, 0);
    let expected = concat!(
        "NULL\n6\n",
        "0:0\n",
        "0:0\n",
        "k:a:k:k,0,1=b,c,d\n",
        "-5,0\n",
        "4:0:p,q,a,c\n",
        "3:2:1,2\n",
        "99,88|r1,r2,w\n",
        "2|1,1,2,3,3\n",
        "0:10,1:20,2:30,3:40|20,30,40|10,20,30,40\n",
    );
    assert_eq!(String::from_utf8_lossy(&host.stdout), expected);
    assert_eq!(vm.heap().live_arrays(), 0, "no leaked arrays");
    assert_eq!(vm.heap().live_refs(), 0, "no leaked refs");
}

#[test]
fn cow_string_append_one_megabyte_byte_by_byte_is_linear() {
    let code = br#"<?php
$s = "";
for ($i = 0; $i < 1048576; $i++) {
    $s .= "a";
}
$copy = $s;
$copy[0] = "b";
echo strlen($s), ":", $s[0], ":", $copy[0], "\n";
"#;
    let src = source_from_bytes("str_append_linear.php", code.to_vec());
    let mut host = BufferHost::default();
    let start = std::time::Instant::now();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"1048576:a:b\n");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "1 MiB byte-by-byte append took {:?} (expected linear time)",
        start.elapsed()
    );
}

#[test]
fn packed_list_shift_is_linear_and_matches_php_next_key_rules() {
    let code = br#"<?php
$a = [10, 20, 30]; unset($a[1]); $a[] = 40; echo implode(",", array_keys($a)), "|";
$b = [10, 20, 30]; array_pop($b); $b[] = 40; echo implode(",", array_keys($b)), "|";
$c = [10, 20, 30]; unset($c[2]); $c[] = 40; echo implode(",", array_keys($c)), "|";
$d = [10, 20, 30]; array_shift($d); array_pop($d); $d[] = 40; echo implode(",", array_keys($d)), "|";
$e = [10, 20, 30]; unset($e[0]); array_pop($e); $e[] = 40; echo implode(",", array_keys($e)), "|";
$f = []; array_unshift($f); $f[-5] = "x"; $f[] = "y"; echo implode(",", array_keys($f)), "|";
$g = [1]; array_splice($g, 0, 1); $g[-5] = "x"; $g[] = "y"; echo implode(",", array_keys($g)), "|";
$h = [1]; array_shift($h); $h[-5] = "x"; $h[] = "y"; echo implode(",", array_keys($h)), "\n";

// Draining a 16,000-element packed list with array_shift() must be O(n), not O(n^2).
$q = range(0, 15999);
$sum = 0;
while ($q) {
    $sum += array_shift($q);
}
echo $sum, "\n";
"#;
    let src = source_from_bytes("packed_list.php", code.to_vec());
    let mut host = BufferHost::default();
    let start = std::time::Instant::now();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        "0,2,3|0,1,2|0,1,3|0,1|1,2|-5,-4|-5,-4|-5,0\n127992000\n"
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "draining 16,000 elements with array_shift took {:?} (expected O(1) shift)",
        start.elapsed()
    );
}

#[test]
fn foreach_by_ref_preserves_pointer_across_shift_unshift_and_splice() {
    let code = br#"<?php
$a = [1, 2, 3, 4];
$s1 = [];
foreach ($a as &$v) { $s1[] = $v; array_shift($a); }
echo implode(",", $s1), ":", count($a), "|";

$a = [1, 2, 3];
$s2 = [];
foreach ($a as &$v) {
    $s2[] = $v;
    if ($v === 2) array_unshift($a, 0, 0, 0, 0, 0, 0, 0, 0);
}
echo implode(",", $s2), ":", count($a), "|";

$a = [0, 1, 2, 3, 4]; $done = 0; $s3 = [];
foreach ($a as &$v) { $s3[] = $v; if (!$done && $v === 3) { $done = 1; array_splice($a, 1, 2); } }
echo implode(",", $s3), "|";

$a = [0, 1, 2, 3, 4]; $done = 0; $s4 = [];
foreach ($a as &$v) { $s4[] = $v; if (!$done && $v === 0) { $done = 1; array_splice($a, 2, 2, ['x', 'y']); } }
echo implode(",", $s4), "|";

$a = [0, 1, 2, 3, 4]; $done = 0; $s5 = [];
foreach ($a as &$v) { $s5[] = $v; if (!$done && $v === 2) { $done = 1; array_splice($a, 1, 3, ['x', 'y']); } }
echo implode(",", $s5), "\n";
"#;
    let src = source_from_bytes("foreach_ref_shift_unshift_splice.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        "1,2,3,4:0|1,2,3:11|0,1,2,3,4|0,1,x,y,4|0,1,2,4\n"
    );
}

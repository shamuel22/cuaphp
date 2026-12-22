<?php
// Implicitly nullable parameters.
function a(int $x = null, ?int $y = null, $z = null, mixed $m = null, int|string $u = null, int|null $w = null, array $r = null) {}
class C { function m(C $c = null, $d = 1) { return fn(int $z = null) => 1; } }
abstract class D { abstract function g(string $s = null); }

// goto
$i = 0;
top:
echo $i++, "\n";
if ($i < 3) goto top;
foreach ([1, 2, 3] as $a) { foreach ([4, 5] as $b) { if ($a == 2) goto out; echo "$a$b "; } }
out:
echo "out\n";
function f($x) {
    try {
        try { if ($x) goto end; echo "no jump\n"; goto inner; echo "skipped\n"; inner: echo "inner\n"; }
        finally { echo "finally1\n"; }
    } finally { echo "finally2\n"; goto z; echo 1; z: echo "z\n"; }
    echo "after\n";
    end:
    return "end $x\n";
}
echo f(0), f(1);
function g() {
    $n = 0;
    again:
    try { $n++; if ($n < 3) throw new Exception("x$n"); echo "done $n\n"; }
    catch (Exception $e) { echo $e->getMessage(), "\n"; goto again; }
}
g();
function gen() { $i = 0; a: yield $i++; if ($i < 4) goto a; }
foreach (gen() as $v) echo $v;
echo "\n";
switch (2) { case 1: L1: echo "one\n"; break; case 2: echo "two\n"; goto L1; }
while (true) { while (true) { goto done; } }
done:

// Text in stack traces is escaped.
function t($s) { throw new Exception("e"); }
foreach (["a\\b\n\t\x01\xff'q", "\e\"é\x7f~\f\v\r\0", "\\234567890123\\\\", "\n23456789012345\n7"] as $s)
    try { t($s); } catch (Exception $e) { echo $e->getTraceAsString(), "\n"; }

// Streams
$t = tempnam(sys_get_temp_dir(), "zz"); file_put_contents($t, "abc\ndef--gh");
$f = fopen($t, "r+"); $m = stream_get_meta_data($f); unset($m['uri']); var_dump($m);
foreach (['php://memory' => 'w+', 'php://temp' => 'r', 'php://output' => 'w'] as $u => $mode) var_dump(stream_get_meta_data(fopen($u, $mode)));
var_dump(stream_get_line($f, 10, "\n"), stream_get_line($f, 2), stream_get_line($f, 0, "--"), stream_get_line($f, 10), stream_get_line($f, 10));
fclose($f); unlink($t);
try { stream_get_meta_data($f); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
$f = fopen("php://temp", "w+"); fwrite($f, "abc"); print_r(array_slice(fstat($f), 13));
echo date_default_timezone_set("US/Eastern"), date(" e T", 0), "\n";
var_dump(ini_set("date.timezone", "Mars/Base"));

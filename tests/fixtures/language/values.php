<?php
$arr = ['x' => ['y' => [1, 2, 3]], 'z' => 'str']; $name = 'arr'; $obj = new stdClass; $obj->list = [1, 2]; $obj->{'odd key'} = 5; $prop = 'list';
echo "simple $arr[z] {$arr['x']['y'][2]} {$name} {$obj->list[1]} $obj->list2 {$$name['z']} \x41\u{1F600}\101\$\n";
echo <<<EOT
    heredoc {$obj->{'odd key'}} and {$obj->$prop[0]}
      indented "quotes" \\ 
    EOT . "|\n";
echo <<<'N'
  raw $x {$y}
  N, "\n";
list('a' => $q, 'b' => list(, $r)) = ['a' => 1, 'b' => [2, 3]]; echo $q, $r, "\n";
foreach ([[1, [2, 3]], [4, [5, 6]]] as [$one, [$two, $three]]) echo $one + $two + $three, ' '; echo "\n";
[$q, $r] = [$r, $q]; echo $q, $r, "\n";
$src = [1, 2]; [$g, &$h] = $src; $h = 9; echo implode(',', $src), "\n";
$x = ['a' => ['b' => null]]; var_dump(isset($x['a']['b']), isset($x['a']), empty($x['a']['c']), $x['q']['w'] ?? 'dflt', isset($obj->list[0], $obj->nope));
$x['a']['b']['c'][] = 1; $x['n'] ??= 7; $x['n'] ??= 8; echo json_encode($x), "\n";
$fn = function () use (&$total, $q) { static $calls = 0; $total += $q; return ++$calls; }; $fn(); echo $fn(), $total, "\n";
$data = [1, 2]; $rr = &$data[1]; $rr = 50; echo implode(',', $data), "\n";
function defaults($a, $b = [1, 'k' => PHP_INT_SIZE * 2], ...$rest) { return json_encode([$a, $b, $rest]); } echo defaults(1), defaults(1, 2, 3, z: 4), defaults(b: 5, a: 6), defaults(...[1, 2], ...['x' => 3]), "\n";
echo 07 + 0b11 + 0x1f + 1_000 + 0o17, ' ', 10 % 3, ' ', -7 % 3, ' ', 2 ** -1, ' ', 7 <=> 3, ' ', 1 + 1 . '2', "\n";
var_dump(1 <=> 2, "abc" == 0, null ?? 5, "10" == "1e1", 0 == "", [1, 2] === [2 => 1], 0.1 + 0.2, 1e100, (int) "12abc", 7.0, -0.0, PHP_INT_MAX + 1);
function gen() { try { $got = yield 'k' => 1; echo "got $got\n"; yield from inner(); return 'ret'; } finally { echo "fin\n"; } } function inner() { yield 10; yield 20; return 3; }
$g = gen(); echo $g->key(), $g->current(), "\n"; $g->send('S'); while ($g->valid()) { echo $g->key(), "=>", $g->current(), "\n"; $g->next(); } echo $g->getReturn(), "\n";
function fin() { foreach ([1, 2] as $x) { try { if ($x == 1) continue; return "r$x"; } finally { echo "f$x "; } } } echo fin(), "\n";
try { try { throw new RuntimeException('a'); } finally { echo "cleanup\n"; } } catch (LogicException | RuntimeException $e) { echo get_class($e), "\n"; }
$z = null; echo $z?->foo?->bar ?? 'nullsafe', $z?->foo(bar()), "\n";
$v = 5; echo match (true) { $v < 3 => 'small', $v < 10 => 'medium', default => 'big' }, "\n"; try { echo match ($v) { 1 => 2 }; } catch (\UnhandledMatchError $e) { echo $e->getMessage(), "\n"; }
$val = $v ?: 'x'; $t = fn($x) => fn($y) => $x * $y + $v; echo $t(3)(4), $val, "\n"; print("print\n") && print "";
$anon = new class(5) extends ArrayObjectLike implements Countable { public function __construct(public int $n) {} public function count(): int { return $this->n; } }; class ArrayObjectLike { public $p = 1; } echo count($anon), $anon->p, str_contains(get_class($anon), 'ArrayObjectLike@anonymous') ? 'anon' : get_class($anon), "\n";
echo __LINE__, basename(__FILE__), "\n"; unset($x['a']['b'], $obj->list); var_dump($x, $obj); $i = 5; $i <<= 2; $i |= 1; $i ^= 3; echo $i, ~$i, !$i ? 't' : 'f', "\n"; $str = 'abc'; $str[1] = 'X'; $str[5] = 'Y'; echo $str, $str[-1], "\n";
const TOP = [1, 'two' => [3]]; echo TOP['two'][0], "\n"; echo "a" . 1.0 . true . null . 2.50, "\n"; var_dump((object) ['a' => 1], (array) 'x', (bool) '0', (string) 1.0, 1.5e3);

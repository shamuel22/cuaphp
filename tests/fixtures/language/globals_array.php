<?php
$x = 1; $a = $GLOBALS; $a['x'] = 2; var_dump($x, isset($GLOBALS['x']), count($GLOBALS) > 3, array_key_exists('x', $GLOBALS));
foreach ($GLOBALS as $k => $v) if ($k === 'x') echo "found\n";
$k = 'dyn'; $GLOBALS[$k] = 5; echo $dyn, "\n"; $GLOBALS['arr'][] = 7; echo json_encode($arr), "\n";
function f() { $GLOBALS['x']++; unset($GLOBALS['dyn']); global $x; return $x; } echo f(), isset($dyn) ? 'set' : 'unset', "\n";
interface A{} interface B extends A{} interface C{} interface D{}
class P implements C { function __toString(){return '';} } class Q extends P implements D, B {}
print_r(class_implements('Q')); print_r(class_implements('B'));print_r(class_implements('P'));
class R implements B, C, IteratorAggregate { function getIterator(): Iterator {} } print_r(class_implements('R'));
function &g() { $o = ['made here']; $GLOBALS['alias'] = &$o; return $GLOBALS['alias']; }
g(); echo json_encode($alias), "\n"; $n = 'dynamic'; $src = 1; $$n = &$src; $src = 2; echo $dynamic, "\n";
function h() { $GLOBALS['undefined_one'] ??= 5; return $GLOBALS['missing']; } var_dump(h(), $undefined_one);

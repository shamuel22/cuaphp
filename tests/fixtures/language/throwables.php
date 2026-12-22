<?php
function f(int $x, ...$r) { throw new LogicException("boo", 3, new Exception("inner")); }
class A { function m($a) { return array_map(function($q) { f(1, "a long string of chars", 1.5, [1], $this, null, true); }, [1]); } static function s() { (new A)->m('x'); } }
try { A::s(); } catch (Exception $e) { echo $e, "\n"; echo $e->getTraceAsString(), "\n"; var_dump(count($e->getTrace()), $e->getCode(), $e->getLine()); }
try { f("abc"); } catch (TypeError $e) { echo $e, "\n"; }
try { f(); } catch (Error $e) { echo $e, "\n"; }
try { strlen([]); } catch (Error $e) { echo $e, "\n"; }
try { strlen(); } catch (Error $e) { echo $e, "\n"; }
try { new Exception([]); } catch (Error $e) { echo $e, "\n"; }
class E2 extends InvalidArgumentException { protected $message = "own"; public $extra = 5; }
var_dump(new E2);
print_r(new E2("z"));
echo (new ErrorException("a",1,2,"file",7)), "\n";
function g() { yield 1; throw new Exception("gen"); }
try { foreach (g() as $x); } catch (Exception $e) { echo $e, "\n"; }
$g = g(); $g->current();
try { $g->next(); } catch (Exception $e) { echo $e, "\n"; }
function b() { debug_print_backtrace(); var_dump(debug_backtrace()); var_dump(func_num_args(), func_get_args()); }
b(1, 'x');
try { (function() { throw new Exception; })(); } catch (Exception $e) { echo $e, "\n"; }
try { eval('foo bar'); } catch (ParseError $e) { echo get_class($e), $e->getLine(), "\n"; }
try { $e->message; } catch (Error $e) { echo $e->getMessage(), "\n"; }
try { 1 % 0; } catch (DivisionByZeroError $e) { echo $e, "\n"; }
f(1);

<?php
var_dump(str_replace(['Bench\\', '\\'], ['', '/'], 'Bench\\Service\\S1'));
var_dump(str_replace(['a','b','c'], ['1'], 'aabbcc', $n), $n);
var_dump(str_replace(['a','b'], 'x', ['k'=>'ab', 'z'=>'cab'], $n), $n);
var_dump(str_ireplace(['A','b'], ['q','r'], 'aAbB', $n), $n);
var_dump(str_replace('', 'x', 'abc'), str_replace('a', 'b', ''), str_replace(1, 2, 121));
try { str_replace('a', ['b'], 'a'); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
var_dump(str_replace('a', 'b', ['x' => ['a'], 'y' => null, 'z' => 5]));
$f = 'str_replace'; var_dump($f(['a'], ['b'], 'cat'));

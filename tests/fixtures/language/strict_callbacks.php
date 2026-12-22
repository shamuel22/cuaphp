<?php
declare(strict_types=1);
// `strict_types` is about calls written in the file, not those made by built-in functions.
function f(string $s) { return $s; }
var_dump(array_map('strlen', [12]), array_map('urldecode', ['a' => 5]), array_map(strlen(...), [12]));
var_dump(array_map('f', [1]));
try { strlen(5); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
try { f(5); } catch (TypeError $e) { echo substr($e->getMessage(), 0, 60), "\n"; }

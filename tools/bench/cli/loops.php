<?php
// Integer arithmetic and calls.
function fib($n) { return $n < 2 ? $n : fib($n - 1) + fib($n - 2); }
$sum = 0;
for ($i = 0; $i < 1000000; $i++) { $sum = ($sum + $i * 7) % 1000003; }
echo $sum, ' ', fib(25), "\n";

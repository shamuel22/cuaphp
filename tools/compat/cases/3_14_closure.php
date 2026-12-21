<?php
$x = 10;
$f = function (int $n = 1) use (&$x) { return $x += $n; };
echo $f(n: 2), "/", $f(), "/", $x, "\n";

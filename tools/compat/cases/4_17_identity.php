<?php
class Box { public int $n = 1; }
$a = new Box();
$b = $a;
$c = clone $a;
$b->n = 2;
var_dump($a === $b, $a === $c, $a->n, $c->n);

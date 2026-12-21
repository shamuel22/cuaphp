<?php
$a = ["8" => "a", "08" => "b", 8 => "c", -2 => "d"];
$a[] = "e";
foreach ($a as $k => $v) { var_dump($k, $v); }

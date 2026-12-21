<?php
declare(strict_types=1);
function integer(int $n): int { return $n; }
try { integer("3"); }
catch (TypeError $e) { echo "TypeError\n"; }

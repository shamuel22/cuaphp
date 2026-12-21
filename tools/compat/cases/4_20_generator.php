<?php
function sequence() {
    try { yield 1; yield 2; }
    finally { echo "closed\n"; }
}
$g = sequence();
echo $g->current(), "\n";
unset($g);

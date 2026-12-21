<?php
function check() {
    try { return 1; }
    finally { echo "cleanup\n"; }
}
echo check(), "\n";

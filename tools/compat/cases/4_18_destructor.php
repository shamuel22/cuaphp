<?php
class Resource {
    public function __destruct() { echo "freed\n"; }
}
$a = new Resource();
$b = $a;
unset($a);
echo "still\n";
unset($b);
echo "end\n";

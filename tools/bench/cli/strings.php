<?php
$out = ''; $total = 0;
for ($i = 0; $i < 100000; $i++) {
    $word = 'item-' . $i;
    $out .= strtoupper(substr($word, 0, 4)) . ',';
    $total += strlen(str_replace('item', 'x', $word)) + (strpos($word, '9') === false ? 0 : 1);
}
echo strlen($out), ' ', $total, ' ', md5($out), "\n";

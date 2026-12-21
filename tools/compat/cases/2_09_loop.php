<?php
$sum = 0;
for ($i = 1; $i <= 5; $i++) {
    if ($i === 3) continue;
    $sum += $i;
}
echo $sum, "\n";

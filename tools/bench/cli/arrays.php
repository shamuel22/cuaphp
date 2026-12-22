<?php
$rows = [];
for ($i = 0; $i < 100000; $i++) { $rows[] = ['id' => $i, 'group' => $i % 97, 'v' => ($i * 31) % 1009]; }
$groups = [];
foreach ($rows as $row) {
    $g = $row['group'];
    $groups[$g] = ($groups[$g] ?? 0) + $row['v'];
}
$copy = $rows;
foreach ($copy as &$row) { $row['v']++; }
unset($row);
$sum = 0;
foreach ($copy as $i => $row) { $sum += $row['v'] - $rows[$i]['v']; }
echo count($groups), ' ', $groups[96], ' ', $sum, "\n";

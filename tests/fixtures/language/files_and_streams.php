<?php
$d = sys_get_temp_dir() . '/phpx_fixture_' . getmypid();
mkdir($d); touch("$d/b.txt"); file_put_contents("$d/a.csv", "id,name\n1,\"Ann \"\"A\"\"\"\n2,\"two\nlines\"\n\n3,x;y\n");
$h = fopen("$d/a.csv", 'r');
while (($row = fgetcsv($h, null, ',', '"', '')) !== false) echo json_encode($row), "\n";
fclose($h);
$h = fopen("$d/out.csv", 'w');
foreach ([['a b', 'c"d', 'e,f', '', null, 1.5, true], ['plain', "tab\t", "nl\n"]] as $r) echo fputcsv($h, $r, ',', '"', ''), "\n";
fclose($h);
echo file_get_contents("$d/out.csv");
print_r(array_map('basename', glob("$d/*.csv")));
var_dump(glob("$d/none*"), fnmatch('*.t[xy]t', 'b.txt'), fnmatch('a?c', 'abd'));
$names = []; $dir = opendir($d); while (($n = readdir($dir)) !== false) $names[] = $n; closedir($dir); sort($names); echo implode(' ', $names), "\n";
chmod("$d/b.txt", 0600); printf("%o %d %s\n", fileperms("$d/b.txt"), filesize("$d/a.csv"), filetype($d));
symlink("$d/b.txt", "$d/link"); var_dump(is_link("$d/link"), basename(readlink("$d/link")), is_executable("$d/b.txt"));
print_r(pathinfo('/x/y.tar.gz')); echo pathinfo('/x/noext', PATHINFO_EXTENSION), pathinfo('/a/.htaccess', PATHINFO_FILENAME), "\n";
$s = stat("$d/a.csv"); var_dump($s['size'] === $s[7], count($s), @stat("$d/missing"));

foreach (glob("$d/*") as $f) unlink($f); var_dump(rmdir($d));

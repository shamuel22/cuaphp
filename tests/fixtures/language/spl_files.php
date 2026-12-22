<?php
$dir = sys_get_temp_dir() . '/phpx-spl-' . getmypid();
mkdir("$dir/sub/deep", 0777, true);
file_put_contents("$dir/one.txt", "first\nsecond\n\nfourth\n");
file_put_contents("$dir/data.csv", "a,b\n\"x \"\"y\"\"\",2\n");
file_put_contents("$dir/sub/two.tar.gz", 'zz');
file_put_contents("$dir/sub/deep/three", '');
$strip = fn ($path) => str_replace($dir, 'DIR', (string) $path);

$info = new SplFileInfo("$dir/sub/two.tar.gz");
var_dump($info->getFilename(), $info->getExtension(), $info->getBasename('.gz'), $info->getSize(), $info->isFile(), $info->isDir(), $info->getType());
echo $strip($info), ' ', $strip($info->getPath()), ' ', $strip($info->getPathInfo()), "\n";
try {
    (new SplFileInfo("$dir/none"))->getSize();
} catch (RuntimeException $e) {
    echo $strip($e->getMessage()), "\n";
}

$names = [];
foreach (new DirectoryIterator($dir) as $entry) {
    $names[] = $entry->getFilename() . ($entry->isDot() ? ' dot' : '') . ($entry->isDir() ? ' dir' : '');
}
sort($names);
print_r($names);
$names = [];
foreach (new FilesystemIterator($dir, FilesystemIterator::KEY_AS_FILENAME) as $name => $entry) {
    $names[] = $name . ' ' . $entry::class;
}
sort($names);
print_r($names);
foreach ([0, 1, 2] as $mode) {
    $names = [];
    $walk = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($dir, FilesystemIterator::SKIP_DOTS), $mode);
    foreach ($walk as $path => $entry) {
        $names[] = $strip($path) . ' ' . $walk->getSubPathname() . ' ' . $walk->getDepth();
    }
    sort($names);
    print_r($names);
}
$glob = new GlobIterator("$dir/*.txt");
echo count($glob), "\n";
foreach ($glob as $path => $entry) {
    echo $strip($path), "\n";
}
try {
    new DirectoryIterator("$dir/none");
} catch (UnexpectedValueException $e) {
    echo $strip($e->getMessage()), "\n";
}

$file = new SplFileObject("$dir/one.txt");
foreach ($file as $n => $line) {
    echo $n, ':', json_encode($line), ' ';
}
echo "\n";
$file->setFlags(SplFileObject::DROP_NEW_LINE | SplFileObject::READ_AHEAD | SplFileObject::SKIP_EMPTY);
foreach ($file as $n => $line) {
    echo $n, ':', json_encode($line), ' ';
}
echo "\n";
$file->setFlags(0);
$file->seek(1);
var_dump($file->key(), $file->current());
$csv = new SplFileObject("$dir/data.csv");
$csv->setFlags(SplFileObject::READ_CSV | SplFileObject::READ_AHEAD | SplFileObject::SKIP_EMPTY);
$csv->setCsvControl(',', '"', '');
foreach ($csv as $row) {
    echo json_encode($row), "\n";
}
$out = new SplFileObject("$dir/out.txt", 'w+');
var_dump($out->fwrite("hello\nworld"), $out->ftell(), $out->fseek(0), $out->fgets(), $out->fread(3), $out->eof());
$tmp = new SplTempFileObject();
$tmp->fputcsv(['a b', 'c"d'], escape: '');
$tmp->rewind();
var_dump($tmp->fgets());
foreach (["$dir/none", $dir] as $bad) {
    try {
        new SplFileObject($bad);
    } catch (Exception $e) {
        echo get_class($e), ': ', $strip($e->getMessage()), "\n";
    }
}
$walk = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($dir, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
foreach ($walk as $entry) {
    $entry->isDir() ? rmdir($entry->getPathname()) : unlink($entry->getPathname());
}
rmdir($dir);
var_dump(file_exists($dir));

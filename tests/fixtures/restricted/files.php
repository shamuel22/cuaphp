<?php
// Arguments: a writable directory and one the profile does not list. Prints one line per check.
[, $rw, $out] = $argv;
$show = function (string $what, callable $f) use ($rw, $out) {
    $warnings = [];
    set_error_handler(function ($n, $m) use (&$warnings) { if (error_reporting() & $n) $warnings[] = $m; return true; });
    $result = json_encode($f(), JSON_UNESCAPED_SLASHES);
    restore_error_handler();
    echo str_replace([$rw, $out], ['RW', 'OUT'], "$what: $result " . implode(' | ', $warnings)), "\n";
};
$show('mkdir', fn () => mkdir("$rw/a"));
$show('mkdir again', fn () => mkdir("$rw/a"));
$show('mkdir deep', fn () => [mkdir("$rw/b/c/d", 0700, true), is_dir("$rw/b/c/d"), fileperms("$rw/b/c") & 0777]);
$show('mkdir deep again', fn () => mkdir("$rw/b/c/d", 0700, true));
$show('mkdir without parent', fn () => mkdir("$rw/no/x"));
$show('write', fn () => [file_put_contents("$rw/a/f", 'one'), file_put_contents("$rw/a/f", 'two', FILE_APPEND), file_get_contents("$rw/a/f")]);
$show('truncate', fn () => [file_put_contents("$rw/a/f", 'x'), filesize("$rw/a/f")]);
$show('fopen x', fn () => [is_resource(@fopen("$rw/a/n", 'x')), @fopen("$rw/a/n", 'x'), is_resource(fopen("$rw/a/n", 'c+'))]);
$show('fopen r+ missing', fn () => fopen("$rw/a/none", 'r+'));
$show('stat', fn () => [stat("$rw/a/f")['size'], lstat("$rw/a/f")['size'], filetype("$rw/a"), is_file("$rw/a/f"), is_readable("$rw/a/f"), is_writable("$rw/a/f"), is_writable("$rw/a"), is_executable("$rw/a/f")]);
$show('missing', fn () => [file_exists("$rw/none"), is_file("$rw/none"), filesize("$rw/none"), stat("$rw/none"), lstat("$rw/none"), realpath("$rw/none")]);
$show('chmod', fn () => [chmod("$rw/a/f", 0640), fileperms("$rw/a/f") & 0777]);
$show('link in', fn () => [symlink("$rw/a/f", "$rw/a/l"), is_link("$rw/a/l"), readlink("$rw/a/l"), file_get_contents("$rw/a/l"), realpath("$rw/a/l"), lstat("$rw/a/l")['size'] === strlen("$rw/a/f")]);
$show('link relative', fn () => [symlink('f', "$rw/a/r"), file_get_contents("$rw/a/r")]);
$show('chmod through link', fn () => [chmod("$rw/a/l", 0600), fileperms("$rw/a/f") & 0777]);
$show('hard link', fn () => [link("$rw/a/f", "$rw/a/h"), stat("$rw/a/h")['nlink']]);
$show('rename', fn () => [rename("$rw/a/h", "$rw/b/h"), file_exists("$rw/a/h"), file_get_contents("$rw/b/h")]);
$show('rename missing', fn () => rename("$rw/none", "$rw/x"));
$show('copy', fn () => [copy("$rw/a/f", "$rw/b/f"), file_get_contents("$rw/b/f")]);
$show('touch', fn () => [touch("$rw/t"), is_file("$rw/t"), filesize("$rw/t")]);
$show('scandir', fn () => [scandir("$rw/a"), scandir("$rw/a/.."), array_map('basename', glob("$rw/a/*"))]);
$show('scandir missing', fn () => scandir("$rw/none"));
$show('opendir', function () use ($rw) { $d = opendir("$rw/a"); $n = []; while (($e = readdir($d)) !== false) $n[] = $e; sort($n); return $n; });
$show('tempnam', fn () => str_starts_with(tempnam("$rw/a", 'tmp'), "$rw/a/tmp"));
$show('rmdir full', fn () => rmdir("$rw/a"));
$show('rmdir', fn () => rmdir("$rw/b/c/d"));
$show('unlink link', fn () => [unlink("$rw/a/l"), file_exists("$rw/a/f")]);
$show('unlink', fn () => [unlink("$rw/a/f"), file_exists("$rw/a/f"), unlink("$rw/a/f")]);
$show('sqlite', function () use ($rw) {
    $db = new PDO("sqlite:$rw/x.db"); $db->exec('create table t (a); insert into t values (1)');
    $wal = $db->query('pragma journal_mode = wal')->fetchColumn();
    $two = new PDO("sqlite:$rw/a/../x.db"); $two->exec('insert into t values (2)');
    return [$db->query('select sum(a) from t')->fetchColumn(), $wal, file_exists("$rw/x.db-wal"), fileperms("$rw/x.db") & 0133];
});
// `$rw/out` leads to the directory that is not listed.
foreach (["$out", "$rw/out", "$rw/../" . basename($out)] as $i => $dir) {
    $show("outside $i", function () use ($dir, $rw) {
        try { new PDO("sqlite:$dir/new.db"); $db = true; } catch (PDOException) { $db = false; }
        return [@mkdir("$dir/new"), @mkdir("$dir/new/x", 0777, true), @file_put_contents("$dir/new", 'x'), @touch("$dir/new"),
            @rename("$dir/keep", "$rw/stolen"), @rename("$rw/t", "$dir/new"), @link("$dir/keep", "$rw/stolen"), @link("$rw/t", "$dir/new"),
            @symlink("$rw/t", "$dir/new"), @unlink("$dir/keep"), @rmdir("$dir/empty"), @chmod("$dir/keep", 0777), @copy("$dir/keep", "$rw/stolen"),
            @file_exists("$dir/keep"), @stat("$dir/keep"), @lstat("$dir/keep"), @readlink("$dir/keep"), @scandir($dir), @opendir($dir),
            @glob("$dir/*"), @realpath("$dir/keep"), @is_readable("$dir/keep"), @is_writable("$dir/keep"), @tempnam($dir, 't'), $db];
    });
}
$show('relative link out', fn () => symlink('../' . basename($out) . '/keep', "$rw/sneaky"));
$show('message', fn () => unlink("$out/keep"));

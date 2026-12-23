<?php
// What `unserialize()` accepts, and what it refuses.
enum Suit: string { case H = 'h'; case S = 's'; }
spl_autoload_register(function ($n) { echo "  load(", addcslashes($n, "\0..\37"), ")\n"; });
class T { public int $n = 0; public $a; }
$try = function (string $label, string $data, array $o = []) {
    echo "$label\n";
    set_error_handler(function ($n, $m) { echo "  warn: $m\n"; return true; });
    try { $v = unserialize($data, $o); echo '  ', str_replace("\n", ' ', var_export($v, true)), "\n"; }
    catch (Throwable $e) { echo '  ', get_class($e), ': ', $e->getMessage(), "\n"; }
    restore_error_handler();
};
$try('enum allowed all', 'E:6:"Suit:H";');
$try('enum none', 'E:6:"Suit:H";', ['allowed_classes' => false]);
$try('enum listed', 'E:6:"Suit:H";', ['allowed_classes' => ['suit']]);
$try('enum other listed', 'E:6:"Suit:H";', ['allowed_classes' => ['T']]);
$try('enum path', 'E:10:"../../x/y:";');
$try('enum path2', 'E:11:"../../x/y:H";');
$try('enum missing', 'E:6:"Nope:H";');
$try('object path', 'O:9:"../../x/y":0:{}');
$try('object path none', 'O:9:"../../x/y":0:{}', ['allowed_classes' => false]);
$try('object missing', 'O:4:"Nope":0:{}');
$try('object space', 'O:4:"No e":0:{}');
$try('object backslash', 'O:5:"\Nope":0:{}');
$try('object backslash2', 'O:2:"\T":0:{}');
$try('dup key', 'a:3:{i:0;a:1:{i:0;i:7;}i:0;i:5;i:1;r:3;}');
$try('dup key R', 'a:3:{i:0;a:1:{i:0;i:7;}i:0;i:5;i:1;R:3;}');
$try('dup slot r', 'a:3:{i:0;i:7;i:0;i:5;i:1;r:2;}');
$try('dup slot R', 'a:3:{i:0;i:7;i:0;i:5;i:1;R:2;}');
$try('dup object', 'a:3:{i:0;O:8:"stdClass":1:{s:1:"a";i:7;}i:0;i:5;i:1;r:3;}');
$try('dup object self', 'a:3:{i:0;O:8:"stdClass":1:{s:1:"a";i:7;}i:0;i:5;i:1;r:2;}');
$try('dup prop', 'O:8:"stdClass":3:{s:1:"a";a:1:{i:0;i:7;}s:1:"a";i:5;s:1:"b";r:3;}');
$try('dup prop R', 'O:8:"stdClass":3:{s:1:"a";a:1:{i:0;i:7;}s:1:"a";i:5;s:1:"b";R:3;}');
$try('dup prop slot', 'O:8:"stdClass":3:{s:1:"a";i:7;s:1:"a";i:5;s:1:"b";r:2;}');
$try('typed prop', 'O:1:"T":3:{s:1:"n";i:7;s:1:"n";i:5;s:1:"a";r:2;}');
foreach (['SplFileInfo', 'SplFileObject', 'SplTempFileObject', 'DirectoryIterator', 'GlobIterator', 'WeakMap', 'WeakReference', 'Closure', 'PDO', 'ReflectionClass'] as $c) {
    $try("class $c", 'O:' . strlen($c) . ":\"$c\":0:{}");
}
class MyInfo extends SplFileInfo {}
class MyIt extends IteratorIterator { public $z = 1; }
$try('sub info', 'O:6:"MyInfo":0:{}');
foreach ([fn () => new MyInfo('x'), fn () => new WeakMap, fn () => new MyIt(new ArrayIterator([1])), fn () => new LimitIterator(new ArrayIterator([1]), 0, 1), fn () => new RecursiveIteratorIterator(new RecursiveArrayIterator([1]))] as $f) {
    try { echo addcslashes(serialize($f()), "\0"), "\n"; } catch (Throwable $e) { echo get_class($e), ': ', $e->getMessage(), "\n"; }
}
// Private state of built-in classes: nothing of what the data says is used.
class Spy { function __call($n, $a) { echo "  called $n\n"; return false; } }
foreach (['IteratorIterator' => '__inner', 'CallbackFilterIterator' => '__callback', 'RecursiveIteratorIterator' => '__stack', 'AppendIterator' => '__list'] as $c => $p) {
    $o = @unserialize('O:' . strlen($c) . ":\"$c\":1:{s:" . (strlen("\0IteratorIterator\0$p") + strlen($c) - 16) . ":\"\0$c\0$p\";O:3:\"Spy\":0:{}}");
    try { @$o->rewind(); echo "$c rewound\n"; } catch (Throwable $e) { echo $c, ': ', $e instanceof Error ? 'Error' : 'other', "\n"; }
}
$o = @unserialize("O:11:\"ArrayObject\":4:{i:0;i:0;i:1;a:1:{i:0;i:7;}i:2;a:3:{s:7:\"storage\";i:1;s:23:\"\0ArrayObject\0__iterator\";s:1:\"T\";s:1:\"p\";i:1;}i:3;N;}");
echo get_class($o->getIterator()), ' ', count($o), ' ', $o->p, "\n";

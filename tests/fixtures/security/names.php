<?php
// Variable and class names that come from data.
$t = function (string $l, callable $f) { echo "$l: "; set_error_handler(function ($n, $m) { echo "[$m] "; return true; }); try { echo json_encode($f(), JSON_PARTIAL_OUTPUT_ON_ERROR), "\n"; } catch (Throwable $e) { echo get_class($e), ': ', $e->getMessage(), "\n"; } restore_error_handler(); };
$secret = 'global'; $GLOBALS['made'] = 1;
$t('marker', function () { $n = "\0GLOBALS\0secret"; return isset($$n) ? $$n : 'unset'; });
$t('marker write', function () { $n = "\0GLOBALS\0secret"; $$n = 'changed'; return $GLOBALS['secret']; });
$t('marker all', function () { $n = "\0GLOBALS\0"; return @$$n; });
$t('marker extract', function () { extract(["\0GLOBALS\0secret" => 'x']); return $GLOBALS['secret']; });
$t('globals', function () { $k = 'made'; $GLOBALS[$k] .= 'x'; $GLOBALS['arr']['a'][] = 5; $r = &$GLOBALS['made']; $r .= 'y'; unset($GLOBALS['secret']); return [$GLOBALS['made'], $GLOBALS['arr'], isset($GLOBALS['secret']), isset($GLOBALS['made']), $GLOBALS['none'] ?? 'd', array_key_exists('made', $GLOBALS), empty($GLOBALS['arr'])]; });
$t('globals ref', function () { $x = 1; $GLOBALS['alias'] = &$x; $x = 2; return $GLOBALS['alias']; });
$t('dyn', function () { $n = 'v'; $$n = 3; ${'w' . 1} = 4; [$$n, $o] = [7, 8]; foreach ([1, 2] as $$n); unset(${'w1'}); return [$v, $o, isset($w1)]; });
$t('this', function () { $n = 'this'; $$n = 1; });
spl_autoload_register(function ($n) { echo '<load ', addcslashes($n, "\0..\37"), '> '; });
foreach (['../../x', "a\0b", 'a/b', '', '\\Foo\\Bar', 'Foo', 'a b', 'Ñu', '\\', '9x', 'a:b'] as $n) {
    $t('class ' . json_encode($n), fn () => [class_exists($n), is_callable([$n, 'x']), is_a('x', $n, true), interface_exists($n)]);
}

<?php
// Named arguments that skip parameters of built-ins, through every way of calling them.
$t = function (string $l, callable $f) { echo "$l: "; set_error_handler(function ($n, $m) { echo "[$m] "; return true; }); try { echo json_encode($f(), JSON_PARTIAL_OUTPUT_ON_ERROR), "\n"; } catch (Throwable $e) { echo get_class($e), ': ', $e->getMessage(), "\n"; } restore_error_handler(); };
$t('html direct', fn () => htmlspecialchars('"\'<', double_encode: false));
$t('html array', fn () => call_user_func_array('htmlspecialchars', ['string' => '"\'<&amp;', 'double_encode' => false]));
$t('html spread', fn () => htmlspecialchars(...['string' => '"\'<&amp;', 'double_encode' => false]));
$t('html closure', fn () => (htmlspecialchars(...))(...['string' => '"\'<', 'double_encode' => false]));
$t('html fromCallable', fn () => Closure::fromCallable('htmlspecialchars')->__invoke(string: '"\'<', double_encode: false));
$t('required missing', fn () => call_user_func_array('htmlspecialchars', ['double_encode' => false]));
$t('required middle', fn () => str_replace(...['search' => 'a', 'subject' => 'aa']));
$t('explode', fn () => call_user_func_array('explode', ['separator' => ',', 'string' => 'a,b,c']));
$t('json', fn () => call_user_func_array('json_decode', ['json' => '{"a":{"b":1}}', 'flags' => JSON_OBJECT_AS_ARRAY]));
$t('in_array', fn () => in_array(...['haystack' => ['1'], 'needle' => 1, 'strict' => true]));
$t('undefined var', function () { return @call_user_func('strlen', $nope); });
$t('undefined spread', function () { return @call_user_func_array('var_export', [$nope, true]); });
$t('null given', fn () => call_user_func_array('json_encode', [null]));
$t('array_slice', fn () => array_slice(...['array' => [1, 2, 3], 'offset' => 1, 'preserve_keys' => true]));
$t('number_format', fn () => number_format(...['num' => 1234.5, 'thousands_separator' => '.']));
function u($a, $b = 'B', $c = 'C') { return [$a, $b, $c]; }
function v($a, ...$rest) { return [$a, $rest]; }
class M { function __call($n, $a) { return [$n, $a]; } static function s($x, $y = 2) { return [$x, $y]; } }
$t('user', fn () => call_user_func_array('u', ['c' => 3, 'a' => 1]));
$t('user mixed', fn () => call_user_func_array('u', [1, 'c' => 3]));
$t('user pos after named', fn () => call_user_func_array('u', ['a' => 1, 2]));
$t('user unknown', fn () => call_user_func_array('u', ['a' => 1, 'z' => 2]));
$t('variadic', fn () => call_user_func_array('v', ['a' => 1, 'z' => 2]));
$t('static', fn () => call_user_func_array(['M', 's'], ['y' => 1, 'x' => 9]));
$t('magic', fn () => call_user_func_array([new M, 'zz'], ['y' => 1, 5 => 9]));
$t('int keys', fn () => call_user_func_array('u', [5 => 1, 3 => 2]));
$t('builtin unknown', fn () => call_user_func_array('strlen', ['str' => 'x']));
$t('builtin twice', fn () => call_user_func_array('strlen', ['x', 'string' => 'y']));
$t('user twice', fn () => call_user_func_array('u', [1, 'a' => 2]));
$t('forward', fn () => forward_static_call_array('u', ['c' => 3, 'a' => 1]));
$t('closure', fn () => call_user_func_array(fn ($q, $w) => $q . $w, ['w' => 'b', 'q' => 'a']));
$t('spread twice', fn () => strlen(...['x', 'string' => 'y']));

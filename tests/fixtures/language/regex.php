<?php
foreach (['', 'abc', '/abc', '(a', '/a/k', "/a/\0", '\\a\\', '/(/', '/[/u'] as $p) { var_dump(preg_match($p, 'abc')); echo preg_last_error_msg(), "\n"; }
var_dump(preg_match('/(a)(b)?(c)?/', 'xa', $m), $m, preg_match('/(a)(b)?(c)?/', 'xa', $m, PREG_UNMATCHED_AS_NULL), $m);
var_dump(preg_match('/(?<y>\d+)-(?<z>x)?/', 'on 2024-', $m, PREG_OFFSET_CAPTURE), $m);
echo json_encode([preg_match_all('/(\w)(\d)?/', 'a1 b c3', $m), $m]), "\n";
echo json_encode([preg_match_all('/(?<l>\w)(\d)?/', 'a1 b c3', $m, PREG_SET_ORDER | PREG_UNMATCHED_AS_NULL), $m]), "\n";
echo json_encode([preg_match_all('/z/', 'abc', $m), $m, preg_match_all('/(z)/', 'abc', $m, PREG_SET_ORDER), $m]), "\n";
echo json_encode([preg_match('/a/', 'aba', $m, PREG_OFFSET_CAPTURE, 1), $m, preg_match('/^b/', 'ab', $m, 0, 1), preg_match('/b$/', 'ab', $m, 0, -1), preg_match('/a/', 'a', $m, 0, 5), preg_last_error()]), "\n";
echo preg_replace('/(\w+) (\w+)/', '$2 ${1}x \2 \\\\1 $9 $', 'hello world foo bar'), "|", preg_replace('/x*/', '-', 'abxc'), "|", preg_replace('/x*/u', '-', 'éx€'), "\n";
echo json_encode(preg_replace(['/a/', '/b/', '/c/'], ['b', 'c'], ['k' => 'abc', 'xyz'], -1, $n)), $n, "\n";
echo json_encode([preg_filter('/\d/', '#', ['a', 'b1', 'x' => '22']), preg_filter('/\d/', '#', 'a'), preg_replace('/a/', 'b', 'aaa', 2, $n), $n]), "\n";
echo preg_replace_callback('/\d+/', fn($m) => $m[0] * 2, 'a1 b22 c333', 2, $n), $n, "\n";
echo preg_replace_callback('/(a)|(b)/', fn($m) => json_encode($m), 'ab', flags: PREG_OFFSET_CAPTURE | PREG_UNMATCHED_AS_NULL), "\n";
echo preg_replace_callback_array(['/a+/' => fn($m) => strlen($m[0]), '/b/' => 'strtoupper_first'], 'aaab', -1, $n), $n, "\n";
function strtoupper_first($m) { return strtoupper($m[0]); }
try { preg_replace('/a/', ['b'], 'a'); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
try { preg_replace_callback_array(['/a/' => 'nope'], 'a'); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
try { preg_replace_callback('/a/', function () { throw new Exception('from callback'); }, 'a'); } catch (Exception $e) { echo $e->getMessage(), "\n"; }
foreach ([['//', 'abc'], ['//', 'abc', -1, 1], ['/[\s,]+/', 'a, b  c,d', 3], ['/(-)|(,)/', 'a-b,c', -1, 3], ['/ /', 'x y  z', -1, 4], ['/\d*/', 'ab12cd'], ['//u', 'aé€', -1, 1], ['/ /', ''], ['/,/', ',a,,b,', 2, 1]] as $a) echo json_encode(preg_split(...$a)), "\n";
echo preg_quote("Hello.World?[1+1=2]#/ a-b\0"), preg_quote('a/b', '/'), "\n";
print_r(preg_grep('/^\d+$/', ['1', 'a', 'k' => 33, 2.5])); print_r(preg_grep('/^\d+$/', ['1', 'a', 2.5], PREG_GREP_INVERT));
var_dump(preg_match('/./u', "\xff"), preg_last_error(), preg_last_error_msg(), preg_replace('/./u', '', "a\xff"), preg_match('/€/u', 'a€', $m, 0, 2), preg_last_error_msg());
ini_set('pcre.backtrack_limit', '500'); var_dump(preg_match('/(a+)+$/', str_repeat('a', 40) . '!'), preg_last_error_msg(), preg_match('/a/', 'a'), preg_last_error_msg());
var_dump(preg_match('/^\w+$/u', 'niño'), preg_match('/^\w+$/', "ni\xf1o"), preg_match("/a b # comment\n/x", 'ab'), preg_match('/(a)(?:b)/n', 'ab', $m), $m, preg_match('{a{2}}', 'aa'), preg_match('~a.b~s', "a\nb"), preg_match('/a$/D', "a\n"), preg_match('/(?J)(?<n>a)|(?<n>b)/', 'b', $m), $m);

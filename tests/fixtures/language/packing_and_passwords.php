<?php
foreach ([['A5a3H4h4', 'ab', 'cd', '1f2e', '1f2e'], ['nvNVJPqQ', 1, 2, 3, 4, 5, 6, 7, 8], ['c*', -1, 127, 5], ['dfEe', 1.5, -2.25, 3.0, 1e10], ['x2X', ], ['Ca@6C', 1, 'z', 2], ['Z4Z*', 'abcdef', 'xy']] as $p) {
    try { echo bin2hex(pack(...$p)), "\n"; } catch (ValueError $e) { echo $e->getMessage(), "\n"; }
}
print_r(unpack('nbig/vlittle/a3text/C2byte', "\x01\x02\x03\x04abc\x07\x08"));
print_r(unpack('N*', "\0\0\0\1\xff\xff\xff\xff"));
var_dump(@unpack('N', 'ab'));
print_r(sscanf('age: 25 name: Bob 1f', 'age: %d name: %s %x')); var_dump(sscanf('12 ab', '%d %[a-c]', $n, $t), $n, $t);
echo quoted_printable_encode("é=\t\nlong" . str_repeat('x', 80)), "\n", quoted_printable_decode("a=3Db=\nc"), "\n";
echo convert_uuencode("test\ntext text\r\n"), convert_uudecode(convert_uuencode('round trip')), "\n";
var_dump(ip2long('192.168.1.10'), long2ip(3232235786), ip2long('256.1.1.1'), bin2hex(inet_pton('::1')), inet_ntop(inet_pton('2001:db8::ff')));
var_dump(password_verify('rasmuslerdorf', '$2y$07$BCryptRequires22Chrcte/VlQH0piJtjXl.0t1XkA8pw9dMXTTOq'));
var_dump(password_verify('wrong', '$2y$07$BCryptRequires22Chrcte/VlQH0piJtjXl.0t1XkA8pw9dMXTTOq'));
$h = password_hash('pass', PASSWORD_BCRYPT, ['cost' => 4]); var_dump(strlen($h), substr($h, 0, 7), password_verify('pass', $h), password_needs_rehash($h, PASSWORD_BCRYPT, ['cost' => 5]));
print_r(password_get_info($h));

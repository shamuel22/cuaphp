<?php
function show(string $label, callable $f): void
{
    try {
        echo $label, ' ', json_encode($f(), JSON_INVALID_UTF8_SUBSTITUTE), "\n";
    } catch (Throwable $e) {
        echo $label, ' ', get_class($e), ': ', $e->getMessage(), "\n";
    }
}
$inputs = [
    FILTER_VALIDATE_INT => ['12', ' 12 ', '-7', '+7', '007', '0', '-0', '1.0', '1e3', '', 'x', '9223372036854775807', '9223372036854775808', '0x1f', '017', '0o17', true, null, 1.0, 1.5],
    FILTER_VALIDATE_BOOL => ['1', 'TRUE', 'on', 'yes', '0', 'false', 'off', 'no', '', 'maybe', null, false],
    FILTER_VALIDATE_FLOAT => ['1.5', '-1.5e3', '.5', '5.', '.', '1e', '1,000.5', '1,00.5', "1'000", 'NAN', 'INF', '1e999', '', '+3', '0x1'],
    FILTER_VALIDATE_IP => ['127.0.0.1', '10.0.0.1', '256.1.1.1', '1.2.3', '01.2.3.4', '::1', 'fe80::1', '2001:db8::1', 'fc00::1', '::ffff:1.2.3.4', '8.8.8.8', '2606:4700::1111', '100.64.0.1', '192.0.2.1', ':::', ''],
    FILTER_VALIDATE_EMAIL => ['a@b.co', 'a@localhost', 'a.b+c@d-e.org', '.a@b.co', 'a..b@c.co', 'a@b..co', 'a@-b.co', '"a b"@c.co', 'a@[127.0.0.1]', 'a b@c.co', 'a@b.c1', 'a@b.1c', "é@b.co", '@b.co', 'a@', str_repeat('a', 65) . '@b.co'],
    FILTER_VALIDATE_URL => ['http://a.b/c?d#e', 'https://user:pw@host:80/', 'http://a_b.c', 'http://-a.b', 'http://[::1]/x', 'ftp://x', 'mailto:a@b', 'file:///x', '//a.b', 'a.b', 'http://', 'http://a b', 'javascript:alert(1)', 'http://é.b', 'x://y'],
    FILTER_VALIDATE_DOMAIN => ['a.b', 'a_b', '', 'a..b', str_repeat('a', 64), 'a.b.', '-a.b', '1.2'],
    FILTER_VALIDATE_MAC => ['01-23-45-67-89-ab', '01:23:45:67:89:AB', '0123.4567.89ab', '01-23:45-67-89-ab', '01-23-45-67-89', 'xx-23-45-67-89-ab'],
];
$flags = [
    FILTER_VALIDATE_INT => [0, FILTER_FLAG_ALLOW_HEX | FILTER_FLAG_ALLOW_OCTAL],
    FILTER_VALIDATE_BOOL => [0, FILTER_NULL_ON_FAILURE],
    FILTER_VALIDATE_FLOAT => [0, FILTER_FLAG_ALLOW_THOUSAND],
    FILTER_VALIDATE_IP => [0, FILTER_FLAG_IPV4, FILTER_FLAG_IPV6, FILTER_FLAG_NO_PRIV_RANGE, FILTER_FLAG_NO_RES_RANGE, FILTER_FLAG_GLOBAL_RANGE],
    FILTER_VALIDATE_EMAIL => [0, FILTER_FLAG_EMAIL_UNICODE],
    FILTER_VALIDATE_URL => [0, FILTER_FLAG_PATH_REQUIRED, FILTER_FLAG_QUERY_REQUIRED],
    FILTER_VALIDATE_DOMAIN => [0, FILTER_FLAG_HOSTNAME],
    FILTER_VALIDATE_MAC => [0],
];
foreach ($inputs as $filter => $values) {
    foreach ($values as $value) {
        foreach ($flags[$filter] as $flag) {
            show("$filter $flag " . json_encode($value), fn () => filter_var($value, $filter, $flag));
        }
    }
}
echo filter_var("a&b<'\"é", FILTER_SANITIZE_FULL_SPECIAL_CHARS), "\n";
$dirty = "a<b>\"c'&`\x01\xe9 5,3.2e1 @[]\\/?%";
foreach ([514, 515, 516, 517, 518, 519, 520, 522, 523] as $filter) {
    foreach ([0, FILTER_FLAG_STRIP_LOW | FILTER_FLAG_STRIP_HIGH | FILTER_FLAG_STRIP_BACKTICK, FILTER_FLAG_ALLOW_FRACTION, FILTER_FLAG_ALLOW_THOUSAND | FILTER_FLAG_ALLOW_SCIENTIFIC, FILTER_FLAG_NO_ENCODE_QUOTES, FILTER_FLAG_ENCODE_LOW | FILTER_FLAG_ENCODE_HIGH | FILTER_FLAG_ENCODE_AMP] as $flag) {
        echo $filter, ' ', $flag, ' ', bin2hex(filter_var($dirty, $filter, $flag)), "\n";
    }
}
show('range', fn () => filter_var('7', FILTER_VALIDATE_INT, ['options' => ['min_range' => 8, 'default' => 9]]));
show('range ok', fn () => filter_var('8', FILTER_VALIDATE_INT, ['options' => ['min_range' => 8, 'max_range' => 8]]));
show('float range', fn () => filter_var('1.5', FILTER_VALIDATE_FLOAT, ['options' => ['max_range' => 1]]));
show('decimal', fn () => filter_var('1,5', FILTER_VALIDATE_FLOAT, ['options' => ['decimal' => ',']]));
show('regexp', fn () => filter_var('abc', FILTER_VALIDATE_REGEXP, ['options' => ['regexp' => '/^a/']]));
show('regexp', fn () => filter_var('abc', FILTER_VALIDATE_REGEXP));
show('callback', fn () => filter_var(['a', ['b']], FILTER_CALLBACK, ['options' => strtoupper(...)]));
show('array', fn () => filter_var(['1', 'x', ['3']], FILTER_VALIDATE_INT, FILTER_REQUIRE_ARRAY));
show('array refused', fn () => filter_var(['1'], FILTER_VALIDATE_INT));
show('scalar refused', fn () => filter_var('1', FILTER_VALIDATE_INT, FILTER_REQUIRE_ARRAY));
show('forced', fn () => filter_var('1', FILTER_VALIDATE_INT, FILTER_FORCE_ARRAY));
show('throws', fn () => filter_var('x', FILTER_VALIDATE_INT, FILTER_THROW_ON_FAILURE));
show('many', fn () => filter_var_array(['a' => '1', 'b' => 'x', 'c' => ['2']], ['a' => FILTER_VALIDATE_INT, 'b' => ['filter' => FILTER_VALIDATE_INT, 'flags' => FILTER_NULL_ON_FAILURE], 'c' => ['filter' => FILTER_VALIDATE_INT, 'flags' => FILTER_REQUIRE_ARRAY], 'd' => FILTER_DEFAULT]));
show('many', fn () => filter_var_array(['a' => '1'], ['a' => 257, 'd' => 257], false));

foreach (['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512', 'adler32', 'crc32', 'crc32b', 'SHA256', 'nope'] as $algo) {
    foreach (['', 'a', str_repeat('phpx', 100)] as $data) {
        show("hash $algo", fn () => hash($algo, $data));
        show("hmac $algo", fn () => hash_hmac($algo, $data, str_repeat('k', strlen($data) + 1)));
    }
}
show('pbkdf2', fn () => hash_pbkdf2('sha256', 'password', 'salt', 3, 70));
show('pbkdf2', fn () => bin2hex(hash_pbkdf2('sha1', 'password', 'salt', 2, 20, true)));
show('pbkdf2', fn () => hash_pbkdf2('md5', 'password', 'salt', 0));
show('hash_file', fn () => hash_file('md5', __DIR__ . '/values.php') === md5_file(__DIR__ . '/values.php'));
show('hash_equals', fn () => [hash_equals('a', 'a'), hash_equals('a', 'b'), hash_equals('a', 'aa')]);
show('hash_equals', fn () => hash_equals('1', 1));
show('digest', fn () => openssl_digest('a', 'sha256'));
show('digest', fn () => openssl_digest('a', 'nope'));
show('random', fn () => [strlen(random_bytes(5)), random_int(3, 3), strlen(openssl_random_pseudo_bytes(4, $strong)), $strong]);
show('random', fn () => random_bytes(0));
show('random', fn () => random_int(2, 1));
show('random', fn () => is_int(random_int(PHP_INT_MIN, PHP_INT_MAX)));

$text = str_repeat('compress me ', 50);
foreach (['gzcompress' => 'gzuncompress', 'gzdeflate' => 'gzinflate', 'gzencode' => 'gzdecode'] as $pack => $unpack) {
    $packed = $pack($text, 9);
    show($pack, fn () => [strlen($packed) < 60, $unpack($packed) === $text, zlib_decode($packed) === $text]);
    show("$unpack limit", fn () => [$unpack($packed, 600) === $text, $unpack($packed, 100)]);
    show("$unpack cut", fn () => $unpack(substr($packed, 0, -9)));
    show("$unpack garbage", fn () => $unpack('garbage'));
    show("$unpack negative", fn () => $unpack($packed, -1));
    show("$pack level", fn () => $pack('a', 10));
    show("$pack encoding", fn () => $pack('a', 1, 7));
}
show('mismatch', fn () => gzuncompress(gzencode('a')));
show('encode', fn () => gzinflate(zlib_encode('abc', ZLIB_ENCODING_RAW)));

foreach (['1', 'aZ', '', ' ', '!', "\t", 5, 65, -100, 300, null, 1.5, []] as $value) {
    foreach (['ctype_digit', 'ctype_alpha', 'ctype_space', 'ctype_print', 'ctype_punct', 'ctype_graph'] as $f) {
        show("$f " . json_encode($value), fn () => @$f($value));
    }
}
echo ctype_digit(5) ? 'y' : 'n';

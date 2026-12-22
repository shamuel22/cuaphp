<?php
// Recorded with a build of PHP 8.5.14 that has ext/mbstring.
function show(string $label, callable $f): void
{
    try {
        echo $label, ' ', json_encode($f(), JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE), "\n";
    } catch (Throwable $e) {
        echo $label, ' ', get_class($e), ': ', $e->getMessage(), "\n";
    }
}
$s = 'héllo wörld ÀÉ 日本語 😀 ΣΑΣ. ǆ ß ﬁn o\'neil';
$bad = "a\xffb\xe2\x82c";
foreach ([$s, $bad, ''] as $n => $text) {
    show("$n strlen", fn () => mb_strlen($text));
    show("$n width", fn () => mb_strwidth($text));
    foreach (range(0, 7) as $mode) {
        show("$n case $mode", fn () => mb_convert_case($text, $mode));
    }
    show("$n upper", fn () => [mb_strtoupper($text), mb_strtolower($text), mb_ucfirst($text), mb_lcfirst($text)]);
    show("$n split", fn () => mb_str_split($text, 7));
    show("$n check", fn () => [mb_check_encoding($text), mb_check_encoding($text, 'ASCII'), mb_check_encoding([$text => 1])]);
    show("$n scrub", fn () => mb_scrub($text));
    foreach ([[0, 3], [2, null], [-3, null], [-5, 2], [1, -2], [50, 1], [3, -90], [-90, 2]] as [$from, $length]) {
        show("$n substr $from " . json_encode($length), fn () => [mb_substr($text, $from, $length), bin2hex(mb_strcut($text, abs($from), $length))]);
    }
    foreach (['Windows-1252', 'latin1', 'ISO-8859-15', 'ASCII', 'UTF-16', 'UTF-16LE', 'UTF-32BE', '8bit', 'utf8'] as $encoding) {
        show("$n to $encoding", fn () => bin2hex($c = mb_convert_encoding($text, $encoding, 'UTF-8')) . ' ' . mb_convert_encoding($c, 'UTF-8', $encoding));
    }
}
foreach (['mb_strpos', 'mb_strrpos', 'mb_stripos', 'mb_strripos'] as $f) {
    foreach ([['ababab', 'ab'], ['ÉéÉé', 'é'], ['abc', ''], ['abc', 'x'], ['', ''], ['日本日本', '本']] as [$hay, $needle]) {
        foreach ([0, 1, 3, -1, -2, -4, 9, -9] as $offset) {
            show("$f $hay,$needle,$offset", fn () => $f($hay, $needle, $offset));
        }
    }
}
foreach (['mb_strstr', 'mb_strrchr', 'mb_stristr', 'mb_strrichr'] as $f) {
    show($f, fn () => [$f('aÉbéc', 'É'), $f('aÉbéc', 'É', true), $f('aÉbéc', 'é'), $f('abc', 'x'), $f('abc', '')]);
}
show('count', fn () => [mb_substr_count('ababab', 'ab'), mb_substr_count('ééé', 'éé')]);
show('count empty', fn () => mb_substr_count('a', ''));
show('trim', fn () => [mb_trim("\u{3000} é\u{a0}\n"), mb_ltrim('xxay', 'xy'), mb_rtrim('xxay', 'xy'), mb_trim('  '), mb_trim('')]);
foreach ([STR_PAD_LEFT, STR_PAD_RIGHT, STR_PAD_BOTH, 9] as $kind) {
    show("pad $kind", fn () => [mb_str_pad('é', 6, '日x', $kind), mb_str_pad('éé', 1, 'x', $kind)]);
}
show('pad empty', fn () => mb_str_pad('a', 5, ''));
foreach ([[0, 5, ''], [0, 5, '…'], [1, 4, '..'], [-3, 2, ''], [0, -2, ''], [9, 1, ''], [0, 50, 'x'], [0, 1, '...']] as [$from, $width, $marker]) {
    show("strimwidth $from $width $marker", fn () => mb_strimwidth('日本ab語', $from, $width, $marker));
}
show('ord', fn () => [mb_ord('é'), mb_ord('😀x'), mb_ord("\xff"), mb_ord("\xe9", 'latin1')]);
show('ord empty', fn () => mb_ord(''));
show('chr', fn () => [mb_chr(233), mb_chr(0x1f600), mb_chr(0xd800), mb_chr(-1), mb_chr(0x110000), mb_chr(233, 'ASCII')]);
show('detect', fn () => [mb_detect_encoding('abc'), mb_detect_encoding('é'), mb_detect_encoding("\xe9", ['UTF-8', 'ISO-8859-1']), mb_detect_encoding("\xe9", 'ASCII,UTF-8', true), mb_detect_encoding('é', 'UTF-8', true)]);
show('convert list', fn () => mb_convert_encoding(["\xe9" => ["\xe9", 1, null, true]], 'UTF-8', 'ISO-8859-1'));
show('from many', fn () => mb_convert_encoding("\xe9", 'UTF-8', ['ASCII', 'UTF-8', 'ISO-8859-1']));
show('from auto', fn () => mb_convert_encoding('é', 'ISO-8859-1', 'auto') === "\xe9");
foreach ([fn () => mb_strlen('a', 'bogus'), fn () => mb_convert_encoding('a', 'bogus'), fn () => mb_convert_encoding('a', 'UTF-8', 'bogus'), fn () => mb_convert_encoding('a', 'UTF-8', ['bogus']), fn () => mb_detect_encoding('a', 'bogus'), fn () => mb_detect_encoding('a', []), fn () => mb_str_split('a', 0), fn () => mb_convert_case('a', 99), fn () => mb_internal_encoding('bogus'), fn () => mb_substitute_character('bogus'), fn () => mb_substitute_character(0xd800)] as $n => $f) {
    show("error $n", $f);
}
show('settings', fn () => [mb_internal_encoding(), mb_substitute_character(), mb_detect_order(), mb_language()]);
foreach (['none', 'long', 'entity', 0x3f, 0x2a] as $character) {
    show("substitute $character", fn () => [mb_substitute_character($character), mb_convert_encoding('a日b', 'ASCII', 'UTF-8'), mb_substitute_character()]);
}
show('internal', fn () => [mb_internal_encoding('ISO-8859-1'), mb_strlen('é'), mb_internal_encoding()]);

<?php
set_error_handler(function ($level, $message) {
    echo "[$message]\n";
    return true;
});

// Tags that a browser would read differently from the function that let them pass.
foreach ([
    '<b <script>alert(1)</script>>x</b>',
    '<b title="><script>alert(1)</script>">x</b>',
    "<b '<img src=x onerror=alert(1)>'>x",
    '<b<script>alert(1)//',
    '<b/><a/><B class=x>y</B ><i>z</i>',
    '<!--<b>--><b><!-- > --><<!-- -->>',
    '<!doctype html><b><?php echo ")>" ?>t<?xml version="1.0"?>',
    ' <?xml version="1.0"?>a < b > c <0',
    "<b\n>\0x<\0b>",
] as $text) {
    var_dump(strip_tags($text, '<b>'), strip_tags($text, ['b', 'a']), strip_tags($text));
}

// Integers beyond 64 bits, which are the same as floats.
$numbers = [
    '9223372036854775807', '9223372036854775808', '9223372036854775809', '-9223372036854775809',
    '-9223372036854775810', '100000000000000000000', '100000000000000000001', '1e1000', '1e1001',
    '9223372036854775808.0', ' 9223372036854775808',
];
foreach ($numbers as $a) {
    foreach ($numbers as $b) {
        echo (int) ($a == $b), $a <=> $b, ' ';
    }
    echo "\n";
}
var_dump(in_array('100000000000000000000', ['100000000000000000001']));

parse_str(str_repeat('a[]=1&', 1001) . 'z=1', $vars);
var_dump(count($vars['a']), isset($vars['z']));

$file = fopen('php://memory', 'w+');
fwrite($file, "abc,def,ghi\n\"q1\nq2\",z\n");
foreach ([5, 0, 14] as $length) {
    rewind($file);
    while (($row = fgetcsv($file, $length, ',', '"', '')) !== false) {
        echo json_encode($row), "\n";
    }
}
ftruncate($file, 0);
rewind($file);
fwrite($file, "5\" pipe,x\nnext, \"a\"\"\nb\"\n\n");
rewind($file);
while (($row = fgetcsv($file, null, ',', '"', '')) !== false) {
    echo json_encode($row), "\n";
}
foreach ([0, 1, 2] as $format) {
    echo json_encode(str_word_count("Hello fri3nd, you're ok-ish - 'x' -", $format)), "\n";
}

foreach (['/*a/', '/(*UTF8)*a/', '/a(/', '/(?C)a/', '/|/', '/\Ga/', '/(*COMMIT)a/', '/(?R)?b/'] as $pattern) {
    $found = null;
    var_dump(preg_match_all($pattern, 'aab', $found), $found);
}

$text = 'abc';
$alias = &$text;
$alias[1] = 'X';
$text[5] = 'z';
$list = ['k' => 'hello'];
$copy = $list;
$copy['k'][0] = 'J';
echo json_encode([$text, $list, $copy]), "\n";
echo hash_pbkdf2('sha256', str_repeat('p', 200), 'salt', 50, 40), "\n";
echo hash_pbkdf2('sha512', str_repeat('p', 129), 'salt', 3), "\n";

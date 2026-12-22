<?php
class Money implements JsonSerializable
{
    public function __construct(private int $cents)
    {
    }
    public function jsonSerialize(): mixed
    {
        return ['cents' => $this->cents, 'half' => $this->cents > 1 ? new Money(intdiv($this->cents, 2)) : null];
    }
}
class Itself implements JsonSerializable
{
    public $a = 1;
    protected $b = 2;
    private $c = 3;
    public function jsonSerialize(): mixed
    {
        return $this;
    }
}
enum Suit: string
{
    case Hearts = 'h';
}
enum Bare
{
    case One;
}
function show(string $label, callable $f): void
{
    try {
        $r = $f();
        echo $label, ': ', var_export($r, true), ' | ', json_last_error(), ' ', json_last_error_msg(), "\n";
    } catch (Throwable $e) {
        echo $label, ': ', get_class($e), '(', $e->getCode(), '): ', $e->getMessage(), ' | ', json_last_error(), "\n";
    }
}
$loop = ['x' => 1];
$loop['me'] = &$loop;
$ring = new stdClass();
$ring->ring = $ring;
$cases = [
    'nested' => [[new Money(5)], 'k' => new Itself()],
    'enum' => [Suit::Hearts],
    'bare enum' => [Bare::One],
    'object' => new ArrayObject(['p' => 1, 3 => 2]),
    'floats' => [1.0, 0.1, 1e100, -0.0, 1.5e-9],
    'infinite' => [1, INF, 2],
    'bytes' => ['ok', "a\xffb"],
    'bad key' => ["\xff" => 1],
    'escapes' => "\"\\/<>&'\x08\f\n\r\t\x01\x7f é\u{2028}\u{1F600}",
    'numeric' => ['12', '1.5', '1e3', 'x', ' 7'],
    'empty' => [[], new stdClass(), '', null],
    'gaps' => [1 => 'a', 2 => 'b'],
    'array loop' => $loop,
    'object loop' => $ring,
    'closure' => [fn () => 1],
    'resource' => [STDIN],
];
$sets = [
    'plain' => 0,
    'pretty' => JSON_PRETTY_PRINT,
    'raw' => JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_PRESERVE_ZERO_FRACTION,
    'hex' => JSON_HEX_TAG | JSON_HEX_AMP | JSON_HEX_APOS | JSON_HEX_QUOT | JSON_FORCE_OBJECT | JSON_NUMERIC_CHECK,
    'partial' => JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_UNESCAPED_LINE_TERMINATORS | JSON_UNESCAPED_UNICODE,
    'ignore' => JSON_INVALID_UTF8_IGNORE,
    'substitute' => JSON_INVALID_UTF8_SUBSTITUTE,
    'throw' => JSON_THROW_ON_ERROR,
];
foreach ($cases as $name => $value) {
    foreach ($sets as $set => $flags) {
        show("$name, $set", fn () => json_encode($value, $flags));
    }
}
foreach ([0, 1, 2, 3] as $depth) {
    show("depth $depth", fn () => json_encode([[1]], 0, $depth));
    show("partial depth $depth", fn () => json_encode([[1]], JSON_PARTIAL_OUTPUT_ON_ERROR, $depth));
}
show('thrower', fn () => json_encode([new class implements JsonSerializable {
    public function jsonSerialize(): mixed
    {
        throw new DomainException('no');
    }
}]));
$documents = [
    '{"a":{"b":[1,2.5,"x"],"":true},"0":null}', '[]', '{}', ' [1 , 2 ] ', 'TRUE', 'nul', '', ' ', '-0', '-0.0', '-', '01', '1.', '1e', '1E+2',
    '9223372036854775807', '9223372036854775808', '-1234567890123456789012', '"\u00e9\ud83d\ude00\/"', '"\ud800"', '"\ud800x"', '"\udc00"', '"\u12"', '"\x"',
    "\"\xff\"", "\"a\nb\"", '"abc', '[1', '[1}', '{"a":1]', '{"a"}', '{a:1}', '[1,]', '{"a":1,}', '[,1]', '1 2', "\x01", "\xff", 'é', "'a'", '{"\u0000a":1}', '{"a":1,"b":2,"a":3}', '[[[1]]]', "\u{feff}1", '"tab	"',
];
foreach ($documents as $json) {
    show("$json", fn () => json_decode($json));
    show('  assoc', fn () => json_decode($json, true, 2, JSON_BIGINT_AS_STRING | JSON_INVALID_UTF8_SUBSTITUTE));
    show('  valid', fn () => json_validate($json));
}
show('ignore', fn () => json_decode("\"a\xffb\"", flags: JSON_INVALID_UTF8_IGNORE));
show('array flag', fn () => json_decode('{"a":1}', null, 512, JSON_OBJECT_AS_ARRAY));
show('object wins', fn () => json_decode('{"a":1}', false, 512, JSON_OBJECT_AS_ARRAY));
show('throws', fn () => json_decode('{', false, 512, JSON_THROW_ON_ERROR));
show('depth', fn () => json_decode('1', false, 0));
show('large depth', fn () => json_decode('1', false, PHP_INT_MAX));
show('flags', fn () => json_validate('1', 1, 5));

#![forbid(unsafe_code)]

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use cuaphp::cli::run_cli_with_host;
use cuaphp::host::BufferHost;
use cuaphp::vm::ExecutionBudget;
use cuaphp::{execute_source, source_from_bytes};

fn run_php(code: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    let source = source_from_bytes("h5_test.php", code.to_vec());
    let mut host = BufferHost::default();
    let outcome = execute_source(&source, &mut host, ExecutionBudget::default())
        .expect("expected execution to succeed");
    (outcome.exit_code, host.stdout, host.stderr)
}

#[test]
fn enums_match_nullsafe_coalesce_and_arrow_functions() {
    let code = br#"<?php
enum InvoiceStatus: string {
    case Draft = 'draft';
    case Issued = 'issued';
    case Void = 'void';

    public function label(): string {
        return match ($this) {
            self::Draft => 'DRAFT',
            self::Issued => 'ISSUED',
            self::Void => 'VOID',
        };
    }
}

$s = InvoiceStatus::from('issued');
echo $s->name, ':', $s->value, ':', $s->label(), "\n";
echo count(InvoiceStatus::cases()), "\n";
echo InvoiceStatus::tryFrom('missing') === null ? "null\n" : "nope\n";

try {
    InvoiceStatus::from('nope');
} catch (ValueError $e) {
    echo "caught_ve\n";
}

// Match strict comparison & UnhandledMatchError
$m = match (1) {
    '1' => 'str',
    1 => 'int',
};
echo $m, "\n";
try {
    $x = match (99) {
        1 => 'one',
    };
} catch (UnhandledMatchError $e) {
    echo "caught_match\n";
}

// Null coalescing without warning + nullsafe short-circuit
$side = 0;
function bump(&$s) { $s++; return 1; }
$obj = null;
$val = $obj?->compute(bump($side)) ?? $missingVar ?? 'fallback';
echo $val, ':', $side, "\n";

// Arrow function auto-capture with array_map & array_filter
$factor = 10;
$nums = [1, 2, 3, 4];
$mapped = array_map(fn(int $n): int => $n * $factor, $nums);
$filtered = array_filter($mapped, fn(int $n): bool => $n >= 20);
echo implode(',', array_values($filtered)), "\n";
"#;

    let (code_out, stdout, stderr) = run_php(code);
    assert_eq!(code_out, 0);
    assert!(
        stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        "Issued:issued:ISSUED\n3\nnull\ncaught_ve\nint\ncaught_match\nfallback:0\n20,30,40\n"
    );
}

#[test]
fn readonly_properties_constructor_promotion_and_union_types() {
    let code = br#"<?php
declare(strict_types=1);

readonly class Money {
    public function __construct(
        public int $cents,
        public string $currency = 'USD',
    ) {}

    public function format(int|string $prefix): string {
        return $prefix . ':' . $this->cents . ':' . $this->currency;
    }
}

$m = new Money(1250);
echo $m->format('INV'), '|', $m->format(42), "\n";

try {
    $m->cents = 999;
} catch (Error $e) {
    echo "readonly_blocked\n";
}

try {
    $m->format([]);
} catch (TypeError $e) {
    echo "union_blocked\n";
}
"#;

    let (code_out, stdout, stderr) = run_php(code);
    assert_eq!(code_out, 0);
    assert!(stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        "INV:1250:USD|42:1250:USD\nreadonly_blocked\nunion_blocked\n"
    );
}

#[test]
fn json_spl_and_streams_behave_accurately() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_file = std::env::temp_dir().join(format!("cuaphp_h5_stream_{uniq}.txt"));
    let path_str = tmp_file.to_string_lossy().into_owned();

    let code = format!(
        r#"<?php
$payload = [
    'items' => [1, 2, 3],
    'meta' => ['ok' => true, 'url' => 'https://example.com/a/b'],
];
$encoded = json_encode($payload, JSON_UNESCAPED_SLASHES);
echo $encoded, "\n";

$decodedAssoc = json_decode($encoded, true);
echo $decodedAssoc['items'][2], ':', ($decodedAssoc['meta']['ok'] ? 'yes' : 'no'), "\n";

$decodedObj = json_decode($encoded, false);
echo $decodedObj->meta->url, "\n";

try {{
    json_decode('{{invalid', true, 512, JSON_THROW_ON_ERROR);
}} catch (JsonException $e) {{
    echo "json_exc\n";
}}

// SPL data structures
$ao = new ArrayObject(['a' => 1]);
$ao->offsetSet('b', 2);
echo $ao->count(), ':', $ao->offsetGet('b'), "\n";

$q = new SplQueue();
$q->enqueue('first');
$q->enqueue('second');
echo $q->dequeue(), ',', $q->dequeue(), ',', ($q->isEmpty() ? 'empty' : 'no'), "\n";

$st = new SplStack();
$st->push('x');
$st->push('y');
echo $st->pop(), ',', $st->top(), "\n";

// Streams & file helpers
$f = fopen('{path_str}', 'w');
fwrite($f, "hello-stream");
fclose($f);

$r = fopen('{path_str}', 'r');
echo fread($r, 5), '|', stream_get_contents($r), "\n";
fclose($r);
unlink('{path_str}');
"#
    );

    let (code_out, stdout, stderr) = run_php(code.as_bytes());
    assert_eq!(code_out, 0);
    assert!(stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        "{\"items\":[1,2,3],\"meta\":{\"ok\":true,\"url\":\"https://example.com/a/b\"}}\n3:yes\nhttps://example.com/a/b\njson_exc\n2:2\nfirst,second,empty\ny,x\nhello|-stream\n"
    );
    assert!(!tmp_file.exists());
}

#[test]
fn reflection_attributes_di_container_and_cli_argv() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let script_path = std::env::temp_dir().join(format!("cuaphp_h5_di_cli_{uniq}.php"));
    let script = br#"<?php
#[Attribute]
class Route {
    public function __construct(public string $path) {}
}

class Clock {
    public function now(): string {
        return '2026-12-21';
    }
}

#[Route('/invoices')]
class InvoiceController {
    public function __construct(
        private readonly Clock $clock,
        private readonly string $prefix = 'INV',
    ) {}

    public function handle(string $id): string {
        return $this->prefix . '-' . $id . '@' . $this->clock->now();
    }
}

class Container {
    public function make(string $class) {
        $ref = new ReflectionClass($class);
        $ctor = $ref->getConstructor();
        if ($ctor === null) {
            return $ref->newInstance();
        }
        $args = [];
        foreach ($ctor->getParameters() as $param) {
            $type = $param->getType();
            if ($type !== null && !$type->isBuiltin()) {
                $args[] = $this->make($type->getName());
            } elseif ($param->isDefaultValueAvailable()) {
                $args[] = $param->getDefaultValue();
            }
        }
        return $ref->newInstanceArgs($args);
    }
}

$ref = new ReflectionClass(InvoiceController::class);
$routeAttr = $ref->getAttributes(Route::class)[0]->newInstance();
$container = new Container();
$ctrl = $container->make(InvoiceController::class);

$id = $argv[1] ?? '000';
echo json_encode([
    'argc' => $argc,
    'route' => $routeAttr->path,
    'result' => $ctrl->handle($id),
], JSON_UNESCAPED_SLASHES), "\n";
"#;
    fs::write(&script_path, script).expect("write script");

    let mut host = BufferHost::default();
    let exit_code = run_cli_with_host(
        [
            "-n",
            "-d",
            "display_errors=1",
            "-f",
            &script_path.to_string_lossy(),
            "--",
            "777",
        ],
        &mut host,
    );
    let _ = fs::remove_file(&script_path);

    assert_eq!(exit_code, 0);
    assert!(
        host.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&host.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&host.stdout),
        "{\"argc\":2,\"route\":\"/invoices\",\"result\":\"INV-777@2026-12-21\"}\n"
    );

    // Verify `-r` eval flag and `-v` / `-m`
    let mut eval_host = BufferHost::default();
    let rc = run_cli_with_host(["-r", "echo 6 * 7;"], &mut eval_host);
    assert_eq!(rc, 0);
    assert_eq!(eval_host.stdout, b"42");
}

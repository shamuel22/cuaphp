#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;

use cuaphp::host::BufferHost;
use cuaphp::vm::{ExecutionBudget, Vm};
use cuaphp::{compile, execute_source, source_from_bytes};

#[test]
fn object_identity_clone_inheritance_interfaces_traits_and_visibility() {
    let code = br#"<?php
interface Named {
    public function label(): string;
}
trait Tagged {
    public function tag(): string {
        return "[T]";
    }
}
class Base implements Named {
    use Tagged;
    public const KIND = "base";
    private int $secret = 7;
    protected int $value = 10;

    public function __construct(int $v) {
        $this->value = $v;
    }
    public function label(): string {
        return static::KIND . ":" . $this->value . ":" . $this->secret;
    }
    public static function who(): string {
        return static::KIND;
    }
}
class Child extends Base {
    public const KIND = "child";
    public function __clone() {
        $this->value += 100;
    }
    public function bumped(): int {
        return $this->value + 1;
    }
}

$a = new Child(5);
$b = $a;
$c = clone $a;
var_dump($a === $b, $a === $c, $a instanceof Named, $a instanceof Base, $a instanceof Child);
echo $a->tag(), $a->label(), "|", $c->bumped(), "|", Child::who(), "|";
// A private property of the parent does not exist for the child.
echo @$a->secret ?? "undefined", "\n";
try {
    echo (new Base(1))->secret;
} catch (Error $e) {
    echo $e->getMessage(), "\n";
}
"#;
    let src = source_from_bytes("oop.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(
        String::from_utf8(host.stdout).unwrap(),
        "bool(true)\nbool(false)\nbool(true)\nbool(true)\nbool(true)\n[T]child:5:7|106|child|undefined\nCannot access private property Base::$secret\n"
    );
}

#[test]
fn deterministic_destructor_cycle_gc_and_weak_reference() {
    let code = br#"<?php
class Node {
    public string $id;
    public $peer = null;
    public function __construct(string $id) {
        $this->id = $id;
    }
    public function __destruct() {
        echo "dtor:", $this->id, ";";
    }
}

$solo = new Node("solo");
$weak = WeakReference::create($solo);
echo ($weak->get() === $solo ? "alive;" : "dead;");
unset($solo);
echo ($weak->get() === null ? "gone;" : "still;");

$a = new Node("A");
$b = new Node("B");
$a->peer = $b;
$b->peer = $a;
unset($a, $b);
$collected = gc_collect_cycles();
echo "gc:", ($collected >= 2 ? "ok" : "zero"), "\n";
"#;
    let src = source_from_bytes("gc_weak.php", code.to_vec());
    let program = compile(&src).unwrap();
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    vm.execute(&program, &mut host).unwrap();
    let out = String::from_utf8(host.stdout).unwrap();
    assert!(out.starts_with("alive;dtor:solo;gone;"), "got: {out}");
    assert!(out.contains("dtor:A;"), "got: {out}");
    assert!(out.contains("dtor:B;"), "got: {out}");
    assert!(out.ends_with("gc:ok\n"), "got: {out}");
    assert_eq!(vm.heap().live_objects(), 0, "all cyclic objects reclaimed");
}

#[test]
fn generators_yield_send_foreach_and_finally_on_unset() {
    let code = br#"<?php
function seq() {
    try {
        yield "a" => 10;
        $got = yield "b" => 20;
        yield "c" => $got + 1;
    } finally {
        echo "closed;";
    }
}

$g = seq();
echo $g->key(), "=", $g->current(), ";";
unset($g);

$g2 = seq();
echo $g2->current(), ";";
$g2->next();
echo $g2->current(), ";";
echo $g2->send(99), ";";
$g2->next();
echo ($g2->valid() ? "v" : "done"), "\n";
"#;
    let src = source_from_bytes("gen.php", code.to_vec());
    let program = compile(&src).unwrap();
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    vm.execute(&program, &mut host).unwrap();
    assert_eq!(host.stdout, b"a=10;closed;10;20;100;closed;done\n");
    assert_eq!(vm.heap().live_generators(), 0);
}

#[test]
fn psr4_autoload_mini_library_runs_without_zend() {
    let base = std::env::temp_dir().join(format!("cuaphp_psr4_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join("src/Billing")).unwrap();
    fs::create_dir_all(base.join("vendor")).unwrap();

    fs::write(
        base.join("src/Billing/Money.php"),
        br#"<?php
namespace Acme\Billing;

class Money {
    public int $cents;
    public function __construct(int $cents) {
        $this->cents = $cents;
    }
    public function add(Money $other): Money {
        return new Money($this->cents + $other->cents);
    }
}
"#,
    )
    .unwrap();

    fs::write(
        base.join("src/Billing/Invoice.php"),
        br#"<?php
namespace Acme\Billing;

class Invoice {
    private Money $total;
    public function __construct(Money $initial) {
        $this->total = $initial;
    }
    public function addLine(Money $amount): void {
        $this->total = $this->total->add($amount);
    }
    public function totalCents(): int {
        return $this->total->cents;
    }
}
"#,
    )
    .unwrap();

    // PSR-4 autoloader mimicking Composer's ClassLoader map
    fs::write(
        base.join("vendor/autoload.php"),
        br#"<?php
spl_autoload_register(function (string $class) {
    $prefix = 'Acme\\';
    $baseDir = dirname(__DIR__) . '/src/';
    $len = strlen($prefix);
    if (strncmp($prefix, $class, $len) !== 0) {
        return;
    }
    $relative = substr($class, $len);
    $file = $baseDir . str_replace('\\', '/', $relative) . '.php';
    if (file_exists($file)) {
        require_once $file;
    }
});
"#,
    )
    .unwrap();

    let app_path: PathBuf = base.join("app.php");
    fs::write(
        &app_path,
        br#"<?php
declare(strict_types=1);
require_once __DIR__ . '/vendor/autoload.php';

use Acme\Billing\Invoice;
use Acme\Billing\Money;

$inv = new Invoice(new Money(12500));
$inv->addLine(new Money(12500));
echo "Total: {$inv->totalCents()}\n";
"#,
    )
    .unwrap();

    // Note: test simple variable interpolation + method call cleanly
    fs::write(
        &app_path,
        br#"<?php
declare(strict_types=1);
require_once __DIR__ . '/vendor/autoload.php';

use Acme\Billing\Invoice;
use Acme\Billing\Money;

$inv = new Invoice(new Money(12500));
$inv->addLine(new Money(12500));
$cents = $inv->totalCents();
echo "Total: {$cents}\n";
"#,
    )
    .unwrap();

    let mut host = BufferHost::default();
    let exit = cuaphp::cli::run_cli_with_host([app_path.to_string_lossy().into_owned()], &mut host);
    let _ = fs::remove_dir_all(&base);

    assert_eq!(exit, 0, "stderr: {}", String::from_utf8_lossy(&host.stderr));
    assert_eq!(host.stdout, b"Total: 25000\n");
    assert!(host.stderr.is_empty());
}

#[test]
fn inline_caches_and_property_slots_preserve_php_semantics() {
    let code = br#"<?php
namespace IcTest {
    interface Iface {}
    class ParentC implements Iface {
        private string $p = "parent";
        public int $v = 1;
        public ?ParentC $peer = null;
        public int $uninit;
        public readonly int $ro;
        public function __construct(int $ro = 10) { $this->ro = $ro; }
        public function getP(): string { return $this->p; }
        public function __get(string $k): mixed { return "magic:$k"; }
        public function __set(string $k, mixed $v): void { echo "set:$k=$v\n"; }
        public function __toString(): string { return "str"; }
    }
    class ChildC extends ParentC {
        private string $p = "child";
        public function getChildP(): string { return $this->p; }
    }

    // 1. Warm up prop_ic on declared slots, then unset() must invoke __get / __set.
    $o = new ParentC(42);
    for ($i = 0; $i < 4; $i++) {
        $o->v = $i;
        $r = $o->v;
    }
    echo "warm:$r\n";
    unset($o->v);
    echo "after_unset:", $o->v, "\n";
    $o->v = 99;

    // 2. Uninitialized typed property must throw Error, NOT invoke __get.
    try {
        $_ = $o->uninit;
        echo "BUG\n";
    } catch (\Error $e) {
        echo "uninit_threw\n";
    }

    // 3. Readonly property must not be bypassed by prop_ic.
    try {
        $o->ro = 7;
        echo "BUG\n";
    } catch (\Error $e) {
        echo "ro_threw\n";
    }

    // 4. Same property read call site in Closure::bind across two class scopes.
    $c = new ChildC();
    $reader = fn($x) => $x->p;
    $asParent = \Closure::bind($reader, null, ParentC::class);
    $asChild = \Closure::bind($reader, null, ChildC::class);
    for ($i = 0; $i < 3; $i++) {
        $a = $asParent($c);
        $b = $asChild($c);
    }
    echo "scopes:$a,$b\n";

    // 5. class_alias + instanceof + implicit Stringable.
    class_alias(Iface::class, __NAMESPACE__ . '\\IfaceAlias');
    for ($i = 0; $i < 3; $i++) {
        $m1 = $c instanceof IfaceAlias;
        $m2 = $c instanceof \Stringable;
    }
    echo "inst:", (int)$m1, ",", (int)$m2, "\n";

    // 6. Namespaced fallback call IC invalidated when namespaced function is declared later.
    function measure(string $s): int { return strlen($s); }
    echo "before_shadow:", measure("abc"), ",", measure("abcd"), "\n";
    eval('namespace IcTest; function strlen(string $s): int { return 999; }');
    echo "after_shadow:", measure("abc"), "\n";

    // 7. Cyclic objects using slotted properties must be collected by GC without leaking.
    $n1 = new ParentC();
    $n2 = new ParentC();
    $n1->peer = $n2;
    $n2->peer = $n1;
    unset($n1, $n2, $o, $c, $reader, $asParent, $asChild);
    gc_collect_cycles();
}
"#;
    let src = source_from_bytes("ic_slots.php", code.to_vec());
    let program = compile(&src).unwrap();
    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    let out = vm.execute(&program, &mut host).unwrap();
    assert_eq!(out.exit_code, 0);
    let expected = concat!(
        "warm:3\n",
        "after_unset:magic:v\n",
        "set:v=99\n",
        "uninit_threw\n",
        "ro_threw\n",
        "scopes:parent,child\n",
        "inst:1,1\n",
        "before_shadow:3,4\n",
        "after_shadow:999\n",
    );
    assert_eq!(String::from_utf8_lossy(&host.stdout), expected);
    assert_eq!(vm.heap().live_objects(), 0, "no leaked objects");
}

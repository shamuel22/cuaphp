<?php
declare(strict_types=1);
namespace App\Demo {
const LIMIT = 3; const DUPLE = LIMIT * 2;
function twice(int $n): int { return $n * 2; }
interface HasName { const PREFIX = 'n:'; function name(): string; }
abstract class Base implements HasName {
    protected static int $count = 0;
    public static function make(mixed ...$a): static { static::$count++; return new static(...$a); }
    public static function count(): int { return self::$count; }
    abstract function kind(): string;
    public function name(): string { return self::PREFIX . static::class . '/' . $this->kind(); }
}
trait Greets { private $greeting = 'hi'; function greet() { return $this->greeting . ' ' . $this->name() . ' ' . __TRAIT__ . ' ' . __CLASS__ . ' ' . __FUNCTION__ . ' ' . __METHOD__; } static function st() { static $n = 0; return ++$n; } }
trait Loud { function greet() { return 'LOUD'; } abstract function kind(): string; }
final class Item extends Base { use Greets, Loud { Greets::greet insteadof Loud; Loud::greet as protected shout; Greets::greet as public hello; }
    public function __construct(public readonly string $id = 'x', private ?int $qty = null) {}
    function kind(): string { return "item{$this->id}"; }
    function with(string $id): static { return clone($this, ['id' => $id]); }
    function both() { return $this->shout() . $this->hello(); }
}
enum Suit: string { case Hearts = 'H'; case Spades = 'S'; const Wild = self::Spades;
    public static function fromLabel(string $l): self { foreach (self::cases() as $c) if ($c->label() === $l) return $c; throw new \ValueError($l); }
    public function label(): string { return ucwords_($this->name); } public function color(): string { return match ($this) { self::Hearts => 'Red', self::Spades => 'Black' }; } }
function ucwords_(string $s): string { return $s; }
}
namespace {
use App\Demo\{Item, Suit, Base as B}; use function App\Demo\twice; use const App\Demo\DUPLE;
echo twice(DUPLE), ' ', namespace\strlen_('abc'), ' ', \strlen('abcd'), "\n";
function strlen_($s) { return "own$s"; }
$i = Item::make(id: 'A', qty: 4); echo $i->name(), "\n", $i->both(), "\n", B::count(), Item::st(), Item::st(), "\n";
try { $i->id = 'z'; } catch (Error $e) { echo get_class($e), ': ', $e->getMessage(), "\n"; }
$j = $i->with('B'); echo $j->id, $i->id, "\n";
echo Suit::from('H')->color(), Suit::tryFrom('Q')?->color() ?? 'none', Suit::Wild->label(), Suit::fromLabel('Hearts')->value, "\n";
try { Suit::from('Q'); } catch (ValueError $e) { echo $e->getMessage(), "\n"; }
if (1 > 2): echo 'no'; elseif (2 > 1): echo "alt\n"; else: echo 'no'; endif;
for ($k = 0, $m = 5; $k < $m; $k++, $m--): echo $k, $m, ' '; endfor; echo "\n";
foreach (['a' => 1, 'b' => 2] as $key => $v): echo "$key=$v "; endforeach; echo "\n";
while ($m-- > 0): if ($m === 1) continue; echo $m; endwhile; echo "\n";
switch (3): case 1: echo 'one'; break; case 3: echo 'three'; default: echo "+default\n"; endswitch;
$f = strtoupper_(...); echo $f('q'), "\n"; function strtoupper_($x) { return "<$x>"; }
$m = $i->kind(...); echo $m(), "\n"; $s = Item::count(...); echo $s(), "\n";
echo 'pipe' |> strrev_(...) |> (fn($x) => $x . '!'), "\n"; function strrev_($s) { $o = ''; for ($n = strlen($s); $n--;) $o .= $s[$n]; return $o; }
[$a, [, $b]] = [1, [2, 3]]; ['k' => $c] = ['k' => 4]; echo $a, $b, $c, "\n";
}

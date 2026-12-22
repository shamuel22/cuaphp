<?php
interface Shape { public function area(): int; }
abstract class Base implements Shape {
    public static int $made = 0;
    public function __construct(protected int $w) { self::$made++; }
    public function grow(int $by): static { $this->w += $by; return $this; }
}
final class Square extends Base { public function area(): int { return $this->w * $this->w; } }
final class Strip extends Base { public function area(): int { return $this->w; } }
$total = 0; $caught = 0;
for ($i = 0; $i < 100000; $i++) {
    $s = $i % 3 ? new Square($i % 50) : new Strip($i % 50);
    $total += $s->grow(1)->area();
    if ($i % 20 === 0) {
        try { throw new RuntimeException('n' . $i); } catch (LogicException | RuntimeException $e) { $caught++; }
    }
}
echo $total, ' ', $caught, ' ', Base::$made, "\n";

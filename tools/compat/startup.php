<?php
// Bootstrap and preload file of the optimization matrix (matrix.py). Leaves state of every kind
// that a snapshot copies, under names no test uses. It must not leave
// objects behind, and must free those it creates newest first: tests print object numbers, which
// would shift (in PHP too, with auto_prepend_file). That also excludes enums.
interface PhpxMatrixNamed { const NAME = 'matrix' . (1 + 1); }
abstract class PhpxMatrixBase implements PhpxMatrixNamed
{
    public static array $log = [];
    public static function next(): int { static $n = 0; return ++$n; }
}
final class PhpxMatrixItem extends PhpxMatrixBase
{
    public function __construct(public readonly array $data) { self::$log[] = self::next(); }
}
function phpx_matrix_calls(): int { static $n = 0; return ++$n; }

(function () {
    $cycle = [new PhpxMatrixItem([1, [2, M_PI]])];
    $cycle[] = &$cycle;
    phpx_matrix_calls();
    try {
        throw new LogicException(PhpxMatrixItem::NAME);
    } catch (Exception $e) {
        PhpxMatrixBase::$log[] = json_encode([$e->getMessage(), PhpxMatrixItem::next()]);
    }
    unset($e, $cycle[1], $cycle);
})();


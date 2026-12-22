<?php
// Array objects.
$a = new ArrayObject(['b' => 2, 'a' => 1, 5 => 'five']);
$a[] = 'next';
$a['list'] = [1, 2];
unset($a['b']);
var_dump(count($a), isset($a['a']), isset($a['zz']), $a['a'], $a);
foreach ($a as $k => $v) {
    echo $k, '=', json_encode($v), "\n";
}
$a->uksort(fn ($x, $y) => strcmp((string) $x, (string) $y));
print_r($a->getArrayCopy());
$p = new ArrayObject([], ArrayObject::ARRAY_AS_PROPS);
$p->name = 'props';
var_dump($p['name'], isset($p->name), isset($p->other), $p->count());
$old = $a->exchangeArray(['x' => 1]);
var_dump(count($old), $a->getArrayCopy(), $a->getIteratorClass());
class Bag extends ArrayObject
{
    public $extra = 'e';
    protected $hidden = 'h';
}
$bag = new Bag([3, 1, 2]);
$bag->asort();
print_r($bag);
echo serialize($bag), "\n";
var_dump(unserialize(serialize($bag)) == $bag);
class Plain
{
    public $one = 1;
    private $two = 2;
}
$o = new ArrayObject(new Plain());
$o['one'] = 3;
foreach ($o as $k => $v) {
    echo "$k=$v\n";
}

$i = new ArrayIterator(['x' => 1, 'y' => 2, 'z' => 3]);
$i->seek(2);
var_dump($i->key(), $i->current());
try {
    $i->seek(9);
} catch (OutOfBoundsException $e) {
    echo get_class($e), ': ', $e->getMessage(), "\n";
}
var_dump(iterator_to_array($i), $i->valid(), $i->current(), $i->key());

// Fixed arrays.
$f = new SplFixedArray(3);
$f[0] = 'zero';
$f[2] = 'two';
var_dump($f, $f->getSize(), isset($f[1]), isset($f[0]));
foreach ([3, -1, 'x', []] as $bad) {
    try {
        $f[$bad] = 1;
    } catch (Throwable $e) {
        echo get_class($e), ': ', $e->getMessage(), "\n";
    }
}
$f->setSize(4);
echo json_encode($f), "\n";
print_r(SplFixedArray::fromArray([3 => 'c', 1 => 'a'])->toArray());
print_r(SplFixedArray::fromArray([3 => 'c', 1 => 'a'], false)->toArray());

// Lists.
$l = new SplDoublyLinkedList();
foreach ([1, 2, 3, 4] as $n) {
    $l->push($n);
}
$l->unshift(0);
$l->add(2, 'mid');
$l->offsetUnset(1);
foreach ($l as $k => $v) {
    echo "$k=>$v ";
}
echo "\n";
$l->setIteratorMode(SplDoublyLinkedList::IT_MODE_LIFO);
foreach ($l as $k => $v) {
    echo "$k=>$v ";
}
echo "\n";
var_dump($l->top(), $l->bottom(), $l->pop(), $l->shift(), count($l), $l);
$s = new SplStack();
$s[] = 1;
$s->push(2);
$s->push(3);
foreach ($s as $k => $v) {
    echo "$k=>$v ";
}
echo $s->top(), $s->pop(), $s->count(), "\n";
var_dump($s);
$q = new SplQueue();
$q->enqueue('a');
$q->enqueue('b');
$q->setIteratorMode(SplQueue::IT_MODE_DELETE);
foreach ($q as $k => $v) {
    echo "$k=>$v ";
}
var_dump($q->isEmpty(), $q->getIteratorMode());
foreach ([fn () => $q->dequeue(), fn () => $q->pop(), fn () => $q->top(), fn () => $s->setIteratorMode(0), fn () => $s[7]] as $call) {
    try {
        $call();
    } catch (Exception $e) {
        echo get_class($e), ': ', $e->getMessage(), "\n";
    }
}
echo serialize($s), "\n";
print_r(iterator_to_array(unserialize(serialize($s))));

// Heaps.
$h = new SplMinHeap();
foreach ([5, 1, 4, 2, 3, 1] as $n) {
    $h->insert($n);
}
echo $h->top(), ' ', count($h), ': ';
foreach ($h as $n) {
    echo $n, ' ';
}
var_dump($h->isEmpty(), $h->valid());
$m = new SplMaxHeap();
$m->insert([1, 'x']);
$m->insert([3, 'y']);
$m->insert([2, 'z']);
echo json_encode($m->extract()), "\n";
var_dump($m);
$pq = new SplPriorityQueue();
$pq->insert('low', 1);
$pq->insert('high', 10);
$pq->insert('mid', 5);
$pq->setExtractFlags(SplPriorityQueue::EXTR_BOTH);
print_r($pq->extract());
$pq->setExtractFlags(SplPriorityQueue::EXTR_DATA);
echo $pq->extract(), $pq->count(), "\n";
class Broken extends SplMinHeap
{
    protected function compare($a, $b): int
    {
        throw new Exception('cannot compare');
    }
}
$b = new Broken();
$b->insert(1);
foreach ([1, 2] as $n) {
    try {
        $b->insert($n);
    } catch (Exception $e) {
        echo get_class($e), ': ', $e->getMessage(), "\n";
    }
}
var_dump($b->isCorrupted());

// Object storage.
$x = new Plain();
$y = new stdClass();
$set = new SplObjectStorage();
$set[$x] = 'data x';
$set->offsetSet($y);
var_dump(count($set), $set[$x], isset($set[$y]), $set->offsetExists(new stdClass()));
foreach ($set as $n => $object) {
    $set->setInfo("info $n");
    echo $n, ' ', $object::class, ' ', $set->getInfo(), "\n";
}
print_r($set);
$copy = clone $set;
$other = new SplObjectStorage();
$other[$y] = 1;
$copy->removeAll($other);
var_dump(count($copy), $copy->offsetExists($x), $set->count());
$back = unserialize(serialize($set));
var_dump(count($back));
try {
    $set[new stdClass()];
} catch (UnexpectedValueException $e) {
    echo $e->getMessage(), "\n";
}

// Weak maps.
$w = new WeakMap();
$k1 = new Plain();
$k2 = new Plain();
$w[$k1] = 'one';
$w[$k2] = ['two'];
var_dump(count($w), $w[$k1], isset($w[$k2]));
unset($k1);
var_dump(count($w));
foreach ($w as $k => $v) {
    var_dump($k === $k2, $v);
}
try {
    $w['no'] = 1;
} catch (TypeError $e) {
    echo $e->getMessage(), "\n";
}
$names = class_implements('SplObjectStorage');
ksort($names);
print_r($names);
var_dump($set instanceof Countable, new SplStack() instanceof SplDoublyLinkedList);

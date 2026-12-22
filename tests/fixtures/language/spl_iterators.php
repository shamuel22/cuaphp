<?php
function show(iterable $it): void
{
    foreach ($it as $k => $v) {
        echo is_scalar($k) ? $k : json_encode($k), '=>', is_scalar($v) ? $v : json_encode($v), ' ';
    }
    echo "\n";
}
function numbers(int $n): Generator
{
    for ($i = 1; $i <= $n; $i++) {
        yield $i;
    }
}
show(new IteratorIterator(new ArrayObject(['a' => 1, 'b' => 2])));
show(new LimitIterator(new ArrayIterator(range(1, 9)), 2, 3));
show(new LimitIterator(numbers(9), 2, 3));
show(new LimitIterator(new InfiniteIterator(new ArrayIterator([1, 2, 3])), 0, 7));
show(new CallbackFilterIterator(new ArrayIterator(range(1, 9)), fn ($v, $k) => $v % 3 === 0 || $k === 0));
class Odd extends FilterIterator
{
    public function accept(): bool
    {
        return $this->current() % 2 === 1;
    }
}
show(new Odd(new ArrayIterator(range(1, 9))));
$append = new AppendIterator();
$append->append(new ArrayIterator([1, 2]));
$append->append(new ArrayIterator([]));
$append->append(new ArrayIterator(['x' => 3]));
show($append);
var_dump($append->getIteratorIndex());
$g = numbers(4);
$g->next();
show(new NoRewindIterator($g));
show(new EmptyIterator());
try {
    (new EmptyIterator())->current();
} catch (BadMethodCallException $e) {
    echo $e->getMessage(), "\n";
}
$caching = new CachingIterator(new ArrayIterator(['a', 'b', 'c']));
foreach ($caching as $v) {
    echo $v, $caching->hasNext() ? ', ' : "\n";
}
$full = new CachingIterator(new ArrayIterator(['k' => 1, 'l' => 2]), CachingIterator::FULL_CACHE);
foreach ($full as $v);
var_dump($full->getCache(), count($full));

$multi = new MultipleIterator(MultipleIterator::MIT_KEYS_ASSOC);
$multi->attachIterator(new ArrayIterator([1, 2, 3]), 'n');
$multi->attachIterator(new ArrayIterator(['x', 'y']), 's');
show($multi);
$any = new MultipleIterator(MultipleIterator::MIT_NEED_ANY);
$any->attachIterator(new ArrayIterator([1, 2, 3]));
$any->attachIterator(new ArrayIterator(['x', 'y']));
show($any);

show(new RegexIterator(new ArrayIterator(['apple', 'bean', 'avocado']), '/^a/'));
show(new RegexIterator(new ArrayIterator(['a1b2', 'c', 'd4']), '/\d/', RegexIterator::GET_MATCH));
show(new RegexIterator(new ArrayIterator(['a,b', 'c', 'd,e,f']), '/,/', RegexIterator::SPLIT));
$replace = new RegexIterator(new ArrayIterator(['a1', 'b', 'c2']), '/\d/', RegexIterator::REPLACE);
$replace->replacement = '#';
show($replace);

$tree = ['a' => 1, 'b' => ['c' => 2, 'd' => ['e' => 3], 'empty' => []], 'f' => 4];
show(new RecursiveIteratorIterator(new RecursiveArrayIterator($tree)));
show(new RecursiveIteratorIterator(new RecursiveArrayIterator($tree), RecursiveIteratorIterator::SELF_FIRST));
show(new RecursiveIteratorIterator(new RecursiveArrayIterator($tree), RecursiveIteratorIterator::CHILD_FIRST));
foreach ([0, 1] as $depth) {
    foreach ([0, 1, 2] as $mode) {
        $limited = new RecursiveIteratorIterator(new RecursiveArrayIterator($tree), $mode);
        $limited->setMaxDepth($depth);
        show($limited);
    }
}
class Hooks extends RecursiveIteratorIterator
{
    public function beginIteration(): void
    {
        echo '<begin>';
    }
    public function endIteration(): void
    {
        echo '<end>';
    }
    public function beginChildren(): void
    {
        echo '<ul', $this->getDepth(), '>';
    }
    public function endChildren(): void
    {
        echo '</ul', $this->getDepth(), '>';
    }
    public function nextElement(): void
    {
        echo '*';
    }
}
foreach ([0, 1, 2] as $mode) {
    show(new Hooks(new RecursiveArrayIterator($tree), $mode));
}
foreach (new RecursiveTreeIterator(new RecursiveArrayIterator(['a' => 'x', 'b' => 'y', 'c' => 'z'])) as $k => $line) {
    echo "[$k] $line\n";
}
$words = new RecursiveArrayIterator(['test1', ['taste2', 'test3', 'x'], 'test4']);
$filter = new RecursiveCallbackFilterIterator($words, function ($current, $key, $it) {
    return $it->hasChildren() || str_starts_with($current, 'te');
});
show(new RecursiveIteratorIterator($filter));
show(new RecursiveIteratorIterator(new ParentIterator(new RecursiveArrayIterator($tree)), RecursiveIteratorIterator::SELF_FIRST));
var_dump(iterator_count(new LimitIterator(new ArrayIterator([1, 2, 3]), 1)));
foreach ([
    fn () => new LimitIterator(new ArrayIterator([]), -1),
    fn () => new RecursiveIteratorIterator(new ArrayIterator([])),
    fn () => (new LimitIterator(new ArrayIterator([1, 2, 3]), 1, 1))->seek(2),
    fn () => $caching->getCache(),
    fn () => (new RecursiveIteratorIterator(new RecursiveArrayIterator([])))->setMaxDepth(-5),
] as $call) {
    try {
        $call();
    } catch (Throwable $e) {
        echo get_class($e), ': ', $e->getMessage(), "\n";
    }
}
class Subject implements SplSubject
{
    private SplObjectStorage $observers;

    public function __construct()
    {
        $this->observers = new SplObjectStorage();
    }
    public function attach(SplObserver $observer): void
    {
        $this->observers->offsetSet($observer);
    }
    public function detach(SplObserver $observer): void
    {
        $this->observers->offsetUnset($observer);
    }
    public function notify(): void
    {
        foreach ($this->observers as $observer) {
            $observer->update($this);
        }
    }
}
$subject = new Subject();
$observer = new class implements SplObserver {
    public function update(SplSubject $subject): void
    {
        echo 'updated by ', $subject::class, "\n";
    }
};
$subject->attach($observer);
$subject->notify();
$subject->detach($observer);
$subject->notify();

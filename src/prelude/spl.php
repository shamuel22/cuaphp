<?php
// SPL. Members that PHP does not have are private and left out of dumps by `__debugInfo()`.

interface OuterIterator extends Iterator
{
    public function getInnerIterator(): ?Iterator;
}
interface RecursiveIterator extends Iterator
{
    public function hasChildren(): bool;
    public function getChildren(): ?RecursiveIterator;
}
interface SeekableIterator extends Iterator
{
    public function seek(int $offset): void;
}
interface SplObserver
{
    public function update(SplSubject $subject): void;
}
interface SplSubject
{
    public function attach(SplObserver $observer): void;
    public function detach(SplObserver $observer): void;
    public function notify(): void;
}

/** Restoring serialized members, whose names tell the class of private ones. */
trait __SplMembers
{
    private function __restore(array $members): void
    {
        foreach ($members as $name => $value) {
            $scope = static::class;
            if (is_string($name) && $name !== '' && $name[0] === "\0") {
                [, $class, $name] = explode("\0", $name, 3) + ['', '', ''];
                $scope = is_a($this, $class) ? $class : $scope;
            }
            // The state of the built-in class itself has been checked and set by now.
            if (strcasecmp($scope, self::class) === 0 && property_exists(self::class, $name)) {
                continue;
            }
            $set = function () use ($name, $value) {
                $this->$name = $value;
            };
            $set->bindTo($this, $scope)();
        }
    }
}

// --- Arrays as objects ---

class ArrayObject implements IteratorAggregate, ArrayAccess, Serializable, Countable
{
    use __SplMembers;

    const STD_PROP_LIST = 1;
    const ARRAY_AS_PROPS = 2;

    private $storage;
    private $__flags;
    private $__iterator;

    public function __construct(array|object $array = [], int $flags = 0, string $iteratorClass = ArrayIterator::class)
    {
        $this->__flags = $flags;
        $this->setIteratorClass($iteratorClass);
        $this->storage = self::__source($array, '__construct');
    }
    private static function __source(array|object $array, string $method): array|object
    {
        if ($array instanceof ArrayObject || $array instanceof ArrayIterator) {
            return $array->getArrayCopy();
        }
        if (is_object($array)) {
            trigger_error("ArrayObject::$method(): Using an object as a backing array for ArrayObject is deprecated, as it allows violating class constraints and invariants", E_DEPRECATED);
        }
        return $array;
    }
    public function offsetExists(mixed $key): bool
    {
        return is_object($this->storage) ? property_exists($this->storage, $key) : array_key_exists($key, $this->storage);
    }
    public function offsetGet(mixed $key): mixed
    {
        return is_object($this->storage) ? $this->storage->$key : $this->storage[$key];
    }
    public function offsetSet(mixed $key, mixed $value): void
    {
        if ($key === null) {
            $this->append($value);
        } elseif (is_object($this->storage)) {
            $this->storage->$key = $value;
        } else {
            $this->storage[$key] = $value;
        }
    }
    public function append(mixed $value): void
    {
        if (is_object($this->storage)) {
            throw new Error('Cannot append properties to objects, use ' . static::class . '::offsetSet() instead');
        }
        $this->storage[] = $value;
    }
    public function offsetUnset(mixed $key): void
    {
        if (is_object($this->storage)) {
            unset($this->storage->$key);
        } else {
            unset($this->storage[$key]);
        }
    }
    public function getArrayCopy(): array
    {
        return is_object($this->storage) ? get_object_vars($this->storage) : $this->storage;
    }
    public function count(): int
    {
        return count($this->getArrayCopy());
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setFlags(int $flags): void
    {
        $this->__flags = $flags;
    }
    private function __order(string $function, array $args): bool
    {
        $array = $this->getArrayCopy();
        $function($array, ...$args);
        if (is_object($this->storage)) {
            foreach ($array as $key => $value) {
                unset($this->storage->$key);
                $this->storage->$key = $value;
            }
        } else {
            $this->storage = $array;
        }
        return true;
    }
    public function asort(int $flags = SORT_REGULAR): bool
    {
        return $this->__order('asort', [$flags]);
    }
    public function ksort(int $flags = SORT_REGULAR): bool
    {
        return $this->__order('ksort', [$flags]);
    }
    public function uasort(callable $callback): bool
    {
        return $this->__order('uasort', [$callback]);
    }
    public function uksort(callable $callback): bool
    {
        return $this->__order('uksort', [$callback]);
    }
    public function natsort(): bool
    {
        return $this->__order('natsort', []);
    }
    public function natcasesort(): bool
    {
        return $this->__order('natcasesort', []);
    }
    public function exchangeArray(array|object $array): array
    {
        $old = $this->getArrayCopy();
        $this->storage = self::__source($array, 'exchangeArray');
        return $old;
    }
    public function setIteratorClass(string $iteratorClass): void
    {
        if (!is_a($iteratorClass, ArrayIterator::class, true)) {
            throw new TypeError(__METHOD__ . '(): Argument #1 ($iteratorClass) must be a class name derived from ArrayIterator, ' . $iteratorClass . ' given');
        }
        $this->__iterator = $iteratorClass;
    }
    public function getIteratorClass(): string
    {
        return $this->__iterator;
    }
    public function getIterator(): Iterator
    {
        return new $this->__iterator($this->getArrayCopy());
    }
    public function __get($name)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            return $this->offsetGet($name);
        }
        trigger_error('Undefined property: ' . static::class . '::$' . $name, E_WARNING);
    }
    public function __set($name, $value)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            $this->offsetSet($name, $value);
        } else {
            $this->$name = $value;
        }
    }
    public function __isset($name)
    {
        return $this->__flags & self::ARRAY_AS_PROPS && $this->offsetExists($name);
    }
    public function __unset($name)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            $this->offsetUnset($name);
        }
    }
    private function __members(): array
    {
        $members = get_mangled_object_vars($this);
        unset($members["\0ArrayObject\0storage"], $members["\0ArrayObject\0__flags"], $members["\0ArrayObject\0__iterator"]);
        return $members;
    }
    public function serialize(): string
    {
        return 'x:i:' . $this->__flags . ';' . serialize($this->storage) . ';m:' . serialize($this->__members());
    }
    public function unserialize(string $data): void
    {
        throw new UnexpectedValueException('Error at offset 0 of ' . strlen($data) . ' bytes');
    }
    public function __serialize(): array
    {
        return [$this->__flags, $this->storage, $this->__members(), $this->__iterator === ArrayIterator::class ? null : $this->__iterator];
    }
    public function __unserialize(array $data): void
    {
        if (!isset($data[0], $data[1], $data[2]) || !is_int($data[0]) || !is_array($data[2]) || !(is_array($data[1]) || is_object($data[1]))) {
            throw new UnexpectedValueException('Incomplete or ill-typed serialization data');
        }
        $this->__flags = $data[0];
        $this->storage = $data[1];
        $this->setIteratorClass($data[3] ?? ArrayIterator::class);
        $this->__restore($data[2]);
    }
    public function __debugInfo(): array
    {
        return $this->__members() + ["\0ArrayObject\0storage" => $this->storage];
    }
}

class ArrayIterator implements SeekableIterator, ArrayAccess, Serializable, Countable
{
    use __SplMembers;

    const STD_PROP_LIST = 1;
    const ARRAY_AS_PROPS = 2;

    private $storage;
    private $__flags;

    public function __construct(array|object $array = [], int $flags = 0)
    {
        $this->__flags = $flags;
        if ($array instanceof ArrayObject || $array instanceof ArrayIterator) {
            $array = $array->getArrayCopy();
        }
        if (is_object($array)) {
            trigger_error('ArrayIterator::__construct(): Using an object as a backing array for ArrayIterator is deprecated, as it allows violating class constraints and invariants', E_DEPRECATED);
            $array = get_object_vars($array);
        }
        $this->storage = $array;
        reset($this->storage);
    }
    public function offsetExists(mixed $key): bool
    {
        return array_key_exists($key, $this->storage);
    }
    public function offsetGet(mixed $key): mixed
    {
        return $this->storage[$key];
    }
    public function offsetSet(mixed $key, mixed $value): void
    {
        if ($key === null) {
            $this->storage[] = $value;
        } else {
            $this->storage[$key] = $value;
        }
    }
    public function offsetUnset(mixed $key): void
    {
        if (key($this->storage) === $key) {
            next($this->storage);
        }
        unset($this->storage[$key]);
    }
    public function append(mixed $value): void
    {
        $this->storage[] = $value;
    }
    public function getArrayCopy(): array
    {
        return $this->storage;
    }
    public function count(): int
    {
        return count($this->storage);
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setFlags(int $flags): void
    {
        $this->__flags = $flags;
    }
    public function asort(int $flags = SORT_REGULAR): bool
    {
        return asort($this->storage, $flags);
    }
    public function ksort(int $flags = SORT_REGULAR): bool
    {
        return ksort($this->storage, $flags);
    }
    public function uasort(callable $callback): bool
    {
        return uasort($this->storage, $callback);
    }
    public function uksort(callable $callback): bool
    {
        return uksort($this->storage, $callback);
    }
    public function natsort(): bool
    {
        return natsort($this->storage);
    }
    public function natcasesort(): bool
    {
        return natcasesort($this->storage);
    }
    public function rewind(): void
    {
        reset($this->storage);
    }
    public function current(): mixed
    {
        return key($this->storage) === null ? null : current($this->storage);
    }
    public function key(): string|int|null
    {
        return key($this->storage);
    }
    public function next(): void
    {
        next($this->storage);
    }
    public function valid(): bool
    {
        return key($this->storage) !== null;
    }
    public function seek(int $offset): void
    {
        if ($offset < 0 || $offset >= count($this->storage)) {
            throw new OutOfBoundsException("Seek position $offset is out of range");
        }
        reset($this->storage);
        while ($offset-- > 0) {
            next($this->storage);
        }
    }
    public function __get($name)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            return $this->offsetGet($name);
        }
        trigger_error('Undefined property: ' . static::class . '::$' . $name, E_WARNING);
    }
    public function __set($name, $value)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            $this->offsetSet($name, $value);
        } else {
            $this->$name = $value;
        }
    }
    public function __isset($name)
    {
        return $this->__flags & self::ARRAY_AS_PROPS && $this->offsetExists($name);
    }
    public function __unset($name)
    {
        if ($this->__flags & self::ARRAY_AS_PROPS) {
            $this->offsetUnset($name);
        }
    }
    private function __members(): array
    {
        $members = get_mangled_object_vars($this);
        unset($members["\0ArrayIterator\0storage"], $members["\0ArrayIterator\0__flags"]);
        return $members;
    }
    public function serialize(): string
    {
        return 'x:i:' . $this->__flags . ';' . serialize($this->storage) . ';m:' . serialize($this->__members());
    }
    public function unserialize(string $data): void
    {
        throw new UnexpectedValueException('Error at offset 0 of ' . strlen($data) . ' bytes');
    }
    public function __serialize(): array
    {
        return [$this->__flags, $this->storage, $this->__members()];
    }
    public function __unserialize(array $data): void
    {
        if (!isset($data[0], $data[1], $data[2]) || !is_int($data[0]) || !is_array($data[1]) || !is_array($data[2])) {
            throw new UnexpectedValueException('Incomplete or ill-typed serialization data');
        }
        [$this->__flags, $this->storage] = $data;
        $this->__restore($data[2]);
    }
    public function __debugInfo(): array
    {
        return $this->__members() + ["\0ArrayIterator\0storage" => $this->storage];
    }
}

class RecursiveArrayIterator extends ArrayIterator implements RecursiveIterator
{
    const CHILD_ARRAYS_ONLY = 4;

    public function hasChildren(): bool
    {
        $current = $this->current();
        return is_array($current) || is_object($current) && !($this->getFlags() & self::CHILD_ARRAYS_ONLY);
    }
    public function getChildren(): ?RecursiveArrayIterator
    {
        $current = $this->current();
        return $current instanceof static ? $current : new static($current, $this->getFlags());
    }
}

class SplFixedArray implements IteratorAggregate, ArrayAccess, Countable, JsonSerializable
{
    private $__items = [];

    public function __construct(int $size = 0)
    {
        if ($size < 0) {
            throw new ValueError('SplFixedArray::__construct(): Argument #1 ($size) must be greater than or equal to 0');
        }
        $this->__items = $size > 0 ? array_fill(0, $size, null) : [];
    }
    public function __wakeup(): void
    {
    }
    public function __serialize(): array
    {
        return $this->__items;
    }
    public function __unserialize(array $data): void
    {
        $this->__items = array_values($data);
    }
    public function count(): int
    {
        return count($this->__items);
    }
    public function toArray(): array
    {
        return $this->__items;
    }
    public static function fromArray(array $array, bool $preserveKeys = true): SplFixedArray
    {
        $size = count($array);
        if ($preserveKeys && $array) {
            foreach ($array as $key => $_) {
                if (!is_int($key) || $key < 0) {
                    throw new ValueError('array must contain only positive integer keys');
                }
            }
            $size = max(array_keys($array)) + 1;
        }
        $new = new SplFixedArray($size);
        $i = 0;
        foreach ($array as $key => $value) {
            $new->__items[$preserveKeys ? $key : $i++] = $value;
        }
        return $new;
    }
    public function getSize(): int
    {
        return count($this->__items);
    }
    public function setSize(int $size): bool
    {
        if ($size < 0) {
            throw new ValueError('SplFixedArray::setSize(): Argument #1 ($size) must be greater than or equal to 0');
        }
        $this->__items = $size < count($this->__items) ? array_slice($this->__items, 0, $size) : array_pad($this->__items, $size, null);
        return true;
    }
    private function __index($index): int
    {
        if (is_string($index) && !is_numeric($index)) {
            throw new TypeError('Cannot access offset of type string on SplFixedArray');
        }
        if (is_array($index) || is_object($index)) {
            throw new TypeError('Cannot access offset of type ' . get_debug_type($index) . ' on SplFixedArray');
        }
        $index = (int) $index;
        if ($index < 0 || $index >= count($this->__items)) {
            throw new OutOfBoundsException('Index invalid or out of range');
        }
        return $index;
    }
    public function offsetExists($index): bool
    {
        return is_numeric($index) && isset($this->__items[(int) $index]);
    }
    public function offsetGet($index): mixed
    {
        return $this->__items[$this->__index($index)];
    }
    public function offsetSet($index, mixed $value): void
    {
        if ($index === null) {
            throw new Error('[] operator not supported for SplFixedArray');
        }
        $this->__items[$this->__index($index)] = $value;
    }
    public function offsetUnset($index): void
    {
        $this->__items[$this->__index($index)] = null;
    }
    public function getIterator(): Iterator
    {
        return new ArrayIterator($this->__items);
    }
    public function jsonSerialize(): array
    {
        return $this->__items;
    }
    public function __debugInfo(): array
    {
        return $this->__items;
    }
}

// --- Lists and heaps ---

class SplDoublyLinkedList implements Iterator, Countable, ArrayAccess, Serializable
{
    use __SplMembers;

    const IT_MODE_LIFO = 2;
    const IT_MODE_FIFO = 0;
    const IT_MODE_DELETE = 1;
    const IT_MODE_KEEP = 0;

    /** Null until first used: a queue and a stack start with other modes than a list. */
    private $flags = null;
    /** Element `n` has the key `$__first + n`. */
    private $dllist = [];
    private $__first = 0;
    private $__at = 0;

    private function __mode(): int
    {
        return $this->flags ??= $this instanceof SplStack ? 6 : ($this instanceof SplQueue ? 4 : 0);
    }
    private function __index($index, string $method): int
    {
        if (!is_numeric($index)) {
            throw new TypeError("SplDoublyLinkedList::$method(): Argument #1 (\$index) must be of type int, " . get_debug_type($index) . ' given');
        }
        $index = (int) $index;
        $count = count($this->dllist);
        if ($index < 0 || $index >= $count) {
            throw new OutOfRangeException("SplDoublyLinkedList::$method(): Argument #1 (\$index) is out of range");
        }
        return $this->__first + ($this->__mode() & self::IT_MODE_LIFO ? $count - 1 - $index : $index);
    }
    public function add(int $index, mixed $value): void
    {
        if ($index === count($this->dllist)) {
            $this->push($value);
            return;
        }
        if ($index < 0 || $index > count($this->dllist)) {
            throw new OutOfRangeException('SplDoublyLinkedList::add(): Argument #1 ($index) is out of range');
        }
        $at = $this->__index($index, 'add') - $this->__first;
        $list = array_values($this->dllist);
        array_splice($list, $at, 0, [$value]);
        $this->dllist = $list;
        $this->__first = 0;
    }
    public function pop(): mixed
    {
        if (!$this->dllist) {
            throw new RuntimeException("Can't pop from an empty datastructure");
        }
        $key = $this->__first + count($this->dllist) - 1;
        $value = $this->dllist[$key];
        unset($this->dllist[$key]);
        return $value;
    }
    public function shift(): mixed
    {
        if (!$this->dllist) {
            throw new RuntimeException("Can't shift from an empty datastructure");
        }
        $value = $this->dllist[$this->__first];
        unset($this->dllist[$this->__first++]);
        return $value;
    }
    public function push(mixed $value): void
    {
        $this->dllist[$this->__first + count($this->dllist)] = $value;
    }
    public function unshift(mixed $value): void
    {
        $this->dllist = [$value, ...$this->dllist];
        $this->__first = 0;
    }
    public function top(): mixed
    {
        if (!$this->dllist) {
            throw new RuntimeException("Can't peek at an empty datastructure");
        }
        return $this->dllist[$this->__first + count($this->dllist) - 1];
    }
    public function bottom(): mixed
    {
        if (!$this->dllist) {
            throw new RuntimeException("Can't peek at an empty datastructure");
        }
        return $this->dllist[$this->__first];
    }
    public function count(): int
    {
        return count($this->dllist);
    }
    public function isEmpty(): bool
    {
        return !$this->dllist;
    }
    public function setIteratorMode(int $mode): int
    {
        if ($this->__mode() & 4 && ($this->__mode() ^ $mode) & self::IT_MODE_LIFO) {
            throw new RuntimeException('Iterators\' LIFO/FIFO modes for SplStack/SplQueue objects are frozen');
        }
        return $this->flags = $mode & 3 | $this->__mode() & 4;
    }
    public function getIteratorMode(): int
    {
        return $this->__mode();
    }
    public function offsetExists($index): bool
    {
        return is_numeric($index) && $index >= 0 && $index < count($this->dllist);
    }
    public function offsetGet($index): mixed
    {
        return $this->dllist[$this->__index($index, 'offsetGet')];
    }
    public function offsetSet($index, mixed $value): void
    {
        if ($index === null) {
            $this->push($value);
        } else {
            $this->dllist[$this->__index($index, 'offsetSet')] = $value;
        }
    }
    public function offsetUnset($index): void
    {
        $list = $this->dllist;
        unset($list[$this->__index($index, 'offsetUnset')]);
        $this->dllist = array_values($list);
        $this->__first = 0;
    }
    public function rewind(): void
    {
        $this->__at = $this->__mode() & self::IT_MODE_LIFO ? count($this->dllist) - 1 : 0;
    }
    public function current(): mixed
    {
        return $this->dllist[$this->__first + $this->__at] ?? null;
    }
    public function key(): int
    {
        return $this->__at;
    }
    public function prev(): void
    {
        $this->__at += $this->__mode() & self::IT_MODE_LIFO ? 1 : -1;
    }
    public function next(): void
    {
        if ($this->__mode() & self::IT_MODE_DELETE) {
            if ($this->dllist) {
                $this->__mode() & self::IT_MODE_LIFO ? $this->pop() : $this->shift();
            }
            if ($this->__mode() & self::IT_MODE_LIFO) {
                $this->__at = count($this->dllist) - 1;
            }
        } else {
            $this->__at += $this->__mode() & self::IT_MODE_LIFO ? -1 : 1;
        }
    }
    public function valid(): bool
    {
        return $this->__at >= 0 && $this->__at < count($this->dllist);
    }
    private function __members(): array
    {
        $members = get_mangled_object_vars($this);
        foreach (['flags', 'dllist', '__first', '__at'] as $name) {
            unset($members["\0SplDoublyLinkedList\0$name"]);
        }
        return $members;
    }
    public function serialize(): string
    {
        $out = 'i:' . $this->__mode() . ';';
        foreach ($this->dllist as $value) {
            $out .= ':' . serialize($value);
        }
        return $out;
    }
    public function unserialize(string $data): void
    {
        throw new UnexpectedValueException('Error at offset 0 of ' . strlen($data) . ' bytes');
    }
    public function __serialize(): array
    {
        return [$this->__mode(), array_values($this->dllist), $this->__members()];
    }
    public function __unserialize(array $data): void
    {
        if (!is_int($data[0] ?? null) || !is_array($data[1] ?? null) || !is_array($data[2] ?? null)) {
            throw new UnexpectedValueException('Incomplete or ill-typed serialization data');
        }
        $this->flags = $data[0];
        $this->dllist = array_values($data[1]);
        $this->__first = 0;
        $this->__restore($data[2]);
    }
    public function __debugInfo(): array
    {
        return $this->__members() + [
            "\0SplDoublyLinkedList\0flags" => $this->__mode(),
            "\0SplDoublyLinkedList\0dllist" => array_values($this->dllist),
        ];
    }
}

class SplQueue extends SplDoublyLinkedList
{
    public function enqueue(mixed $value): void
    {
        $this->push($value);
    }
    public function dequeue(): mixed
    {
        return $this->shift();
    }
}

class SplStack extends SplDoublyLinkedList
{
}

abstract class SplHeap implements Iterator, Countable
{
    use __SplMembers;

    private $flags = 0;
    private $isCorrupted = false;
    private $heap = [];

    abstract protected function compare(mixed $value1, mixed $value2): int;

    private function __check(): void
    {
        if ($this->isCorrupted) {
            throw new RuntimeException('Heap is corrupted, heap properties are no longer ensured.');
        }
    }
    public function insert(mixed $value)
    {
        $this->__check();
        $i = count($this->heap);
        $this->heap[] = $value;
        try {
            while ($i > 0) {
                $parent = $i - 1 >> 1;
                if ($this->compare($this->heap[$parent], $value) >= 0) {
                    break;
                }
                $this->heap[$i] = $this->heap[$parent];
                $this->heap[$i = $parent] = $value;
            }
        } catch (Throwable $e) {
            $this->isCorrupted = true;
            throw $e;
        }
        return true;
    }
    public function extract(): mixed
    {
        $this->__check();
        if (!$this->heap) {
            throw new RuntimeException("Can't extract from an empty heap");
        }
        $top = $this->heap[0];
        $last = array_pop($this->heap);
        $count = count($this->heap);
        if ($count > 0) {
            $this->heap[0] = $last;
            try {
                for ($i = 0; ($child = 2 * $i + 1) < $count; $i = $child) {
                    if ($child + 1 < $count && $this->compare($this->heap[$child + 1], $this->heap[$child]) > 0) {
                        $child++;
                    }
                    if ($this->compare($last, $this->heap[$child]) >= 0) {
                        break;
                    }
                    $this->heap[$i] = $this->heap[$child];
                    $this->heap[$child] = $last;
                }
            } catch (Throwable $e) {
                $this->isCorrupted = true;
                throw $e;
            }
        }
        return $top;
    }
    public function top(): mixed
    {
        $this->__check();
        if (!$this->heap) {
            throw new RuntimeException("Can't peek at an empty heap");
        }
        return $this->heap[0];
    }
    public function count(): int
    {
        return count($this->heap);
    }
    public function isEmpty(): bool
    {
        return !$this->heap;
    }
    public function rewind(): void
    {
    }
    public function current(): mixed
    {
        return $this->heap[0] ?? null;
    }
    public function key(): int
    {
        return count($this->heap) - 1;
    }
    public function next(): void
    {
        if ($this->heap) {
            $this->extract();
        }
    }
    public function valid(): bool
    {
        return (bool) $this->heap;
    }
    public function recoverFromCorruption()
    {
        $this->isCorrupted = false;
        return true;
    }
    public function isCorrupted(): bool
    {
        return $this->isCorrupted;
    }
    public function __serialize(): array
    {
        $members = get_mangled_object_vars($this);
        foreach (['flags', 'isCorrupted', 'heap'] as $name) {
            unset($members["\0SplHeap\0$name"]);
        }
        return [$members, ['flags' => $this->flags, 'heap_elements' => $this->heap]];
    }
    public function __unserialize(array $data): void
    {
        if (count($data) !== 2 || !is_array($data[0] ?? null) || !is_int($data[1]['flags'] ?? null) || !is_array($data[1]['heap_elements'] ?? null)) {
            throw new Exception('Invalid serialization data for ' . static::class . ' object');
        }
        $this->__restore($data[0]);
        $this->flags = $data[1]['flags'];
        $this->heap = array_values($data[1]['heap_elements']);
    }
    public function __debugInfo(): array
    {
        return get_mangled_object_vars($this);
    }
}

class SplMinHeap extends SplHeap
{
    protected function compare(mixed $value1, mixed $value2): int
    {
        return $value2 <=> $value1;
    }
}

class SplMaxHeap extends SplHeap
{
    protected function compare(mixed $value1, mixed $value2): int
    {
        return $value1 <=> $value2;
    }
}

class SplPriorityQueue implements Iterator, Countable
{
    use __SplMembers;

    const EXTR_BOTH = 3;
    const EXTR_PRIORITY = 2;
    const EXTR_DATA = 1;

    private $flags = 1;
    private $isCorrupted = false;
    private $heap = [];

    public function compare(mixed $priority1, mixed $priority2): int
    {
        return $priority1 <=> $priority2;
    }
    private function __check(): void
    {
        if ($this->isCorrupted) {
            throw new RuntimeException('Heap is corrupted, heap properties are no longer ensured.');
        }
    }
    private function __view(array $item): mixed
    {
        return match ($this->flags) {
            self::EXTR_BOTH => $item,
            self::EXTR_PRIORITY => $item['priority'],
            default => $item['data'],
        };
    }
    public function insert(mixed $value, mixed $priority)
    {
        $this->__check();
        $item = ['data' => $value, 'priority' => $priority];
        $i = count($this->heap);
        $this->heap[] = $item;
        try {
            while ($i > 0) {
                $parent = $i - 1 >> 1;
                if ($this->compare($this->heap[$parent]['priority'], $priority) >= 0) {
                    break;
                }
                $this->heap[$i] = $this->heap[$parent];
                $this->heap[$i = $parent] = $item;
            }
        } catch (Throwable $e) {
            $this->isCorrupted = true;
            throw $e;
        }
        return true;
    }
    public function setExtractFlags(int $flags): int
    {
        if (!($flags & self::EXTR_BOTH)) {
            throw new RuntimeException('Must specify at least one extract flag');
        }
        return $this->flags = $flags & self::EXTR_BOTH;
    }
    public function getExtractFlags(): int
    {
        return $this->flags;
    }
    public function top(): mixed
    {
        $this->__check();
        if (!$this->heap) {
            throw new RuntimeException("Can't peek at an empty heap");
        }
        return $this->__view($this->heap[0]);
    }
    public function extract(): mixed
    {
        $this->__check();
        if (!$this->heap) {
            throw new RuntimeException("Can't extract from an empty heap");
        }
        $top = $this->heap[0];
        $last = array_pop($this->heap);
        $count = count($this->heap);
        if ($count > 0) {
            $this->heap[0] = $last;
            try {
                for ($i = 0; ($child = 2 * $i + 1) < $count; $i = $child) {
                    if ($child + 1 < $count && $this->compare($this->heap[$child + 1]['priority'], $this->heap[$child]['priority']) > 0) {
                        $child++;
                    }
                    if ($this->compare($last['priority'], $this->heap[$child]['priority']) >= 0) {
                        break;
                    }
                    $this->heap[$i] = $this->heap[$child];
                    $this->heap[$child] = $last;
                }
            } catch (Throwable $e) {
                $this->isCorrupted = true;
                throw $e;
            }
        }
        return $this->__view($top);
    }
    public function count(): int
    {
        return count($this->heap);
    }
    public function isEmpty(): bool
    {
        return !$this->heap;
    }
    public function rewind(): void
    {
    }
    public function current(): mixed
    {
        return $this->heap ? $this->__view($this->heap[0]) : null;
    }
    public function key(): int
    {
        return count($this->heap) - 1;
    }
    public function next(): void
    {
        if ($this->heap) {
            $this->extract();
        }
    }
    public function valid(): bool
    {
        return (bool) $this->heap;
    }
    public function recoverFromCorruption()
    {
        $this->isCorrupted = false;
        return true;
    }
    public function isCorrupted(): bool
    {
        return $this->isCorrupted;
    }
    public function __serialize(): array
    {
        $members = get_mangled_object_vars($this);
        foreach (['flags', 'isCorrupted', 'heap'] as $name) {
            unset($members["\0SplPriorityQueue\0$name"]);
        }
        return [$members, ['flags' => $this->flags, 'heap_elements' => $this->heap]];
    }
    public function __unserialize(array $data): void
    {
        if (count($data) !== 2 || !is_array($data[0] ?? null) || !is_int($data[1]['flags'] ?? null) || !is_array($data[1]['heap_elements'] ?? null)) {
            throw new Exception('Invalid serialization data for ' . static::class . ' object');
        }
        $this->__restore($data[0]);
        $this->flags = $data[1]['flags'];
        $this->heap = array_values($data[1]['heap_elements']);
    }
    public function __debugInfo(): array
    {
        return get_mangled_object_vars($this);
    }
}

// --- Objects as keys ---

class SplObjectStorage implements Countable, SeekableIterator, Serializable, ArrayAccess
{
    use __SplMembers;

    /** `[object, data]` by hash. */
    private $__items = [];
    private $__index = 0;

    private function __hash($object): string|int
    {
        return static::class === self::class ? spl_object_id($object) : $this->getHash($object);
    }
    public function attach(object $object, mixed $info = null): void
    {
        $this->__items[$this->__hash($object)] = [$object, $info];
    }
    public function detach(object $object): void
    {
        $hash = $this->__hash($object);
        if (key($this->__items) === $hash) {
            next($this->__items);
        }
        unset($this->__items[$hash]);
    }
    public function contains(object $object): bool
    {
        return isset($this->__items[$this->__hash($object)]);
    }
    public function addAll(SplObjectStorage $storage): int
    {
        foreach ($storage->__items as [$object, $info]) {
            $this->attach($object, $info);
        }
        return count($this->__items);
    }
    public function removeAll(SplObjectStorage $storage): int
    {
        foreach ($storage->__items as [$object]) {
            $this->detach($object);
        }
        return count($this->__items);
    }
    public function removeAllExcept(SplObjectStorage $storage): int
    {
        foreach ($this->__items as [$object]) {
            if (!$storage->contains($object)) {
                $this->detach($object);
            }
        }
        return count($this->__items);
    }
    public function getInfo(): mixed
    {
        return current($this->__items)[1] ?? null;
    }
    public function setInfo(mixed $info): void
    {
        $hash = key($this->__items);
        if ($hash !== null) {
            $this->__items[$hash][1] = $info;
        }
    }
    public function count(int $mode = COUNT_NORMAL): int
    {
        return $mode === COUNT_RECURSIVE ? count($this->__debugInfo(), COUNT_RECURSIVE) : count($this->__items);
    }
    public function rewind(): void
    {
        reset($this->__items);
        $this->__index = 0;
    }
    public function valid(): bool
    {
        return key($this->__items) !== null;
    }
    public function key(): int
    {
        return $this->__index;
    }
    public function current(): object
    {
        if (key($this->__items) === null) {
            throw new RuntimeException('Called current() on invalid iterator');
        }
        return current($this->__items)[0];
    }
    public function next(): void
    {
        next($this->__items);
        $this->__index++;
    }
    public function seek(int $offset): void
    {
        if ($offset < 0 || $offset >= count($this->__items)) {
            throw new OutOfBoundsException("Seek position $offset is out of range");
        }
        $this->rewind();
        while ($this->__index < $offset) {
            $this->next();
        }
    }
    public function offsetExists($object): bool
    {
        return $this->contains($object);
    }
    public function offsetGet($object): mixed
    {
        $hash = $this->__hash($object);
        if (!isset($this->__items[$hash])) {
            throw new UnexpectedValueException('Object not found');
        }
        return $this->__items[$hash][1];
    }
    public function offsetSet(mixed $object = null, mixed $info = null): void
    {
        $this->attach($object, $info);
    }
    public function offsetUnset($object): void
    {
        $this->detach($object);
    }
    public function getHash(object $object): string
    {
        return spl_object_hash($object);
    }
    private function __members(): array
    {
        $members = get_mangled_object_vars($this);
        unset($members["\0SplObjectStorage\0__items"], $members["\0SplObjectStorage\0__index"]);
        return $members;
    }
    public function serialize(): string
    {
        $out = 'x:i:' . count($this->__items) . ';';
        foreach ($this->__items as [$object, $info]) {
            $out .= serialize($object) . ',' . serialize($info) . ';';
        }
        return $out . 'm:' . serialize($this->__members());
    }
    public function unserialize(string $data): void
    {
        throw new UnexpectedValueException('Error at offset 0 of ' . strlen($data) . ' bytes');
    }
    public function __serialize(): array
    {
        $flat = [];
        foreach ($this->__items as [$object, $info]) {
            $flat[] = $object;
            $flat[] = $info;
        }
        return [$flat, $this->__members()];
    }
    public function __unserialize(array $data): void
    {
        if (count($data) !== 2 || !is_array($data[0] ?? null) || !is_array($data[1] ?? null)) {
            throw new UnexpectedValueException('Incomplete or ill-typed serialization data');
        }
        if (count($data[0]) % 2 !== 0) {
            throw new UnexpectedValueException('Odd number of elements');
        }
        for ($i = 0; $i < count($data[0]); $i += 2) {
            if (!is_object($data[0][$i])) {
                throw new UnexpectedValueException('Non-object key');
            }
            $this->attach($data[0][$i], $data[0][$i + 1]);
        }
        $this->__restore($data[1]);
    }
    public function __debugInfo(): array
    {
        $storage = [];
        foreach ($this->__items as [$object, $info]) {
            $storage[] = ['obj' => $object, 'inf' => $info];
        }
        return $this->__members() + ["\0SplObjectStorage\0storage" => $storage];
    }
}

final class WeakMap implements ArrayAccess, Countable, IteratorAggregate
{
    /** `[WeakReference, value]` by object number. */
    private $__items = [];
    private $__sweep = 16;

    /** Forget the values of objects that no longer exist. */
    private function __sweep(): void
    {
        foreach ($this->__items as $id => [$reference]) {
            if ($reference->get() === null) {
                unset($this->__items[$id]);
            }
        }
        $this->__sweep = max(16, 2 * count($this->__items));
    }
    private function __id($object): int
    {
        if (!is_object($object)) {
            throw new TypeError('WeakMap key must be an object');
        }
        $id = spl_object_id($object);
        if (isset($this->__items[$id]) && $this->__items[$id][0]->get() !== $object) {
            unset($this->__items[$id]);
        }
        return $id;
    }
    public function offsetGet($object): mixed
    {
        $id = $this->__id($object);
        if (!isset($this->__items[$id])) {
            throw new Error('Object ' . $object::class . "#$id not contained in WeakMap");
        }
        return $this->__items[$id][1];
    }
    public function offsetSet($object, mixed $value): void
    {
        if ($object === null) {
            throw new Error('Cannot append to WeakMap');
        }
        $id = $this->__id($object);
        if (count($this->__items) >= $this->__sweep) {
            $this->__sweep();
        }
        $this->__items[$id] = [WeakReference::create($object), $value];
    }
    public function offsetExists($object): bool
    {
        return isset($this->__items[$this->__id($object)][1]);
    }
    public function offsetUnset($object): void
    {
        unset($this->__items[$this->__id($object)]);
    }
    public function count(): int
    {
        $this->__sweep();
        return count($this->__items);
    }
    public function getIterator(): Iterator
    {
        return (function () {
            foreach ($this->__items as [$reference, $value]) {
                $object = $reference->get();
                if ($object !== null) {
                    yield $object => $value;
                }
            }
        })();
    }
    public function __set($name, $value)
    {
        throw new Error("Cannot create dynamic property WeakMap::\$$name");
    }
    public function __clone()
    {
        $this->__sweep();
    }
    public function __debugInfo(): array
    {
        $this->__sweep();
        $out = [];
        foreach ($this->__items as [$reference, $value]) {
            $out[] = ['key' => $reference->get(), 'value' => $value];
        }
        return $out;
    }
}

// --- Iterators ---

class EmptyIterator implements Iterator
{
    public function current(): never
    {
        throw new BadMethodCallException('Accessing the value of an EmptyIterator');
    }
    public function next(): void
    {
    }
    public function key(): never
    {
        throw new BadMethodCallException('Accessing the key of an EmptyIterator');
    }
    public function valid(): false
    {
        return false;
    }
    public function rewind(): void
    {
    }
}

class IteratorIterator implements OuterIterator
{
    private $__inner;
    private $__valid = false;
    private $__key;
    private $__current;

    public function __construct(Traversable $iterator, ?string $class = null)
    {
        while ($iterator instanceof IteratorAggregate) {
            $iterator = $iterator->getIterator();
        }
        $this->__inner = $iterator;
    }
    protected function __fetch(): bool
    {
        $this->__valid = $this->__inner->valid();
        $this->__current = $this->__valid ? $this->__inner->current() : null;
        $this->__key = $this->__valid ? $this->__inner->key() : null;
        return $this->__valid;
    }
    protected function __drop(): void
    {
        $this->__valid = false;
        $this->__current = $this->__key = null;
    }
    protected function __use(Iterator $iterator): void
    {
        $this->__inner = $iterator;
    }
    public function getInnerIterator(): ?Iterator
    {
        return $this->__inner;
    }
    public function rewind(): void
    {
        $this->__inner->rewind();
        $this->__fetch();
    }
    public function valid(): bool
    {
        return $this->__valid;
    }
    public function key(): mixed
    {
        return $this->__key;
    }
    public function current(): mixed
    {
        return $this->__current;
    }
    public function next(): void
    {
        $this->__inner->next();
        $this->__fetch();
    }
    public function __call($name, $arguments)
    {
        if (!method_exists($this->__inner, $name)) {
            throw new Error('Call to undefined method ' . static::class . "::$name()");
        }
        return $this->__inner->$name(...$arguments);
    }
    public function __debugInfo(): array
    {
        $members = get_mangled_object_vars($this);
        return array_filter($members, fn ($name) => !str_contains($name, "\0__"), ARRAY_FILTER_USE_KEY);
    }
}

abstract class FilterIterator extends IteratorIterator
{
    abstract public function accept(): bool;

    public function __construct(Iterator $iterator)
    {
        parent::__construct($iterator);
    }
    private function __find(): void
    {
        while ($this->__fetch()) {
            if ($this->accept()) {
                return;
            }
            $this->getInnerIterator()->next();
        }
    }
    public function rewind(): void
    {
        $this->getInnerIterator()->rewind();
        $this->__find();
    }
    public function next(): void
    {
        $this->getInnerIterator()->next();
        $this->__find();
    }
}

class CallbackFilterIterator extends FilterIterator
{
    private $__callback;

    public function __construct(Iterator $iterator, callable $callback)
    {
        parent::__construct($iterator);
        $this->__callback = $callback;
    }
    public function accept(): bool
    {
        return (bool) ($this->__callback)($this->current(), $this->key(), $this->getInnerIterator());
    }
    protected function __callback(): callable
    {
        return $this->__callback;
    }
}

class RecursiveCallbackFilterIterator extends CallbackFilterIterator implements RecursiveIterator
{
    public function __construct(RecursiveIterator $iterator, callable $callback)
    {
        parent::__construct($iterator, $callback);
    }
    public function hasChildren(): bool
    {
        return $this->getInnerIterator()->hasChildren();
    }
    public function getChildren(): RecursiveCallbackFilterIterator
    {
        return new static($this->getInnerIterator()->getChildren(), $this->__callback());
    }
}

abstract class RecursiveFilterIterator extends FilterIterator implements RecursiveIterator
{
    public function __construct(RecursiveIterator $iterator)
    {
        parent::__construct($iterator);
    }
    public function hasChildren(): bool
    {
        return $this->getInnerIterator()->hasChildren();
    }
    public function getChildren(): ?RecursiveFilterIterator
    {
        return new static($this->getInnerIterator()->getChildren());
    }
}

class ParentIterator extends RecursiveFilterIterator
{
    public function accept(): bool
    {
        return $this->getInnerIterator()->hasChildren();
    }
}

class LimitIterator extends IteratorIterator
{
    private $__offset;
    private $__limit;
    private $__at = 0;

    public function __construct(Iterator $iterator, int $offset = 0, int $limit = -1)
    {
        if ($offset < 0) {
            throw new ValueError('LimitIterator::__construct(): Argument #2 ($offset) must be greater than or equal to 0');
        }
        if ($limit < -1) {
            throw new ValueError('LimitIterator::__construct(): Argument #3 ($limit) must be greater than or equal to -1');
        }
        parent::__construct($iterator);
        $this->__offset = $offset;
        $this->__limit = $limit;
    }
    public function seek(int $offset): int
    {
        if ($offset < $this->__offset) {
            throw new OutOfBoundsException("Cannot seek to $offset which is below the offset $this->__offset");
        }
        if ($this->__limit !== -1 && $offset >= $this->__offset + $this->__limit) {
            throw new OutOfBoundsException("Cannot seek to $offset which is behind offset $this->__offset plus count $this->__limit");
        }
        $inner = $this->getInnerIterator();
        if ($inner instanceof SeekableIterator) {
            $inner->seek($offset);
            $this->__at = $offset;
        } else {
            if ($offset < $this->__at || !$this->valid()) {
                $inner->rewind();
                $this->__at = 0;
            }
            while ($this->__at < $offset && $inner->valid()) {
                $inner->next();
                $this->__at++;
            }
        }
        $this->__fetch();
        return $this->__at;
    }
    public function rewind(): void
    {
        $this->__drop();
        $this->getInnerIterator()->rewind();
        $this->__at = 0;
        $inner = $this->getInnerIterator();
        if ($this->__offset > 0 && $inner instanceof SeekableIterator) {
            $inner->seek($this->__offset);
            $this->__at = $this->__offset;
        }
        while ($this->__at < $this->__offset && $inner->valid()) {
            $inner->next();
            $this->__at++;
        }
        $this->valid() || $this->__limit === 0 || $this->__fetch();
    }
    public function valid(): bool
    {
        return ($this->__limit === -1 || $this->__at < $this->__offset + $this->__limit) && parent::valid();
    }
    public function next(): void
    {
        $this->getInnerIterator()->next();
        $this->__at++;
        if ($this->__limit === -1 || $this->__at < $this->__offset + $this->__limit) {
            $this->__fetch();
        } else {
            $this->__drop();
        }
    }
    public function getPosition(): int
    {
        return $this->__at;
    }
}

class InfiniteIterator extends IteratorIterator
{
    public function __construct(Iterator $iterator)
    {
        parent::__construct($iterator);
    }
    public function next(): void
    {
        $this->getInnerIterator()->next();
        if (!$this->__fetch()) {
            $this->getInnerIterator()->rewind();
            $this->__fetch();
        }
    }
}

class NoRewindIterator extends IteratorIterator
{
    public function __construct(Iterator $iterator)
    {
        parent::__construct($iterator);
    }
    public function rewind(): void
    {
    }
    public function valid(): bool
    {
        return $this->getInnerIterator()->valid();
    }
    public function key(): mixed
    {
        return $this->getInnerIterator()->key();
    }
    public function current(): mixed
    {
        return $this->getInnerIterator()->current();
    }
    public function next(): void
    {
        $this->getInnerIterator()->next();
    }
}

class AppendIterator extends IteratorIterator
{
    private $__list;
    private $__index = 0;

    public function __construct()
    {
        parent::__construct(new EmptyIterator());
        $this->__list = new ArrayIterator();
    }
    private function __settle(): void
    {
        while (!$this->__fetch() && $this->__index + 1 < count($this->__list)) {
            $this->__use($this->__list[++$this->__index]);
            $this->getInnerIterator()->rewind();
        }
    }
    public function append(Iterator $iterator): void
    {
        $this->__list->append($iterator);
        if (count($this->__list) === 1) {
            $this->rewind();
        } elseif (!$this->valid()) {
            $this->__settle();
        }
    }
    public function rewind(): void
    {
        $this->__index = 0;
        if (count($this->__list) > 0) {
            $this->__use($this->__list[0]);
            $this->getInnerIterator()->rewind();
            $this->__settle();
        }
    }
    public function next(): void
    {
        if ($this->valid()) {
            $this->getInnerIterator()->next();
            $this->__settle();
        }
    }
    public function getIteratorIndex(): ?int
    {
        return $this->valid() ? $this->__index : null;
    }
    public function getArrayIterator(): ArrayIterator
    {
        return $this->__list;
    }
}

class CachingIterator extends IteratorIterator implements ArrayAccess, Countable, Stringable
{
    const CALL_TOSTRING = 1;
    const CATCH_GET_CHILD = 16;
    const TOSTRING_USE_KEY = 2;
    const TOSTRING_USE_CURRENT = 4;
    const TOSTRING_USE_INNER = 8;
    const FULL_CACHE = 256;

    private $__flags;
    private $__cache = [];
    private $__string;
    private $__here = [false, null, null];

    public function __construct(Iterator $iterator, int $flags = CachingIterator::CALL_TOSTRING)
    {
        $this->__checkFlags($flags, '__construct', 2);
        parent::__construct($iterator);
        $this->__flags = $flags;
    }
    private function __checkFlags(int $flags, string $method, int $argument): void
    {
        $exclusive = $flags & 15;
        if ($exclusive & $exclusive - 1) {
            throw new InvalidArgumentException("CachingIterator::$method(): Argument #$argument (\$flags) must contain only one of CachingIterator::CALL_TOSTRING, CachingIterator::TOSTRING_USE_KEY, CachingIterator::TOSTRING_USE_CURRENT, or CachingIterator::TOSTRING_USE_INNER");
        }
    }
    protected function __advance(): void
    {
        $this->__here = [$this->__fetch(), parent::key(), parent::current()];
        if (!$this->__here[0]) {
            return;
        }
        if ($this->__flags & self::CALL_TOSTRING) {
            $this->__string = is_object($this->__here[2]) ? $this->__here[2]->__toString() : (string) $this->__here[2];
        }
        if ($this->__flags & self::FULL_CACHE) {
            $this->__cache[$this->__here[1]] = $this->__here[2];
        }
        $this->__ahead();
        $this->getInnerIterator()->next();
    }
    protected function __ahead(): void
    {
    }
    public function rewind(): void
    {
        $this->getInnerIterator()->rewind();
        $this->__cache = [];
        $this->__advance();
    }
    public function valid(): bool
    {
        return $this->__here[0];
    }
    public function next(): void
    {
        $this->__advance();
    }
    public function hasNext(): bool
    {
        return $this->getInnerIterator()->valid();
    }
    public function key(): mixed
    {
        return $this->__here[1];
    }
    public function current(): mixed
    {
        return $this->__here[2];
    }
    public function __toString(): string
    {
        return match (true) {
            (bool) ($this->__flags & self::TOSTRING_USE_KEY) => (string) $this->__here[1],
            (bool) ($this->__flags & self::TOSTRING_USE_CURRENT) => (string) $this->__here[2],
            (bool) ($this->__flags & self::TOSTRING_USE_INNER) => (string) $this->getInnerIterator(),
            (bool) ($this->__flags & self::CALL_TOSTRING) => (string) $this->__string,
            default => throw new BadMethodCallException(static::class . ' does not fetch string value (see CachingIterator::__construct)'),
        };
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setFlags(int $flags): void
    {
        $this->__checkFlags($flags, 'setFlags', 1);
        if ($this->__flags & self::CALL_TOSTRING && !($flags & self::CALL_TOSTRING)) {
            throw new InvalidArgumentException('Unsetting flag CALL_TO_STRING is not possible');
        }
        if ($this->__flags & self::TOSTRING_USE_INNER && !($flags & self::TOSTRING_USE_INNER)) {
            throw new InvalidArgumentException('Unsetting flag TOSTRING_USE_INNER is not possible');
        }
        if ($flags & self::FULL_CACHE && !($this->__flags & self::FULL_CACHE)) {
            $this->__cache = [];
        }
        $this->__flags = $flags;
    }
    private function __full(): void
    {
        if (!($this->__flags & self::FULL_CACHE)) {
            throw new BadMethodCallException(static::class . ' does not use a full cache (see CachingIterator::__construct)');
        }
    }
    public function offsetGet($key): mixed
    {
        $this->__full();
        return $this->__cache[$key];
    }
    public function offsetSet($key, mixed $value): void
    {
        $this->__full();
        $this->__cache[$key] = $value;
    }
    public function offsetUnset($key): void
    {
        $this->__full();
        unset($this->__cache[$key]);
    }
    public function offsetExists($key): bool
    {
        $this->__full();
        return isset($this->__cache[$key]);
    }
    public function getCache(): array
    {
        $this->__full();
        return $this->__cache;
    }
    public function count(): int
    {
        $this->__full();
        return count($this->__cache);
    }
}

class RecursiveCachingIterator extends CachingIterator implements RecursiveIterator
{
    private $__children;

    public function __construct(Iterator $iterator, int $flags = RecursiveCachingIterator::CALL_TOSTRING)
    {
        if (!$iterator instanceof RecursiveIterator) {
            throw new TypeError('RecursiveCachingIterator::__construct(): Argument #1 ($iterator) must be of type RecursiveIterator, ' . $iterator::class . ' given');
        }
        parent::__construct($iterator, $flags);
    }
    protected function __ahead(): void
    {
        $inner = $this->getInnerIterator();
        $this->__children = $inner->hasChildren() ? new static($inner->getChildren(), $this->getFlags()) : null;
    }
    public function hasChildren(): bool
    {
        return $this->__children !== null;
    }
    public function getChildren(): ?RecursiveCachingIterator
    {
        return $this->__children;
    }
}

class RegexIterator extends FilterIterator
{
    const USE_KEY = 1;
    const INVERT_MATCH = 2;
    const MATCH = 0;
    const GET_MATCH = 1;
    const ALL_MATCHES = 2;
    const SPLIT = 3;
    const REPLACE = 4;

    public ?string $replacement = null;
    private $__regex;
    private $__mode;
    private $__flags;
    private $__pregFlags;
    private $__result;

    public function __construct(Iterator $iterator, string $pattern, int $mode = RegexIterator::MATCH, int $flags = 0, int $pregFlags = 0)
    {
        parent::__construct($iterator);
        $this->__regex = $pattern;
        $this->setMode($mode);
        $this->__flags = $flags;
        $this->__pregFlags = $pregFlags;
    }
    public function accept(): bool
    {
        $this->__result = null;
        $subject = $this->__flags & self::USE_KEY ? parent::key() : parent::current();
        if (is_array($subject)) {
            return false;
        }
        $subject = (string) $subject;
        switch ($this->__mode) {
            case self::MATCH:
                $found = preg_match($this->__regex, $subject) > 0;
                break;
            case self::GET_MATCH:
                $found = preg_match($this->__regex, $subject, $this->__result, $this->__pregFlags) > 0;
                break;
            case self::ALL_MATCHES:
                preg_match_all($this->__regex, $subject, $this->__result, $this->__pregFlags);
                $found = true;
                break;
            case self::SPLIT:
                $this->__result = preg_split($this->__regex, $subject, -1, $this->__pregFlags);
                $found = is_array($this->__result) && count($this->__result) > 1;
                break;
            case self::REPLACE:
                $found = preg_match($this->__regex, $subject) > 0;
                $this->__result = preg_replace($this->__regex, (string) $this->replacement, $subject);
        }
        return $this->__flags & self::INVERT_MATCH ? !$found : $found;
    }
    public function current(): mixed
    {
        return $this->__result !== null && $this->valid() ? $this->__result : parent::current();
    }
    public function getMode(): int
    {
        return $this->__mode;
    }
    public function setMode(int $mode): void
    {
        if ($mode < 0 || $mode > 4) {
            throw new ValueError('RegexIterator::setMode(): Argument #1 ($mode) must be RegexIterator::MATCH, RegexIterator::GET_MATCH, RegexIterator::ALL_MATCHES, RegexIterator::SPLIT, or RegexIterator::REPLACE');
        }
        $this->__mode = $mode;
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setFlags(int $flags): void
    {
        $this->__flags = $flags;
    }
    public function getPregFlags(): int
    {
        return $this->__pregFlags;
    }
    public function setPregFlags(int $pregFlags): void
    {
        $this->__pregFlags = $pregFlags;
    }
    public function getRegex(): string
    {
        return $this->__regex;
    }
}

class RecursiveRegexIterator extends RegexIterator implements RecursiveIterator
{
    private $__args;

    public function __construct(RecursiveIterator $iterator, string $pattern, int $mode = RecursiveRegexIterator::MATCH, int $flags = 0, int $pregFlags = 0)
    {
        parent::__construct($iterator, $pattern, $mode, $flags, $pregFlags);
        $this->__args = [$pattern, $mode, $flags, $pregFlags];
    }
    public function accept(): bool
    {
        return parent::accept();
    }
    public function hasChildren(): bool
    {
        return $this->getInnerIterator()->hasChildren();
    }
    public function getChildren(): RecursiveRegexIterator
    {
        return new static($this->getInnerIterator()->getChildren(), ...$this->__args);
    }
}

class MultipleIterator implements Iterator
{
    const MIT_NEED_ANY = 0;
    const MIT_NEED_ALL = 1;
    const MIT_KEYS_NUMERIC = 0;
    const MIT_KEYS_ASSOC = 2;

    private $__items = [];
    private $__flags;

    public function __construct(int $flags = MultipleIterator::MIT_NEED_ALL | MultipleIterator::MIT_KEYS_NUMERIC)
    {
        $this->__flags = $flags;
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setFlags(int $flags): void
    {
        $this->__flags = $flags;
    }
    public function attachIterator(Iterator $iterator, string|int|null $info = null): void
    {
        if ($info !== null) {
            foreach ($this->__items as [, $other]) {
                if ($other === $info) {
                    throw new InvalidArgumentException('Key duplication error');
                }
            }
        }
        $this->__items[spl_object_id($iterator)] = [$iterator, $info];
    }
    public function detachIterator(Iterator $iterator): void
    {
        unset($this->__items[spl_object_id($iterator)]);
    }
    public function containsIterator(Iterator $iterator): bool
    {
        return isset($this->__items[spl_object_id($iterator)]);
    }
    public function countIterators(): int
    {
        return count($this->__items);
    }
    public function rewind(): void
    {
        foreach ($this->__items as [$iterator]) {
            $iterator->rewind();
        }
    }
    public function valid(): bool
    {
        $all = $this->__flags & self::MIT_NEED_ALL;
        foreach ($this->__items as [$iterator]) {
            if ($iterator->valid() != $all) {
                return !$all;
            }
        }
        return $this->__items && $all;
    }
    private function __collect(string $method): array
    {
        $out = [];
        foreach ($this->__items as [$iterator, $info]) {
            if ($iterator->valid()) {
                $value = $iterator->$method();
            } elseif ($this->__flags & self::MIT_NEED_ALL) {
                throw new RuntimeException("Called $method() with non valid sub iterator");
            } else {
                $value = null;
            }
            if (!($this->__flags & self::MIT_KEYS_ASSOC)) {
                $out[] = $value;
            } elseif ($info === null) {
                throw new InvalidArgumentException('Sub-Iterator is associated with NULL');
            } else {
                $out[$info] = $value;
            }
        }
        return $out;
    }
    public function key(): array
    {
        return $this->__collect('key');
    }
    public function current(): array
    {
        return $this->__collect('current');
    }
    public function next(): void
    {
        foreach ($this->__items as [$iterator]) {
            $iterator->next();
        }
    }
    public function __debugInfo(): array
    {
        $storage = [];
        foreach ($this->__items as [$iterator, $info]) {
            $storage[] = ['obj' => $iterator, 'inf' => $info];
        }
        return ["\0SplObjectStorage\0storage" => $storage];
    }
}

class RecursiveIteratorIterator implements OuterIterator
{
    const LEAVES_ONLY = 0;
    const SELF_FIRST = 1;
    const CHILD_FIRST = 2;
    const CATCH_GET_CHILD = 16;

    private $__stack = [];
    /** Whether the children of the current element of each level have been visited. */
    private $__visited = [];
    private $__mode;
    private $__flags;
    private $__max = -1;
    private $__started = false;

    public function __construct(Traversable $iterator, int $mode = RecursiveIteratorIterator::LEAVES_ONLY, int $flags = 0)
    {
        if ($iterator instanceof IteratorAggregate) {
            $iterator = $iterator->getIterator();
        }
        if (!$iterator instanceof RecursiveIterator) {
            throw new InvalidArgumentException('An instance of RecursiveIterator or IteratorAggregate creating it is required');
        }
        $this->__stack = [$iterator];
        $this->__visited = [false];
        $this->__mode = $mode;
        $this->__flags = $flags;
    }
    /** Go to the next element the mode shows, starting with the one the innermost level is at. */
    private function __settle(): void
    {
        while (true) {
            $depth = count($this->__stack) - 1;
            $iterator = $this->__stack[$depth];
            if (!$iterator->valid()) {
                if ($depth === 0) {
                    return;
                }
                $this->endChildren();
                array_pop($this->__stack);
                array_pop($this->__visited);
                if ($this->__mode === self::CHILD_FIRST) {
                    $this->nextElement();
                    return;
                }
                $this->__stack[$depth - 1]->next();
                $this->__visited[$depth - 1] = false;
                continue;
            }
            if ($this->__visited[$depth]) {
                $this->__descend($iterator, $depth);
                continue;
            }
            $inside = ($this->__max < 0 || $depth < $this->__max) && $this->callHasChildren();
            if (!$inside) {
                if ($this->__mode === self::LEAVES_ONLY && $this->__max >= 0 && $depth >= $this->__max && $this->callHasChildren()) {
                    $iterator->next();
                    continue;
                }
                $this->nextElement();
                return;
            }
            if ($this->__mode === self::SELF_FIRST) {
                $this->nextElement();
                return;
            }
            $this->__descend($iterator, $depth);
        }
    }
    private function __descend($iterator, int $depth): void
    {
        $this->__visited[$depth] = true;
        try {
            $children = $this->callGetChildren();
        } catch (Exception $e) {
            if (!($this->__flags & self::CATCH_GET_CHILD)) {
                throw $e;
            }
            $iterator->next();
            $this->__visited[$depth] = false;
            return;
        }
        if (!$children instanceof RecursiveIterator) {
            throw new UnexpectedValueException('Objects returned by RecursiveIterator::getChildren() must implement RecursiveIterator');
        }
        $this->__stack[] = $children;
        $this->__visited[] = false;
        $children->rewind();
        $this->beginChildren();
    }
    public function rewind(): void
    {
        while (count($this->__stack) > 1) {
            $this->endChildren();
            array_pop($this->__stack);
            array_pop($this->__visited);
        }
        $this->__visited = [false];
        $this->__stack[0]->rewind();
        if (!$this->__started) {
            $this->__started = true;
            $this->beginIteration();
        }
        $this->__settle();
    }
    public function valid(): bool
    {
        for ($depth = count($this->__stack) - 1; $depth >= 0; $depth--) {
            if ($this->__stack[$depth]->valid()) {
                return true;
            }
        }
        if ($this->__started) {
            $this->__started = false;
            $this->endIteration();
        }
        return false;
    }
    public function key(): mixed
    {
        return end($this->__stack)->key();
    }
    public function current(): mixed
    {
        return end($this->__stack)->current();
    }
    public function next(): void
    {
        $depth = count($this->__stack) - 1;
        $iterator = $this->__stack[$depth];
        if (!$iterator->valid()) {
            return;
        }
        $enter = $this->__mode === self::SELF_FIRST && !$this->__visited[$depth]
            && ($this->__max < 0 || $depth < $this->__max) && $this->callHasChildren();
        if ($enter) {
            $this->__descend($iterator, $depth);
        } else {
            $iterator->next();
            $this->__visited[$depth] = false;
        }
        $this->__settle();
    }
    public function getDepth(): int
    {
        return count($this->__stack) - 1;
    }
    public function getSubIterator(?int $level = null): ?RecursiveIterator
    {
        return $this->__stack[$level ?? count($this->__stack) - 1] ?? null;
    }
    public function getInnerIterator(): RecursiveIterator
    {
        return end($this->__stack);
    }
    public function beginIteration()
    {
    }
    public function endIteration()
    {
    }
    public function callHasChildren(): bool
    {
        return end($this->__stack)->hasChildren();
    }
    public function callGetChildren(): ?RecursiveIterator
    {
        return end($this->__stack)->getChildren();
    }
    public function beginChildren()
    {
    }
    public function endChildren()
    {
    }
    public function nextElement()
    {
    }
    public function setMaxDepth(int $maxDepth = -1): void
    {
        if ($maxDepth < -1) {
            throw new ValueError('RecursiveIteratorIterator::setMaxDepth(): Argument #1 ($maxDepth) must be greater than or equal to -1');
        }
        $this->__max = $maxDepth;
    }
    public function getMaxDepth(): int|false
    {
        return $this->__max < 0 ? false : $this->__max;
    }
    public function __call($name, $arguments)
    {
        $inner = end($this->__stack);
        if (!method_exists($inner, $name)) {
            throw new Error('Call to undefined method ' . static::class . "::$name()");
        }
        return $inner->$name(...$arguments);
    }
    public function __debugInfo(): array
    {
        $members = get_mangled_object_vars($this);
        return array_filter($members, fn ($name) => !str_contains($name, "\0__"), ARRAY_FILTER_USE_KEY);
    }
}

class RecursiveTreeIterator extends RecursiveIteratorIterator
{
    const BYPASS_CURRENT = 4;
    const BYPASS_KEY = 8;
    const PREFIX_LEFT = 0;
    const PREFIX_MID_HAS_NEXT = 1;
    const PREFIX_MID_LAST = 2;
    const PREFIX_END_HAS_NEXT = 3;
    const PREFIX_END_LAST = 4;
    const PREFIX_RIGHT = 5;

    private $__treeFlags;
    private $__prefix = ['', '| ', '  ', '|-', '\\-', ''];
    private $__postfix = '';

    public function __construct($iterator, int $flags = RecursiveTreeIterator::BYPASS_KEY, int $cachingIteratorFlags = CachingIterator::CATCH_GET_CHILD, int $mode = RecursiveTreeIterator::SELF_FIRST)
    {
        if ($iterator instanceof IteratorAggregate) {
            $iterator = $iterator->getIterator();
        }
        parent::__construct(new RecursiveCachingIterator($iterator, $cachingIteratorFlags), $mode, $flags);
        $this->__treeFlags = $flags;
    }
    public function getPrefix(): string
    {
        $out = $this->__prefix[0];
        $depth = $this->getDepth();
        for ($level = 0; $level < $depth; $level++) {
            $out .= $this->__prefix[$this->getSubIterator($level)->hasNext() ? 1 : 2];
        }
        return $out . $this->__prefix[$this->getSubIterator($depth)->hasNext() ? 3 : 4] . $this->__prefix[5];
    }
    public function setPrefixPart(int $part, string $value): void
    {
        if ($part < 0 || $part > 5) {
            throw new ValueError('RecursiveTreeIterator::setPrefixPart(): Argument #1 ($part) must be a RecursiveTreeIterator::PREFIX_* constant');
        }
        $this->__prefix[$part] = $value;
    }
    public function setPostfix(string $postfix): void
    {
        $this->__postfix = $postfix;
    }
    public function getPostfix(): string
    {
        return $this->__postfix;
    }
    public function getEntry(): string
    {
        $current = parent::current();
        return is_array($current) ? 'Array' : (string) $current;
    }
    public function current(): mixed
    {
        if ($this->__treeFlags & self::BYPASS_CURRENT) {
            return parent::current();
        }
        $current = parent::current();
        if (is_array($current)) {
            trigger_error('Array to string conversion', E_WARNING);
        }
        return $this->getPrefix() . $this->getEntry() . $this->getPostfix();
    }
    public function key(): mixed
    {
        $key = parent::key();
        return $this->__treeFlags & self::BYPASS_KEY ? $key : $this->getPrefix() . $key . $this->getPostfix();
    }
}

// --- Files ---

class SplFileInfo implements Stringable
{
    private $pathName;
    private $fileName;
    private $__fileClass = SplFileObject::class;
    private $__infoClass = SplFileInfo::class;

    public function __construct(string $filename)
    {
        $this->__setPath($filename);
    }
    protected function __setPath(string $filename): void
    {
        $this->pathName = strlen($filename) > 1 ? rtrim($filename, '/') : $filename;
        $slash = strrpos($this->pathName, '/');
        $this->fileName = $slash === false || $this->pathName === '/' ? $this->pathName : substr($this->pathName, $slash + 1);
    }
    private function __stat(string $method, string $function): mixed
    {
        $value = @$function($this->pathName);
        if ($value === false) {
            throw new RuntimeException("SplFileInfo::$method(): stat failed for $this->pathName");
        }
        return $value;
    }
    public function getPath(): string
    {
        $slash = strrpos($this->pathName, '/');
        return $slash === false ? '' : substr($this->pathName, 0, $slash);
    }
    public function getFilename(): string
    {
        return $this->fileName;
    }
    public function getExtension(): string
    {
        $dot = strrpos($this->fileName, '.');
        return $dot === false ? '' : substr($this->fileName, $dot + 1);
    }
    public function getBasename(string $suffix = ''): string
    {
        return basename($this->fileName, $suffix);
    }
    public function getPathname(): string
    {
        return $this->pathName;
    }
    public function getPerms(): int|false
    {
        return $this->__stat('getPerms', 'fileperms');
    }
    public function getInode(): int|false
    {
        return $this->__stat('getInode', 'fileinode');
    }
    public function getSize(): int|false
    {
        return $this->__stat('getSize', 'filesize');
    }
    public function getOwner(): int|false
    {
        return $this->__stat('getOwner', 'fileowner');
    }
    public function getGroup(): int|false
    {
        return $this->__stat('getGroup', 'filegroup');
    }
    public function getATime(): int|false
    {
        return $this->__stat('getATime', 'fileatime');
    }
    public function getMTime(): int|false
    {
        return $this->__stat('getMTime', 'filemtime');
    }
    public function getCTime(): int|false
    {
        return $this->__stat('getCTime', 'filectime');
    }
    public function getType(): string|false
    {
        $type = @filetype($this->pathName);
        if ($type === false) {
            throw new RuntimeException("SplFileInfo::getType(): Lstat failed for $this->pathName");
        }
        return $type;
    }
    public function isWritable(): bool
    {
        return is_writable($this->pathName);
    }
    public function isReadable(): bool
    {
        return is_readable($this->pathName);
    }
    public function isExecutable(): bool
    {
        return is_executable($this->pathName);
    }
    public function isFile(): bool
    {
        return is_file($this->pathName);
    }
    public function isDir(): bool
    {
        return is_dir($this->pathName);
    }
    public function isLink(): bool
    {
        return is_link($this->pathName);
    }
    public function getLinkTarget(): string|false
    {
        $target = @readlink($this->pathName);
        if ($target === false) {
            throw new RuntimeException("Unable to read link $this->pathName, error: Invalid argument");
        }
        return $target;
    }
    public function getRealPath(): string|false
    {
        return realpath($this->pathName);
    }
    public function getFileInfo(?string $class = null): SplFileInfo
    {
        $class ??= $this->__infoClass;
        return new $class($this->pathName);
    }
    public function getPathInfo(?string $class = null): ?SplFileInfo
    {
        $class ??= $this->__infoClass;
        $path = $this->getPath();
        return $path === '' ? null : new $class($path);
    }
    public function openFile(string $mode = 'r', bool $useIncludePath = false, $context = null): SplFileObject
    {
        return new $this->__fileClass($this->pathName, $mode);
    }
    public function setFileClass(string $class = SplFileObject::class): void
    {
        $this->__fileClass = $class;
    }
    public function setInfoClass(string $class = SplFileInfo::class): void
    {
        $this->__infoClass = $class;
    }
    public function __toString(): string
    {
        return $this->pathName;
    }
    public function __debugInfo(): array
    {
        $members = get_mangled_object_vars($this);
        return array_filter($members, fn ($name) => !str_contains($name, "\0__"), ARRAY_FILTER_USE_KEY);
    }
}

class DirectoryIterator extends SplFileInfo implements SeekableIterator
{
    private $__directory;
    private $__names;
    private $__at = 0;

    public function __construct(string $directory)
    {
        if ($directory === '') {
            throw new ValueError(static::class . '::__construct(): Argument #1 ($directory) must not be empty');
        }
        $handle = @opendir($directory);
        if ($handle === false) {
            $reason = file_exists($directory) ? 'Not a directory' : 'No such file or directory';
            throw new UnexpectedValueException(self::class . "::__construct($directory): Failed to open directory: $reason");
        }
        $this->__directory = strlen($directory) > 1 ? rtrim($directory, '/') : $directory;
        $names = [];
        while (($name = readdir($handle)) !== false) {
            if ($this->__shows($name)) {
                $names[] = $name;
            }
        }
        closedir($handle);
        $this->__list($names);
    }
    protected function __shows(string $name): bool
    {
        return true;
    }
    protected function __list(array $names): void
    {
        $this->__names = $names;
        $this->rewind();
    }
    protected function __directory(): string
    {
        return $this->__directory;
    }
    private function __point(): void
    {
        $this->__setPath(isset($this->__names[$this->__at]) ? "$this->__directory/{$this->__names[$this->__at]}" : '');
    }
    public function isDot(): bool
    {
        return in_array($this->getFilename(), ['.', '..'], true);
    }
    public function rewind(): void
    {
        $this->__at = 0;
        $this->__point();
    }
    public function valid(): bool
    {
        return isset($this->__names[$this->__at]);
    }
    public function key(): mixed
    {
        return $this->__at;
    }
    public function current(): mixed
    {
        return $this;
    }
    public function next(): void
    {
        $this->__at++;
        $this->__point();
    }
    public function seek(int $offset): void
    {
        $this->__at = $offset;
        $this->__point();
    }
    public function __toString(): string
    {
        return $this->getFilename();
    }
}

class FilesystemIterator extends DirectoryIterator
{
    const CURRENT_MODE_MASK = 240;
    const CURRENT_AS_PATHNAME = 32;
    const CURRENT_AS_FILEINFO = 0;
    const CURRENT_AS_SELF = 16;
    const KEY_MODE_MASK = 3840;
    const KEY_AS_PATHNAME = 0;
    const FOLLOW_SYMLINKS = 16384;
    const KEY_AS_FILENAME = 256;
    const NEW_CURRENT_AND_KEY = 256;
    const OTHER_MODE_MASK = 61440;
    const SKIP_DOTS = 4096;
    const UNIX_PATHS = 8192;

    private $__mode;

    public function __construct(string $directory, int $flags = FilesystemIterator::KEY_AS_PATHNAME | FilesystemIterator::CURRENT_AS_FILEINFO | FilesystemIterator::SKIP_DOTS)
    {
        $this->__mode = $flags;
        parent::__construct($directory);
    }
    protected function __shows(string $name): bool
    {
        return !($this->__mode & self::SKIP_DOTS) || $name !== '.' && $name !== '..';
    }
    public function key(): mixed
    {
        return $this->__mode & self::KEY_AS_FILENAME ? $this->getFilename() : $this->getPathname();
    }
    public function current(): mixed
    {
        return match (true) {
            (bool) ($this->__mode & self::CURRENT_AS_PATHNAME) => $this->getPathname(),
            (bool) ($this->__mode & self::CURRENT_AS_SELF) => $this,
            default => $this->getFileInfo(),
        };
    }
    public function getFlags(): int
    {
        return $this->__mode & (self::KEY_MODE_MASK | self::CURRENT_MODE_MASK | self::OTHER_MODE_MASK);
    }
    public function setFlags(int $flags): void
    {
        $this->__mode = $flags;
    }
    public function __toString(): string
    {
        return $this->getPathname();
    }
}

class RecursiveDirectoryIterator extends FilesystemIterator implements RecursiveIterator
{
    private $__sub = '';

    public function __construct(string $directory, int $flags = FilesystemIterator::KEY_AS_PATHNAME | FilesystemIterator::CURRENT_AS_FILEINFO)
    {
        parent::__construct($directory, $flags);
    }
    public function hasChildren(bool $allowLinks = false): bool
    {
        if ($this->isDot() || !$this->valid()) {
            return false;
        }
        return $this->isDir() && ($allowLinks || $this->getFlags() & self::FOLLOW_SYMLINKS || !$this->isLink());
    }
    public function getChildren(): RecursiveDirectoryIterator
    {
        $children = new static($this->getPathname(), $this->getFlags());
        $children->__sub = ltrim("$this->__sub/" . $this->getFilename(), '/');
        return $children;
    }
    public function getSubPath(): string
    {
        return $this->__sub;
    }
    public function getSubPathname(): string
    {
        return ltrim("$this->__sub/" . $this->getFilename(), '/');
    }
}

class GlobIterator extends FilesystemIterator implements Countable
{
    private $__count;

    public function __construct(string $pattern, int $flags = FilesystemIterator::KEY_AS_PATHNAME | FilesystemIterator::CURRENT_AS_FILEINFO)
    {
        $found = glob($pattern) ?: [];
        $this->__count = count($found);
        parent::__construct(is_dir(dirname($pattern)) ? dirname($pattern) : '/', $flags);
        $this->__list(array_map('basename', $found));
    }
    public function count(): int
    {
        return $this->__count;
    }
}

class SplFileObject extends SplFileInfo implements RecursiveIterator, SeekableIterator
{
    const DROP_NEW_LINE = 1;
    const READ_AHEAD = 2;
    const SKIP_EMPTY = 4;
    const READ_CSV = 8;

    private $openMode;
    private $delimiter = ',';
    private $enclosure = '"';
    private $__escape = '\\';
    private $__handle;
    private $__flags = 0;
    private $__maxLength = 0;
    private $__line = 0;
    private $__current = null;

    public function __construct(string $filename, string $mode = 'r', bool $useIncludePath = false, $context = null)
    {
        $this->__setPath($filename);
        $this->openMode = $mode;
        if (is_dir($filename)) {
            throw new LogicException('Cannot use SplFileObject with directories');
        }
        $this->__handle = @fopen($filename, $mode, $useIncludePath);
        if ($this->__handle === false) {
            $reason = file_exists($filename) ? 'Permission denied' : 'No such file or directory';
            throw new RuntimeException("SplFileObject::__construct($filename): Failed to open stream: $reason");
        }
    }
    private function __readLine(): string|array|false
    {
        do {
            if ($this->__flags & self::READ_CSV) {
                $line = fgetcsv($this->__handle, null, $this->delimiter, $this->enclosure, $this->__escape);
                $empty = $line === [null];
            } else {
                $line = $this->__maxLength > 0 ? fgets($this->__handle, $this->__maxLength + 1) : fgets($this->__handle);
                if ($line !== false && $this->__flags & self::DROP_NEW_LINE) {
                    $line = rtrim($line, "\r\n");
                }
                $empty = $line === '';
            }
        } while ($empty && ($this->__flags & 6) === 6 && $this->__flags & 9);
        return $line;
    }
    public function rewind(): void
    {
        rewind($this->__handle);
        $this->__line = 0;
        $this->__current = $this->__flags & self::READ_AHEAD ? $this->__readLine() : null;
        if ($this->__flags & self::READ_AHEAD) {
            $this->__line = 0;
        }
    }
    public function eof(): bool
    {
        return feof($this->__handle);
    }
    public function valid(): bool
    {
        if ($this->__flags & self::READ_AHEAD) {
            return $this->__current !== null && $this->__current !== false;
        }
        return $this->__current !== null || !feof($this->__handle);
    }
    public function current(): string|array|false
    {
        $this->__current ??= $this->__readLine();
        return $this->__current === false && !($this->__flags & self::READ_CSV) ? '' : $this->__current;
    }
    public function key(): int
    {
        return $this->__line;
    }
    public function next(): void
    {
        $this->__current ??= $this->__readLine();
        $this->__current = null;
        $this->__line++;
        if ($this->__flags & self::READ_AHEAD) {
            $this->__current = $this->__readLine();
        }
    }
    public function seek(int $line): void
    {
        if ($line < 0) {
            throw new ValueError('SplFileObject::seek(): Argument #1 ($line) must be greater than or equal to 0');
        }
        $this->rewind();
        for ($i = 0; $i < $line && $this->valid(); $i++) {
            $this->current();
            if (feof($this->__handle) && !($this->__flags & self::READ_AHEAD)) {
                $this->__line++;
                $this->__current = '';
                break;
            }
            $this->next();
        }
    }
    public function fgets(): string
    {
        $line = fgets($this->__handle);
        if ($line === false) {
            throw new RuntimeException('Cannot read from file ' . $this->getPathname());
        }
        $this->__line++;
        $this->__current = null;
        return $line;
    }
    public function __toString(): string
    {
        return $this->fgets();
    }
    public function getCurrentLine(): string
    {
        return $this->fgets();
    }
    public function fread(int $length): string|false
    {
        return fread($this->__handle, $length);
    }
    public function fwrite(string $data, int $length = 0): int|false
    {
        return $length > 0 ? fwrite($this->__handle, $data, $length) : fwrite($this->__handle, $data);
    }
    public function fgetc(): string|false
    {
        $this->__current = null;
        $c = fgetc($this->__handle);
        if ($c === "\n") {
            $this->__line++;
        }
        return $c;
    }
    public function fgetcsv(string $separator = ',', string $enclosure = '"', string $escape = '\\'): array|false
    {
        $this->__line++;
        return fgetcsv($this->__handle, null, $separator, $enclosure, $escape);
    }
    public function fputcsv(array $fields, string $separator = ',', string $enclosure = '"', string $escape = '\\', string $eol = "\n"): int|false
    {
        return fputcsv($this->__handle, $fields, $separator, $enclosure, $escape, $eol);
    }
    public function setCsvControl(string $separator = ',', string $enclosure = '"', string $escape = '\\'): void
    {
        [$this->delimiter, $this->enclosure, $this->__escape] = [$separator, $enclosure, $escape];
    }
    public function getCsvControl(): array
    {
        return [$this->delimiter, $this->enclosure, $this->__escape];
    }
    public function flock(int $operation, &$wouldBlock = null): bool
    {
        return flock($this->__handle, $operation, $wouldBlock);
    }
    public function fflush(): bool
    {
        return fflush($this->__handle);
    }
    public function ftell(): int|false
    {
        return ftell($this->__handle);
    }
    public function fseek(int $offset, int $whence = SEEK_SET): int
    {
        $this->__current = null;
        return fseek($this->__handle, $offset, $whence);
    }
    public function fpassthru(): int
    {
        return fpassthru($this->__handle);
    }
    public function fstat(): array
    {
        return fstat($this->__handle);
    }
    public function ftruncate(int $size): bool
    {
        return ftruncate($this->__handle, $size);
    }
    public function setFlags(int $flags): void
    {
        $this->__flags = $flags;
    }
    public function getFlags(): int
    {
        return $this->__flags;
    }
    public function setMaxLineLen(int $maxLength): void
    {
        if ($maxLength < 0) {
            throw new ValueError('SplFileObject::setMaxLineLen(): Argument #1 ($maxLength) must be greater than or equal to 0');
        }
        $this->__maxLength = $maxLength;
    }
    public function getMaxLineLen(): int
    {
        return $this->__maxLength;
    }
    public function hasChildren(): false
    {
        return false;
    }
    public function getChildren(): null
    {
        return null;
    }
}

class SplTempFileObject extends SplFileObject
{
    public function __construct(int $maxMemory = 2097152)
    {
        parent::__construct($maxMemory < 0 ? 'php://memory' : 'php://temp', 'wb');
    }
}

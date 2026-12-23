<?php

// Interfaces and throwables the engine itself refers to.

interface Traversable
{
}

interface Iterator extends Traversable
{
    public function current(): mixed;
    public function next(): void;
    public function key(): mixed;
    public function valid(): bool;
    public function rewind(): void;
}

interface IteratorAggregate extends Traversable
{
    public function getIterator(): Iterator;
}

interface ArrayAccess
{
    public function offsetExists(mixed $offset): bool;
    public function offsetGet(mixed $offset): mixed;
    public function offsetSet(mixed $offset, mixed $value): void;
    public function offsetUnset(mixed $offset): void;
}

interface Countable
{
    public function count(): int;
}

interface Serializable
{
    public function serialize();
    public function unserialize(string $data);
}

interface Stringable
{
    public function __toString(): string;
}

interface JsonSerializable
{
    public function jsonSerialize(): mixed;
}

interface UnitEnum
{
    public static function cases(): array;
}

interface BackedEnum extends UnitEnum
{
    public static function from(string|int $value): static;
    public static function tryFrom(string|int $value): ?static;
}

interface Throwable extends Stringable
{
    public function getMessage(): string;
    public function getCode();
    public function getFile(): string;
    public function getLine(): int;
    public function getTrace(): array;
    public function getPrevious(): ?Throwable;
    public function getTraceAsString(): string;
}

final class SensitiveParameterValue
{
    public function __construct(private readonly mixed $value)
    {
    }

    public function getValue(): mixed
    {
        return $this->value;
    }

    public function __debugInfo(): array
    {
        return [];
    }
}

class Exception implements Throwable
{
    protected $message = "";
    private string $string = "";
    protected $code = 0;
    protected string $file;
    protected int $line;
    private array $trace;
    private ?Throwable $previous = null;

    public function __construct(string $message = "", int $code = 0, ?Throwable $previous = null)
    {
        if ($message !== "" || \func_num_args() > 0) {
            $this->message = $message;
        }
        if ($code !== 0) {
            $this->code = $code;
        }
        if ($previous !== null) {
            $this->previous = $previous;
        }
    }

    public function __wakeup()
    {
    }

    final public function getMessage(): string
    {
        return $this->message;
    }

    final public function getCode()
    {
        return $this->code;
    }

    final public function getFile(): string
    {
        return $this->file;
    }

    final public function getLine(): int
    {
        return $this->line;
    }

    final public function getTrace(): array
    {
        return $this->trace;
    }

    final public function getPrevious(): ?Throwable
    {
        return $this->previous;
    }

    final public function getTraceAsString(): string
    {
        return \cuaphp\trace_string($this->trace);
    }

    public function __toString(): string
    {
        return \cuaphp\describe_throwable($this);
    }

    private function __clone(): void
    {
    }
}

class Error implements Throwable
{
    protected $message = "";
    private string $string = "";
    protected $code = 0;
    protected string $file;
    protected int $line;
    private array $trace;
    private ?Throwable $previous = null;

    public function __construct(string $message = "", int $code = 0, ?Throwable $previous = null)
    {
        if ($message !== "" || \func_num_args() > 0) {
            $this->message = $message;
        }
        if ($code !== 0) {
            $this->code = $code;
        }
        if ($previous !== null) {
            $this->previous = $previous;
        }
    }

    public function __wakeup()
    {
    }

    final public function getMessage(): string
    {
        return $this->message;
    }

    final public function getCode()
    {
        return $this->code;
    }

    final public function getFile(): string
    {
        return $this->file;
    }

    final public function getLine(): int
    {
        return $this->line;
    }

    final public function getTrace(): array
    {
        return $this->trace;
    }

    final public function getPrevious(): ?Throwable
    {
        return $this->previous;
    }

    final public function getTraceAsString(): string
    {
        return \cuaphp\trace_string($this->trace);
    }

    public function __toString(): string
    {
        return \cuaphp\describe_throwable($this);
    }

    private function __clone(): void
    {
    }
}

class ErrorException extends Exception
{
    protected int $severity = E_ERROR;

    public function __construct(
        string $message = "",
        int $code = 0,
        int $severity = E_ERROR,
        ?string $filename = null,
        ?int $line = null,
        ?Throwable $previous = null
    ) {
        parent::__construct($message, $code, $previous);
        $this->severity = $severity;
        if ($filename !== null) {
            $this->file = $filename;
            $this->line = $line ?? 0;
        } elseif ($line !== null) {
            $this->line = $line;
        }
    }

    final public function getSeverity(): int
    {
        return $this->severity;
    }
}

class CompileError extends Error
{
}

class ParseError extends CompileError
{
}

class TypeError extends Error
{
}

class ArgumentCountError extends TypeError
{
}

class ArithmeticError extends Error
{
}

class DivisionByZeroError extends ArithmeticError
{
}

class ValueError extends Error
{
}

class AssertionError extends Error
{
}

class UnhandledMatchError extends Error
{
}

class ClosedGeneratorException extends Exception
{
}

class RequestParseBodyException extends Exception
{
}

class LogicException extends Exception
{
}

class BadFunctionCallException extends LogicException
{
}

class BadMethodCallException extends BadFunctionCallException
{
}

class DomainException extends LogicException
{
}

class InvalidArgumentException extends LogicException
{
}

class LengthException extends LogicException
{
}

class OutOfRangeException extends LogicException
{
}

class RuntimeException extends Exception
{
}

class OutOfBoundsException extends RuntimeException
{
}

class OverflowException extends RuntimeException
{
}

class RangeException extends RuntimeException
{
}

class UnderflowException extends RuntimeException
{
}

class UnexpectedValueException extends RuntimeException
{
}

class JsonException extends Exception
{
}

class ReflectionException extends Exception
{
}

class PDOException extends RuntimeException
{
    protected $code = 0;
    public ?array $errorInfo = null;
}

enum RoundingMode
{
    case HalfAwayFromZero;
    case HalfTowardsZero;
    case HalfEven;
    case HalfOdd;
    case TowardsZero;
    case AwayFromZero;
    case NegativeInfinity;
    case PositiveInfinity;
}

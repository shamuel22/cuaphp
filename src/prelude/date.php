<?php
// Dates. An instant is `__ts` (seconds), `__us` (microseconds) and `__zone` (timezone_type, then
// the name). Dumps, casts and JSON show `date`, `timezone_type` and `timezone` instead.

class DateError extends Error
{
}
class DateObjectError extends DateError
{
}
class DateRangeError extends DateError
{
}
class DateException extends Exception
{
}
class DateInvalidTimeZoneException extends DateException
{
}
class DateInvalidOperationException extends DateException
{
}
class DateMalformedStringException extends DateException
{
}
class DateMalformedIntervalStringException extends DateException
{
}
class DateMalformedPeriodStringException extends DateException
{
}

interface DateTimeInterface
{
    const ATOM = "Y-m-d\TH:i:sP";
    const COOKIE = "l, d-M-Y H:i:s T";
    const ISO8601 = "Y-m-d\TH:i:sO";
    const ISO8601_EXPANDED = "X-m-d\TH:i:sP";
    const RFC822 = "D, d M y H:i:s O";
    const RFC850 = "l, d-M-y H:i:s T";
    const RFC1036 = "D, d M y H:i:s O";
    const RFC1123 = "D, d M Y H:i:s O";
    const RFC7231 = "D, d M Y H:i:s \G\M\T";
    const RFC2822 = "D, d M Y H:i:s O";
    const RFC3339 = "Y-m-d\TH:i:sP";
    const RFC3339_EXTENDED = "Y-m-d\TH:i:s.vP";
    const RSS = "D, d M Y H:i:s O";
    const W3C = "Y-m-d\TH:i:sP";

    public function format(string $format): string;
    public function getTimezone(): DateTimeZone|false;
    public function getOffset(): int;
    public function getTimestamp(): int;
    public function getMicrosecond(): int;
    public function diff(DateTimeInterface $targetObject, bool $absolute = false): DateInterval;
    public function __wakeup(): void;
    public function __serialize(): array;
    public function __unserialize(array $data): void;
}

// What DateTime and DateTimeImmutable share.
trait __DateState
{
    private ?int $__ts = null;
    private ?int $__us = null;
    private ?string $__zone = null;

    public function __construct(string $datetime = "now", ?DateTimeZone $timezone = null)
    {
        $state = __date_parse($datetime, null, 0, $timezone === null ? null : __DateApi::zone($timezone));
        if (is_string($state)) {
            throw new DateMalformedStringException("Failed to parse time string ($datetime) $state");
        }
        [$this->__ts, $this->__us, $this->__zone] = $state;
    }
    private function __ready(): void
    {
        if ($this->__ts === null) {
            $class = self::class;
            throw new DateObjectError(static::class === $class
                ? "Object of type $class has not been correctly initialized by calling parent::__construct() in its constructor"
                : "Object of type " . static::class . " (inheriting $class) has not been correctly initialized by calling parent::__construct() in its constructor");
        }
    }
    // Seconds, microseconds, zone; for other date classes.
    public function __state(): array
    {
        $this->__ready();
        return [$this->__ts, $this->__us, $this->__zone];
    }
    private static function __make(array $state): static
    {
        $new = (new ReflectionClass(static::class))->newInstanceWithoutConstructor();
        [$new->__ts, $new->__us, $new->__zone] = $state;
        return $new;
    }
    // Move this object, or a copy of it.
    private function __moved(array|false $state): static
    {
        if ($state === false) {
            throw new DateRangeError("Epoch doesn't fit in a PHP integer");
        }
        $target = self::__MUTABLE ? $this : clone $this;
        [$target->__ts, $target->__us, $target->__zone] = $state;
        return $target;
    }
    public static function createFromFormat(string $format, string $datetime, ?DateTimeZone $timezone = null): static|false
    {
        $state = __date_from_format($format, $datetime, $timezone === null ? null : __DateApi::zone($timezone));
        return $state === false ? false : self::__make($state);
    }
    public static function createFromInterface(DateTimeInterface $object): static
    {
        return self::__make($object->__state());
    }
    public static function createFromTimestamp(int|float $timestamp): static
    {
        if (is_float($timestamp)) {
            if (!is_finite($timestamp) || abs($timestamp) > PHP_INT_MAX) {
                throw new DateRangeError(self::class . "::createFromTimestamp(): Argument #1 (\$timestamp) must be a finite number between " . PHP_INT_MIN . " and " . PHP_INT_MAX . ".999999, " . json_encode($timestamp, JSON_PARTIAL_OUTPUT_ON_ERROR) . " given");
            }
            $seconds = (int) floor($timestamp);
            $micros = (int) round(($timestamp - $seconds) * 1000000);
            if ($micros === 1000000) {
                [$seconds, $micros] = [$seconds + 1, 0];
            }
            return self::__make([$seconds, $micros, "1+00:00"]);
        }
        return self::__make([$timestamp, 0, "1+00:00"]);
    }
    public static function getLastErrors(): array|false
    {
        return date_get_last_errors();
    }
    public function format(string $format): string
    {
        $this->__ready();
        return __date_format($format, $this->__ts, $this->__us, $this->__zone);
    }
    public function getTimezone(): DateTimeZone|false
    {
        $this->__ready();
        return new DateTimeZone(substr($this->__zone, 1));
    }
    public function getOffset(): int
    {
        $this->__ready();
        return __date_offset($this->__ts, $this->__zone);
    }
    public function getTimestamp(): int
    {
        $this->__ready();
        return $this->__ts;
    }
    public function getMicrosecond(): int
    {
        $this->__ready();
        return $this->__us;
    }
    public function diff(DateTimeInterface $targetObject, bool $absolute = false): DateInterval
    {
        $this->__ready();
        $span = __date_diff($this->__ts, $this->__us, $this->__zone, ...$targetObject->__state());
        if ($absolute) {
            $span['invert'] = 0;
        }
        return DateInterval::__set_state($span);
    }
    public function modify(string $modifier): static|false
    {
        $this->__ready();
        $state = __date_parse($modifier, $this->__ts, $this->__us, $this->__zone);
        if (is_string($state)) {
            throw new DateMalformedStringException(self::class . "::modify(): Failed to parse time string ($modifier) $state");
        }
        // A zone in the text only says what the text means.
        $state[2] = $this->__zone;
        return $this->__moved($state);
    }
    private function __shift(DateInterval $interval, int $sign): static
    {
        $this->__ready();
        if ($interval->from_string && __date_is_special($interval->date_string)) {
            if ($sign < 0) {
                throw new DateInvalidOperationException(self::class . "::sub(): Only non-special relative time specifications are supported for subtraction");
            }
            return $this->__moved(__date_relative($this->__ts, $this->__us, $this->__zone, $interval->date_string));
        }
        if ($interval->invert) {
            $sign = -$sign;
        }
        $f = (int) round($interval->f * 1000000);
        return $this->__moved(__date_add($this->__ts, $this->__us, $this->__zone, $sign * $interval->y, $sign * $interval->m, $sign * $interval->d, $sign * $interval->h, $sign * $interval->i, $sign * $interval->s, $sign * $f));
    }
    public function add(DateInterval $interval): static
    {
        return $this->__shift($interval, 1);
    }
    public function sub(DateInterval $interval): static
    {
        return $this->__shift($interval, -1);
    }
    public function setTimezone(DateTimeZone $timezone): static
    {
        $this->__ready();
        return $this->__moved([$this->__ts, $this->__us, __DateApi::zone($timezone)]);
    }
    public function setTime(int $hour, int $minute, int $second = 0, int $microsecond = 0): static
    {
        $this->__ready();
        return $this->__moved(__date_set($this->__ts, $this->__us, $this->__zone, null, null, null, $hour, $minute, $second, $microsecond));
    }
    public function setDate(int $year, int $month, int $day): static
    {
        $this->__ready();
        return $this->__moved(__date_set($this->__ts, $this->__us, $this->__zone, $year, $month, $day));
    }
    public function setISODate(int $year, int $week, int $dayOfWeek = 1): static
    {
        $this->__ready();
        return $this->__moved(__date_set_iso($this->__ts, $this->__us, $this->__zone, $year, $week, $dayOfWeek));
    }
    public function setTimestamp(int $timestamp): static
    {
        $this->__ready();
        return $this->__moved([$timestamp, 0, $this->__zone]);
    }
    public function setMicrosecond(int $microsecond): static
    {
        if ($microsecond < 0 || $microsecond > 999999) {
            throw new DateRangeError(self::class . "::setMicrosecond(): Argument #1 (\$microsecond) must be between 0 and 999999, $microsecond given");
        }
        $this->__ready();
        return $this->__moved([$this->__ts, $microsecond, $this->__zone]);
    }
    public function __wakeup(): void
    {
        $this->__ready();
    }
    public function __serialize(): array
    {
        $this->__ready();
        return array_slice($all = get_mangled_object_vars($this), -3) + $all;
    }
    public function __unserialize(array $data): void
    {
        $state = __DateApi::restored($data);
        if ($state === null) {
            throw new Error("Invalid serialization data for " . self::class . " object");
        }
        [$this->__ts, $this->__us, $this->__zone] = $state;
        unset($data['date'], $data['timezone_type'], $data['timezone']);
        __DateApi::members($this, $data);
    }
    public static function __set_state(array $array): static
    {
        $state = __DateApi::restored($array);
        if ($state === null) {
            throw new Error("Invalid serialization data for " . self::class . " object");
        }
        return self::__make($state);
    }
}

class DateTime implements DateTimeInterface
{
    use __DateState;

    private const __MUTABLE = true;

    public static function createFromImmutable(DateTimeImmutable $object): static
    {
        return self::__make($object->__state());
    }
}

class DateTimeImmutable implements DateTimeInterface
{
    use __DateState;

    private const __MUTABLE = false;

    public static function createFromMutable(DateTime $object): static
    {
        return self::__make($object->__state());
    }
}

class DateTimeZone
{
    const AFRICA = 1;
    const AMERICA = 2;
    const ANTARCTICA = 4;
    const ARCTIC = 8;
    const ASIA = 16;
    const ATLANTIC = 32;
    const AUSTRALIA = 64;
    const EUROPE = 128;
    const INDIAN = 256;
    const PACIFIC = 512;
    const UTC = 1024;
    const ALL = 2047;
    const ALL_WITH_BC = 4095;
    const PER_COUNTRY = 4096;

    private ?string $__zone = null;

    public function __construct(string $timezone)
    {
        $zone = __date_zone($timezone);
        if ($zone === false) {
            throw new DateInvalidTimeZoneException("DateTimeZone::__construct(): Unknown or bad timezone ($timezone)");
        }
        if ($zone[0] === '1' && abs(__date_offset(0, $zone)) >= 360000) {
            throw new DateInvalidTimeZoneException("DateTimeZone::__construct(): Timezone offset is out of range ($timezone)");
        }
        $this->__zone = $zone;
    }
    public function __state(): string
    {
        if ($this->__zone === null) {
            throw new DateObjectError("Object of type " . static::class . (static::class === self::class ? "" : " (inheriting DateTimeZone)") . " has not been correctly initialized by calling parent::__construct() in its constructor");
        }
        return $this->__zone;
    }
    public function getName(): string
    {
        return substr($this->__state(), 1);
    }
    public function getOffset(DateTimeInterface $datetime): int
    {
        return __date_offset($datetime->getTimestamp(), $this->__state());
    }
    public function getTransitions(int $timestampBegin = PHP_INT_MIN, int $timestampEnd = 2147483647): array|false
    {
        return __date_transitions($this->__state(), $timestampBegin, $timestampEnd);
    }
    public function getLocation(): array|false
    {
        return __date_location($this->__state());
    }
    public static function listAbbreviations(): array
    {
        throw new Error("DateTimeZone::listAbbreviations() is not implemented by cuaPHP");
    }
    public static function listIdentifiers(int $timezoneGroup = DateTimeZone::ALL, ?string $countryCode = null): array
    {
        return timezone_identifiers_list($timezoneGroup, $countryCode);
    }
    public function __wakeup(): void
    {
        $this->__state();
    }
    public function __serialize(): array
    {
        $this->__state();
        return array_slice($all = get_mangled_object_vars($this), -2) + $all;
    }
    public function __unserialize(array $data): void
    {
        $zone = __DateApi::restoredZone($data);
        if ($zone === null) {
            throw new Error("Invalid serialization data for DateTimeZone object");
        }
        $this->__zone = $zone;
        unset($data['timezone_type'], $data['timezone']);
        __DateApi::members($this, $data);
    }
    public static function __set_state(array $array): DateTimeZone
    {
        $zone = __DateApi::restoredZone($array);
        if ($zone === null) {
            throw new Error("Timezone initialization failed");
        }
        return new DateTimeZone(substr($zone, 1));
    }
}

class DateInterval
{
    public $y;
    public $m;
    public $d;
    public $h;
    public $i;
    public $s;
    public $f;
    public $invert;
    public $days;
    public $from_string;

    public function __construct(string $duration)
    {
        $span = __date_interval($duration);
        if ($span === false) {
            throw new DateMalformedIntervalStringException("Unknown or bad format ($duration)");
        }
        $this->__fill($span);
    }
    private function __fill(array $span): void
    {
        foreach (['y', 'm', 'd', 'h', 'i', 's'] as $name) {
            $this->$name = (int) ($span[$name] ?? 0);
        }
        $this->f = (float) ($span['f'] ?? 0);
        $this->invert = (int) ($span['invert'] ?? 0);
        $days = $span['days'] ?? false;
        $this->days = $days === false ? false : (int) $days;
        $this->from_string = false;
    }
    public static function createFromDateString(string $datetime): DateInterval
    {
        $span = __date_interval_text($datetime);
        if (is_string($span)) {
            throw new DateMalformedIntervalStringException($span);
        }
        $new = new DateInterval('PT0S');
        $new->__fill($span);
        $new->from_string = true;
        $new->date_string = $datetime;
        return $new;
    }
    public function format(string $format): string
    {
        $sign = $this->invert ? '-' : '';
        $micros = (int) round($this->f * 1000000);
        return preg_replace_callback('/%(.?)/s', fn($m) => match ($m[1]) {
            'Y' => sprintf('%02d', $this->y),
            'y' => $this->y,
            'M' => sprintf('%02d', $this->m),
            'm' => $this->m,
            'D' => sprintf('%02d', $this->d),
            'd' => $this->d,
            'H' => sprintf('%02d', $this->h),
            'h' => $this->h,
            'I' => sprintf('%02d', $this->i),
            'i' => $this->i,
            'S' => sprintf('%02d', $this->s),
            's' => $this->s,
            'F' => sprintf('%06d', $micros),
            'f' => $micros,
            'a' => $this->days === false ? '(unknown)' : $this->days,
            'R' => $this->invert ? '-' : '+',
            'r' => $sign,
            '%', '' => '%',
            default => $m[0],
        }, $format);
    }
    public function __wakeup(): void
    {
    }
    public function __serialize(): array
    {
        return get_mangled_object_vars($this);
    }
    public function __unserialize(array $data): void
    {
        if ($data['from_string'] ?? false) {
            $other = self::createFromDateString($data['date_string'] ?? '');
            $this->__fill((array) $other);
            foreach (['y', 'm', 'd', 'h', 'i', 's', 'f'] as $name) {
                $this->$name = $other->$name;
            }
            $this->from_string = true;
            $this->date_string = $other->date_string;
        } else {
            $this->__fill($data);
        }
        $own = ['y', 'm', 'd', 'h', 'i', 's', 'f', 'invert', 'days', 'from_string', 'date_string'];
        __DateApi::members($this, array_diff_key($data, array_flip($own)));
    }
    public static function __set_state(array $array): DateInterval
    {
        $new = new DateInterval('PT0S');
        $new->__unserialize($array);
        return $new;
    }
}

class DatePeriod implements IteratorAggregate
{
    const EXCLUDE_START_DATE = 1;
    const INCLUDE_END_DATE = 2;

    public readonly ?DateTimeInterface $start;
    public readonly ?DateTimeInterface $current;
    public readonly ?DateTimeInterface $end;
    public readonly ?DateInterval $interval;
    public readonly int $recurrences;
    public readonly bool $include_start_date;
    public readonly bool $include_end_date;

    public function __construct($start, $interval = null, $end = null, $options = 0)
    {
        if (is_string($start)) {
            trigger_error('Calling DatePeriod::__construct(string $isostr, int $options = 0) is deprecated, use DatePeriod::createFromISO8601String() instead', E_DEPRECATED);
            [$start, $interval, $end, $options] = [...self::__iso($start, 'DatePeriod::__construct()'), $interval ?? 0];
        }
        if (!$start instanceof DateTimeInterface || !$interval instanceof DateInterval || !(is_int($end) || $end instanceof DateTimeInterface)) {
            throw new TypeError("DatePeriod::__construct() accepts (DateTimeInterface, DateInterval, int [, int]), or (DateTimeInterface, DateInterval, DateTime [, int]), or (string [, int]) as arguments");
        }
        $this->__init($start, $interval, $end, $options);
    }
    private function __init(DateTimeInterface $start, DateInterval $interval, int|DateTimeInterface $end, int $options): void
    {
        if (is_int($end) && $end < 1) {
            throw new DateMalformedPeriodStringException("DatePeriod::__construct(): Recurrence count must be greater or equal to 1 and lower than 2147483639");
        }
        $this->start = clone $start;
        $this->current = null;
        $this->end = is_int($end) ? null : clone $end;
        $this->interval = clone $interval;
        $this->include_start_date = !($options & self::EXCLUDE_START_DATE);
        $this->include_end_date = (bool) ($options & self::INCLUDE_END_DATE);
        $this->recurrences = is_int($end)
            ? $end + (int) $this->include_start_date + (int) $this->include_end_date
            : (int) $this->include_start_date + (int) $this->include_end_date;
    }
    // Start, interval, and end or number of recurrences of `R4/2012-07-01T00:00:00Z/P7D`.
    private static function __iso(string $text, string $where): array
    {
        $count = $start = $interval = $end = null;
        foreach (explode('/', $text) as $part) {
            if (preg_match('/^R(\d+)$/', $part, $m)) {
                $count = (int) $m[1];
            } elseif (($part[0] ?? '') === 'P') {
                try {
                    $interval = new DateInterval($part);
                } catch (DateException) {
                    throw new DateMalformedPeriodStringException("Unknown or bad format ($text)");
                }
            } elseif (preg_match('/^\d{4}-?\d\d-?\d\dT\d\d:?\d\d:?\d\dZ$/', $part)) {
                $date = new DateTime($part, new DateTimeZone('UTC'));
                $start === null ? $start = $date : $end = $date;
            } else {
                throw new DateMalformedPeriodStringException("Unknown or bad format ($text)");
            }
        }
        foreach (['a start date' => $start, 'an interval' => $interval, 'an end date or a recurrence count' => $end ?? $count] as $what => $value) {
            if ($value === null) {
                throw new DateMalformedPeriodStringException("$where: ISO interval must contain $what, \"$text\" given");
            }
        }
        return [$start, $interval, $end ?? $count];
    }
    public static function createFromISO8601String(string $specification, int $options = 0): static
    {
        [$start, $interval, $end] = self::__iso($specification, 'DatePeriod::createFromISO8601String()');
        $new = (new ReflectionClass(static::class))->newInstanceWithoutConstructor();
        $new->__init($start, $interval, $end, $options);
        return $new;
    }
    public function getStartDate(): DateTimeInterface
    {
        return clone $this->start;
    }
    public function getEndDate(): ?DateTimeInterface
    {
        return $this->end === null ? null : clone $this->end;
    }
    public function getDateInterval(): DateInterval
    {
        return clone $this->interval;
    }
    public function getRecurrences(): ?int
    {
        $n = $this->recurrences - (int) $this->include_start_date - (int) $this->include_end_date;
        return $this->end !== null || $n === 0 ? null : $n;
    }
    public function getIterator(): Iterator
    {
        return (function () {
            // Mutable dates must not change under the caller's hands, nor the caller change them.
            $at = DateTimeImmutable::createFromInterface($this->start);
            $class = get_class($this->start);
            $key = 0;
            for ($i = 0; ; $i++) {
                if ($this->end !== null
                    ? ($this->include_end_date ? $at > $this->end : $at >= $this->end)
                    : $i >= $this->recurrences + (int) !$this->include_start_date) {
                    return;
                }
                if ($i > 0 || $this->include_start_date) {
                    yield $key++ => $class::createFromInterface($at);
                }
                $at = $at->add($this->interval);
            }
        })();
    }
    public function __wakeup(): void
    {
    }
    public function __serialize(): array
    {
        return get_mangled_object_vars($this);
    }
    public function __unserialize(array $data): void
    {
        foreach (['start', 'current', 'end', 'interval', 'recurrences', 'include_start_date', 'include_end_date'] as $name) {
            if (!array_key_exists($name, $data)) {
                throw new Error("Invalid serialization data for DatePeriod object");
            }
            $this->$name = $data[$name];
        }
    }
    public static function __set_state(array $array): DatePeriod
    {
        $new = (new ReflectionClass(DatePeriod::class))->newInstanceWithoutConstructor();
        $new->__unserialize($array);
        return $new;
    }
}

// The procedural functions, and helpers of the classes.
final class __DateApi
{
    static function zone(DateTimeZone $zone): string
    {
        return $zone->__state();
    }
    static function restoredZone(array $data): ?string
    {
        $type = $data['timezone_type'] ?? null;
        $name = $data['timezone'] ?? null;
        if (!is_int($type) || !is_string($name)) {
            return null;
        }
        $zone = __date_zone($name);
        return $zone !== false && $zone[0] === (string) $type ? $zone : null;
    }
    static function restored(array $data): ?array
    {
        $zone = self::restoredZone($data);
        if ($zone === null || !is_string($data['date'] ?? null)) {
            return null;
        }
        $state = __date_parse($data['date'], 0, 0, $zone);
        return is_string($state) ? null : $state;
    }
    // Properties of subclasses in serialized data.
    static function members(object $object, array $data): void
    {
        foreach ($data as $name => $value) {
            $scope = get_class($object);
            $name = (string) $name;
            if ($name !== '' && $name[0] === "\0") {
                [, $class, $name] = explode("\0", $name, 3);
                $scope = $class === '*' ? $scope : $class;
            }
            if (str_starts_with($name, '__')) {
                continue;
            }
            $set = function () use ($name, $value) {
                $this->$name = $value;
            };
            $set->bindTo($object, $scope)();
        }
    }
    private static function make(callable $make): mixed
    {
        try {
            return $make();
        } catch (DateMalformedStringException) {
            return false;
        }
    }
    static function date_create(string $datetime = "now", ?DateTimeZone $timezone = null): DateTime|false
    {
        return self::make(fn() => new DateTime($datetime, $timezone));
    }
    static function date_create_immutable(string $datetime = "now", ?DateTimeZone $timezone = null): DateTimeImmutable|false
    {
        return self::make(fn() => new DateTimeImmutable($datetime, $timezone));
    }
    static function date_create_from_format(string $format, string $datetime, ?DateTimeZone $timezone = null): DateTime|false
    {
        return DateTime::createFromFormat($format, $datetime, $timezone);
    }
    static function date_create_immutable_from_format(string $format, string $datetime, ?DateTimeZone $timezone = null): DateTimeImmutable|false
    {
        return DateTimeImmutable::createFromFormat($format, $datetime, $timezone);
    }
    static function date_format(DateTimeInterface $object, string $format): string
    {
        return $object->format($format);
    }
    static function date_modify(DateTime $object, string $modifier): DateTime|false
    {
        try {
            return $object->modify($modifier);
        } catch (DateMalformedStringException $e) {
            trigger_error(str_replace('DateTime::modify()', 'date_modify()', $e->getMessage()), E_WARNING);
            return false;
        }
    }
    static function date_add(DateTime $object, DateInterval $interval): DateTime
    {
        return $object->add($interval);
    }
    static function date_sub(DateTime $object, DateInterval $interval): DateTime
    {
        try {
            return $object->sub($interval);
        } catch (DateInvalidOperationException $e) {
            trigger_error(str_replace('DateTime::sub()', 'date_sub()', $e->getMessage()), E_WARNING);
            return $object;
        }
    }
    static function date_diff(DateTimeInterface $a, DateTimeInterface $b, bool $absolute = false): DateInterval
    {
        return $a->diff($b, $absolute);
    }
    static function date_timezone_get(DateTimeInterface $object): DateTimeZone|false
    {
        return $object->getTimezone();
    }
    static function date_timezone_set(DateTime $object, DateTimeZone $timezone): DateTime
    {
        return $object->setTimezone($timezone);
    }
    static function date_offset_get(DateTimeInterface $object): int
    {
        return $object->getOffset();
    }
    static function date_time_set(DateTime $object, int $hour, int $minute, int $second = 0, int $microsecond = 0): DateTime
    {
        return $object->setTime($hour, $minute, $second, $microsecond);
    }
    static function date_date_set(DateTime $object, int $year, int $month, int $day): DateTime
    {
        return $object->setDate($year, $month, $day);
    }
    static function date_isodate_set(DateTime $object, int $year, int $week, int $dayOfWeek = 1): DateTime
    {
        return $object->setISODate($year, $week, $dayOfWeek);
    }
    static function date_timestamp_set(DateTime $object, int $timestamp): DateTime
    {
        return $object->setTimestamp($timestamp);
    }
    static function date_timestamp_get(DateTimeInterface $object): int
    {
        return $object->getTimestamp();
    }
    static function date_interval_create_from_date_string(string $datetime): DateInterval|false
    {
        try {
            return DateInterval::createFromDateString($datetime);
        } catch (DateMalformedIntervalStringException $e) {
            trigger_error("date_interval_create_from_date_string(): " . $e->getMessage(), E_WARNING);
            return false;
        }
    }
    static function date_interval_format(DateInterval $object, string $format): string
    {
        return $object->format($format);
    }
    static function timezone_open(string $timezone): DateTimeZone|false
    {
        try {
            return new DateTimeZone($timezone);
        } catch (DateInvalidTimeZoneException $e) {
            trigger_error(str_replace('DateTimeZone::__construct()', 'timezone_open()', $e->getMessage()), E_WARNING);
            return false;
        }
    }
    static function timezone_name_get(DateTimeZone $object): string
    {
        return $object->getName();
    }
    static function timezone_offset_get(DateTimeZone $object, DateTimeInterface $datetime): int
    {
        return $object->getOffset($datetime);
    }
    static function timezone_transitions_get(DateTimeZone $object, int $timestampBegin = PHP_INT_MIN, int $timestampEnd = 2147483647): array|false
    {
        return $object->getTransitions($timestampBegin, $timestampEnd);
    }
    static function timezone_location_get(DateTimeZone $object): array|false
    {
        return $object->getLocation();
    }
}

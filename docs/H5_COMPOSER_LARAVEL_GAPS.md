# H5 Ecosystem Gap Report: Composer 2.9.5 & Laravel 13 `artisan`

> **Historical report.** It describes the state at the end of this milestone. Many of the gaps it lists have since been closed. The current state is in [COMPATIBILITY.md](../COMPATIBILITY.md) and [MIGRATION.md](MIGRATION.md).

> **Policy:** PHPX never fakes `extension_loaded()` or stubs missing language/extension surfaces. `phpx -m` strictly reports only implemented built-in modules (`Core`, `json`, `Reflection`, `SPL`, `standard`).

## 1. Delivered in Milestone H5

- **Modern PHP 8.x Language Features:** Backed & unit `enum` (`::cases()`, `::from()`, `::tryFrom()`, `ValueError`, enum methods), `readonly` classes & properties with immutability enforcement, constructor property promotion, union types (`T1|T2`), PHP 8 attributes (`#[Attr(...)]`) on classes/methods/properties/parameters/functions, `match` (strict `===`, `UnhandledMatchError`), null coalescing (`??`), nullsafe operator (`?->` with short-circuiting), and arrow functions (`fn(...) => expr` with automatic by-value capture).
- **Reflection API:** `ReflectionClass`, `ReflectionMethod`, `ReflectionProperty`, `ReflectionParameter`, `ReflectionNamedType`, and `ReflectionAttribute` (including `newInstance()`, `newInstanceArgs()`, `invoke()`, `invokeArgs()`).
- **Pure-Rust JSON (`src/json.rs`):** RFC 8259 `json_encode` / `json_decode` supporting `JSON_PRETTY_PRINT`, `JSON_UNESCAPED_SLASHES`, `JSON_UNESCAPED_UNICODE`, `JSON_THROW_ON_ERROR`, `JsonException`, `stdClass` vs associative arrays, and `array_is_list`.
- **SPL & Streams:** `stdClass`, `ArrayObject`, `SplStack`, `SplQueue`, `fopen`/`fread`/`fwrite`/`feof`/`fclose`/`stream_get_contents`, `file_get_contents`/`file_put_contents`, and core string/array/introspection functions.
- **PHP-Compatible CLI:** `-r`, `-f`, `-n`, `-d`, `-v`, `-m`, `-c`, `--`, `$argv`, `$argc`, `$_SERVER['argv']`/`$_SERVER['argc']`.
- **Verified Real CLI Workload:** Reflection + Attributes dependency-injection container CLI application auto-wiring `readonly` constructor dependencies and emitting JSON without Zend.

## 2. Exact Remaining Gaps for Unmodified Composer 2.9.5

Running an unmodified `composer.phar` (2.9.5) requires the following subsystems not yet implemented in PHPX:

| Category | Missing Capabilities | Priority |
|---|---|---|
| Packaging / Archive | `ext-phar` (`.phar` archive reader & `Phar::mapPhar`, `phar://` stream wrapper) | Required for `.phar` entry |
| Compression / Crypto | `ext-zlib` (`gzinflate`/`gzdecode`), `ext-openssl` (TLS HTTPS downloads, signature verify), `ext-hash` (`hash`, `hash_file`, `hash_equals`) | Required for package download & integrity |
| Regex & Text | `ext-pcre` (`preg_match`, `preg_match_all`, `preg_replace`, `preg_replace_callback`, `preg_split`), `ext-mbstring`, `ext-ctype` | Required by Symfony Console & Semver |
| Process / IO | `proc_open`, `proc_close`, `stream_select`, `php://stdout`/`php://stderr`/`php://memory`, `ob_start`/`ob_get_clean`, `pcntl`/signals | Required by Composer CLI & Symfony Console |
| Language & Engine Hooks | Anonymous classes (`new class { ... }`), `ArrayAccess` / `Iterator` / `IteratorAggregate` / `Countable` / `Stringable` / `JsonSerializable` native engine dispatch, `global $var`, `static $var` inside functions, `list(...)` / `[ $a, $b ] = ...` destructuring, `...$args` argument unpacking, `??=`, `?:`, bitwise ops, `const` in namespaces, `declare(ticks=...)` | Required by Composer / Symfony internals |

## 3. Exact Remaining Gaps for Unmodified Laravel 13 `artisan`

Laravel 13 (`laravel/framework` 13.x on PHP 8.3+/8.5) additionally requires:

| Category | Missing Capabilities |
|---|---|
| Required PHP Extensions | `ext-ctype`, `ext-curl`, `ext-dom`, `ext-fileinfo`, `ext-filter`, `ext-hash`, `ext-mbstring`, `ext-openssl`, `ext-pcre`, `ext-pdo` (addressed in H6 for SQLite & PostgreSQL), `ext-session` (HTTP session store addressed in H6), `ext-tokenizer`, `ext-xml` |
| Date & Time | `DateTime`, `DateTimeImmutable`, `DateTimeZone`, `DateInterval` (required by Carbon) |
| Engine Features | `Closure::bind` / `Closure::bindTo` / `Closure::fromCallable`, first-class callable syntax (`strlen(...)`), `ReflectionFunction`, `ReflectionUnionType`, `set_error_handler`, `set_exception_handler`, `register_shutdown_function`, `spl_object_id`/`spl_object_hash`, `class_uses`/`class_parents`/`class_implements`, `serialize`/`unserialize`, `trait` conflict resolution (`insteadof`/`as`), `static` local variables, `global` keyword |

## 4. Path Forward

- **Milestone H6** delivers the clean per-request Classic HTTP server (`phpx serve`), superglobals (`$_GET`, `$_POST`, `$_SERVER`, `$_COOKIE`, `$_SESSION`), `header()`/`http_response_code()`/multi-`Set-Cookie`, and real transactional `PDO` (SQLite + PostgreSQL), validated by running the flagship Invoice HTTP application on both PHP 8.5.14 and PHPX.
- Subsequent post-H6 milestones will progressively close the `ext-pcre`, `ext-mbstring`, `ext-hash`, `DateTimeImmutable`, engine interface hooks (`ArrayAccess`/`IteratorAggregate`/`JsonSerializable`), and remaining extensions needed to boot unmodified Composer and Laravel 13 without compromises.

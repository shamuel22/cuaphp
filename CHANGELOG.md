# Changelog

All notable changes to cuaPHP (formerly PHPX) will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and cuaPHP adheres to independent [Semantic Versioning](https://semver.org/) (separate from the target PHP version).

## [Unreleased]

## [0.1.0] - 2026-12-28

First stable release of **cuaPHP** (`cphp`) for its declared profile: **PHP 8.5 command-line scripts and the classic supervised HTTP service (`cphp serve`) on Linux x86-64**. No PHP language semantics changed from `0.1.0-rc.5`; this release graduates `0.1.0-rc.5` after completing the full 24-hour soak test and clean PHP-less second-machine verification.

### Verified for Stable (`0.1.0`)
- **24-hour supervised HTTP soak on clean PHP-less Ubuntu 24.04 (`reports/v0.1.0-soak-24h.json`):** `passed: true`, **0 failures**, **12,016,983 requests** across 3 workers (mixed pages, SQLite transactions, sessions, disconnects, `32M` OOMs, `2s` infinite loops), **1,191 `SIGKILL` worker kills**, **1,194 `SIGHUP` deployments**, **1,193 rollbacks**, exact write integrity (`2,403,463` acknowledged writes present once, `480,222` refused absent, 0 duplicates), bounded memory (**−109 KiB** tree growth / **+24 KiB** supervisor growth over 24 hours; 65.2 MiB cgroup peak, 0 B swap), and clean `SIGTERM` exit 0.
- **Second-machine clean build (Ubuntu 24.04.5 LTS, no PHP installed):** `cargo fmt`, `cargo clippy -- -D warnings`, **209/209** workspace tests passing in both debug and release, verified zero-`libphp` binary execution under `env -i`.
- **Compatibility & parity:** **20/20** Stage 4 differential cases, **10/10** Invoice HTTP/PDO parity checks across both `cphp -S` and `cphp serve`, all **7** H8 optimization combinations (`off`, `code-cache`, `preload`, `bootstrap`, `snapshot`, `all`), and **6,752 / 14,069** frozen official PHP 8.5.14 PHPT tests passing.
- **Security posture:** `#![forbid(unsafe_code)]` in core `src/`, 5 audited FFI boundary crates (`crates/cuaphp-*`), 0 open critical, high, or medium findings from the AI-assisted security audit (`SECURITY.md`; remaining low-severity items deferred to `0.2.0`; no third-party human audit yet).

## [0.1.0-rc.5] - 2026-12-23

Project identity release before `0.1.0`: **PHPX is now cuaPHP**, with Rust package `cuaphp`, CLI binary `cphp`, and the Hispaniolan cuckoo (*cúa*) mascot. No PHP language semantics changed from `0.1.0-rc.4`.

### Changed
- **Renamed project, repository, package, crates, and CLI:** `PHPX` → `cuaPHP`, repository `shamuel22/phpx` → `shamuel22/cuaphp`, Cargo package `phpx` → `cuaphp`, CLI binary `phpx` → `cphp` (`cphp.exe` on Windows), and audited FFI boundary crates `crates/cuaphp-{openssl,os,pcre2,pdo-sqlite,zlib}`.
- **Updated runtime identifiers:** default session cookie `PHPXSESSID` → `CPHPSESSID`, default session temp dir `/tmp/cuaphp_sessions_<uid>`, optional worker response header `X-PHPX-Worker` → `X-CuaPHP-Worker`, `Server: cuaPHP/<ver>`, bytecode cache extension `.cphpc` (magic `CUAPHP\r\n`), and updated `phpinfo()` & README mascot (`assets/logo.png`, `assets/logo-phpinfo.png`).

### Fixed
- `tools/soak/soak.py`: catch `ProcessLookupError` in the fault-injection thread when a worker retires under `--max-requests` right before `SIGKILL`, so 24-hour soak fault injection never stops prematurely.

## [0.1.0-rc.4] - 2026-12-23

A security release closing the final cross-component audit pass on `0.1.0-rc.3` (two medium-severity defects — including a correction to `0.1.0-rc.3`'s text-search note, which did not cover `str_replace()` / `str_ireplace()` — plus ten low-severity memory, DoS, and data-exposure fixes). Upgrade from `0.1.0-rc.3`. It is still not a stable release: the 24-hour soak of this exact binary has not completed yet.

### Security
- `str_replace()` and `str_ireplace()` take linear time whatever the text, and check the time limit. `0.1.0-rc.3` had fixed the other searches, but not these.
- Searching, sorting, and comparing many references to one long string checks the time limit.
- `similar_text()` and `levenshtein()` check the time limit. Comparing a long text with many short ones no longer reads all of it each time to see whether it is a number.
- The compiled regular expressions that a worker keeps take at most 8 MiB. No limit counted them.
- Formatting a long chain of exceptions (`Throwable::__toString()` and uncaught exception reporting) takes linear time and respects `memory_limit` instead of aborting the worker process.
- Copying large strings across variables, arrays, properties, calls, CoW array separation, and object cloning checks memory limits before allocating, and `ini_set()` / `ini_restore()` refuse to lower `memory_limit` below current memory usage with PHP's warning instead of aborting the worker.
- Unknown PDO driver errors report `"could not find driver"` without echoing the DSN (which may contain a password), matching PHP.
- `isset()`, `empty()`, and `unset()` with NUL-prefixed property names no longer reach private or `readonly` parent properties (`unset` throws `Error: Cannot access property starting with "\0"`, matching PHP).

### Fixed
- With `--snapshot`, `max_execution_time` set by the bootstrap file is enforced. In `0.1.0-rc.3`, once that time had passed, the script went on, and comparing arrays could throw "Nesting level too deep" by mistake.
- `fprintf()` and `vfprintf()` with an array or object in place of the stream could end the process.
- `gzencode()`, `gzcompress()`, and `gzdeflate()` shrink their output buffers instead of retaining the full uncompressed input capacity, and `gzdecode()` / `gzuncompress()` / `gzinflate()` reliably raise PHP's fatal memory error when stopping at `memory_limit`.
- Documented `--session-dir` in `docs/SERVICE.md` for multi-user hosts and clarified `session_id()` behavior under `session.use_strict_mode` in `docs/MIGRATION.md`.

## [0.1.0-rc.3] - 2026-12-23

A security release. Upgrade from `0.1.0-rc.2`, which stays vulnerable to the defects below. They were the 43 medium-severity findings of the [security audit](SECURITY.md#security-audit-of-the-engine) of `0.1.0-rc.1`; findings of low severity remain open. Changes that may need yours are in bold. It is still not a stable release: the 24-hour soak has not been run.

### Security
- In the restricted profile, `--preload`, `--bootstrap`, and `--router` make only the named file readable. They used to open its whole directory to every script, without saying so. **If such a file includes others outside the document root, list them with `--allow-read`.**
- In the restricted profile, file functions act on the file or directory that was checked, which PHPX now holds open. They used to resolve the path a second time, so that a link exchanged in between could lead outside the allowlist.
- In the restricted profile, a SQLite connection reaches its database and the side files of that database (`-journal`, `-wal`, `-shm`), and no other named file, whatever a journal says. It does not follow links, and stays in the directory that was checked. This needs SQLite 3.31 or later. `PRAGMA database_list` now shows a path below `/proc/self/fd`.
- SQLite connections refuse the pragmas that change the whole process, and so later requests of the same worker: `hard_heap_limit`, `soft_heap_limit`, `temp_store_directory`, and `data_store_directory`. This applies to both profiles.
- Parameters of built-in functions that named arguments skip have their default value. They used to be null when the arguments came from an unpacked array, so that `htmlspecialchars(...['string' => $s, 'double_encode' => false])` did not escape quotes.
- `$$name` never reaches the global scope, whatever `$name` contains.
- Autoloaders are only asked for valid class names, as in PHP. Others, such as `../../file`, used to reach them, and from there `include`.
- Request headers whose names contain `_` are dropped, because `X_Real_IP` and `X-Real-IP` have the same key in `$_SERVER`. **Clients of an application that reads such a header must send it with `-`.** Header lines without a colon, with a space before it, or with an invalid name are answered with 400.
- Stack traces hide what PHP hides: the PDO password and the secrets given to `password_hash()`, `password_verify()`, `hash_hmac()`, `hash_pbkdf2()`, and `hash_equals()`. They also hide `#[SensitiveParameter]` arguments of calls that fail before the function starts.
- `unserialize()`: data can no longer set the internal state of SPL classes, and `SplFileInfo`, its subclasses, and `WeakMap` are refused, as in PHP. Class names must be valid. A reference into a replaced value no longer ends the process, repeated keys no longer take quadratic time, and time limits apply.
- PostgreSQL: the client refuses a server that changes the authentication method half-way or skips the proof that SCRAM requires. **It sends the password in clear text only over a verified TLS connection or to the same machine; `require_auth=password` allows it elsewhere.** The option `require_auth` of libpq is available.
- PostgreSQL: `sslmode=require` with `sslrootcert` verifies the certificate, as in libpq. Connection strings follow libpq's grammar, with spaces around `=` and quoted values. **Options that PHPX does not support are errors.** They used to be ignored, even if they were about security.
- PostgreSQL: `PDO::quote()` follows the `standard_conforming_strings` of the server.
- PostgreSQL: **`sslmode=verify-ca` without `sslrootcert` is an error**, as in libpq. It used to accept a certificate from any public authority, for any host.
- Time limits apply within built-in functions: comparisons of nested arrays and objects, regular expressions, `array_udiff()` and its relatives, `usort()` with a built-in callback, `hash_pbkdf2()`, and `strtr()`. Such a call used to run to its end, however long that took.
- Searches for text, in `str_contains()`, `strpos()`, `explode()`, `mb_strpos()`, and others, take linear time whatever the text. So do time zone names in dates. Writing to the offsets of a long string no longer copies it. `hash_pbkdf2()` digests a long password once instead of in every round.
- `memory_limit` applies while `file()`, `str_getcsv()`, `fgetcsv()`, `str_word_count()`, `preg_split()`, `preg_match_all()`, and `pack()` build their results. The process used to end instead, and with it the worker.
- `parse_str()` accepts `max_input_vars` variables, with PHP's warning for more.
- `strip_tags()` leaves `<` and `>` out of the tags it keeps, as PHP does. A tag nested in an allowed one, or in its quotes, used to get through: with `<b>` allowed, `<b <script>…</script>>` kept the script.
- Numeric strings beyond 64 bits are compared as text if they are the same as floats, as in PHP. `'100000000000000000000' == '100000000000000000001'` used to be true.
- `header()` refuses to go beyond 256 KiB of response headers, with a warning, and ignores a status outside 100–999. Both used to end the worker.
- In the restricted profile, `ini_set()` and `set_time_limit()` cannot raise `memory_limit` and `max_execution_time` above what the operator configured, or remove them, and starting the time again does not add to it. **They return false with a warning.** Lower limits are allowed. The classic profile behaves like PHP.
- The service holds at most 256 MiB of request bodies at a time (`--max-bodies`) and answers 503 beyond that. It keeps one copy of a body that waits for a worker instead of two.

### Fixed
- `fgetcsv()` cuts the first line at its `$length`, and only a quote at the start of a field encloses it. A quote within a field, as in `5" pipe`, used to join the line with the next one. A line break alone is a row with one null in `str_getcsv()` too.
- `call_user_func_array()` passes string keys as named arguments. It used to pass all by position.
- `unserialize()` accepts `r:` only for objects, as PHP does, and does not ask autoloaders for built-in classes.
- In the restricted profile, `symlink()` resolves a relative target from the directory of the link, as the operating system does.

## [0.1.0-rc.2] - 2026-12-23

A security release. Upgrade from `0.1.0-rc.1`, which stays vulnerable to the four defects below. It is still not a stable release: the 24-hour soak has not been completed, and medium-severity findings of the audit remain open ([SECURITY.md](SECURITY.md#security-audit-of-the-engine)).

### Fixed
- Embed the public-domain IANA `2026f` main-format time zone database (`src/date/tzdb.zlib`, built by `tools/tzdb/build_tzdb.py`) so `date` / `DateTimeZone` match PHP 8.5 consistently across Linux distributions (closing the Ubuntu 24.04 rearguard `tzdata` `Africa/Casablanca` DST discrepancy caught during clean second-machine verification) and run even without host `/usr/share/zoneinfo`.

### Security
Fixes for the four high-severity findings of the [security audit](SECURITY.md#security-audit-of-the-engine) of `0.1.0-rc.1`, which was made with AI models. Each has a regression test:
- A time zone offset with non-ASCII bytes is now an ordinary invalid zone. It used to end the process, and with it the HTTP worker.
- The HTTP request line must be exactly `method target version`, separated by single spaces and in visible ASCII; anything else is answered with 400, and an unknown HTTP version with 505. It used to be split on any Unicode whitespace, so that a request could name another script than the one a reverse proxy had checked. Clients must percent-encode non-ASCII characters in URLs.
- User code that runs while `$_SESSION` is encoded or decoded can no longer redirect the session's files. Only a valid session ID can name a file, and data is written only while the session that was locked is still open.
- SQLite connections refuse `fts3_tokenizer()`, which works with raw pointers. Full-text search is not affected.

## [0.1.0-rc.1] - 2026-12-22

The first release candidate, for PHP 8.5 command-line scripts and the supervised HTTP service on Linux x86-64. What it supports and what it does not is in [COMPATIBILITY.md](COMPATIBILITY.md) and [docs/MIGRATION.md](docs/MIGRATION.md). It is not a stable release: the 24-hour soak has not been run.

### Added
- Initial repository structure with English-default `README.md`, Spanish `README.es.md`, and PHPX pangolin mascot (`assets/logo.png`).
- MIT `LICENSE`, `STATUS.md`, `COMPATIBILITY.md`, `CONTRIBUTING.md`, `SECURITY.md`, and GitHub Issue templates.
- Differential compatibility harness and 20 staged PHP test cases under `tools/compat/`.
- Certified PHP `8.5.14` reference captures (`reports/ref-8.5.14-stage1-initial.json`, `reports/ref-8.5.14-stage4-initial.json`).
- `docs/adr/ADR-001-core-architecture-and-reuse.md` recording empirical candidate engine evaluation and clean-room safe-Rust core decision.
- H1 clean-room safe-Rust core (`#![forbid(unsafe_code)]`): `source`, byte-safe `syntax` (lexer + Pratt parser), `compiler`, verified register `bytecode`, `value`, `vm` (with step budget), `host`, and thin `phpx` CLI passing Stage 1 (`3/3 PASS` vs PHP `8.5.14`) and PHP-less execution checks.
- GitHub Actions CI workflow (`.github/workflows/ci.yml`) enforcing `rustfmt`, `clippy -D warnings`, debug/release tests, comparator self-tests, and PHP-less binary verification.
- H2 control flow, scalar semantics, and diagnostics: PHP 8.5 loose/strict comparison (`==`, `===`, `<`, `<=`, `>`, `>=`), short-circuit `&&`/`||`, `++`/`--`, compound assignments, `if`/`elseif`/`else`, `while`, `do-while`, `for`, `switch`, `break`/`continue`, `exit()`/`die()`, `var_dump()`, `@` suppression, undefined-variable warnings (`9/9` Stage 2 PASS), and strict partial `TEST/FILE/EXPECT` PHPT runner (`6/6` official `php-src` `190cfe45` `tests/lang/001-006.phpt` PASS).
- H3 data structures, references, functions, closures, and exceptions: generational refcounted `Heap`, ordered `PhpArray` (canonical key coercion, insertion order, tombstones), CoW separation preserving inner `&` aliases (`3_12_alias_in_copy.php`), `foreach` by-value and by-ref (`3_13_foreach_alias.php`), `unset()`, multi-function register VM, closures (`use ($a, &$b)`), named/default/by-ref/variadic params, per-unit `declare(strict_types=1)`, `try`/`catch`/`finally` unwinding + `TypeError`, `print_r()`, `count()`, `strlen()`, zero-leak memory pressure test, **16/16** Stage 3 PASS, and **10/10** official `php-src` PHPT PASS.
- H4 OOP, autoloading, generators, and cycle GC: classes, interfaces, traits, inheritance, `self`/`parent`/`static` (LSB), `public`/`protected`/`private` visibility, `clone` + `__clone`, deterministic refcount-triggered `__destruct()` with immediate statement-temporary release, mark-and-sweep cycle collector (`gc_collect_cycles()`), `WeakReference`, namespaces + `use` FQN resolution, `include`/`require`/`_once`, `spl_autoload_register`, suspendable generators (`yield`, `send`, `foreach`, `finally` on `unset`), PSR-4 autoload mini-library running without Zend, and **20/20** Stage 4 differential PASS vs PHP `8.5.14`.
- H5 modern PHP 8.5, Reflection, JSON, SPL, streams, and CLI apps: backed/unit `enum` (`cases`/`from`/`tryFrom`/`ValueError`), `readonly` classes & properties, constructor property promotion, union types, PHP 8 attributes (`#[...]`), `match` (`UnhandledMatchError`), `??`, `?->` short-circuiting, arrow functions (`fn`), `ReflectionClass`/`ReflectionMethod`/`ReflectionProperty`/`ReflectionParameter`/`ReflectionNamedType`/`ReflectionAttribute`, pure-Rust RFC 8259 `json_encode`/`json_decode` + `JsonException`, SPL (`ArrayObject`, `SplStack`, `SplQueue`), file streams, PHP-compatible CLI flags (`-r`, `-f`, `-n`, `-d`, `-v`, `-m`, `--`, `$argv`, `$argc`), official `php-src/run-tests.php` (`10/10 PASS`), Reflection + Attributes DI CLI application, and honest `docs/H5_COMPOSER_LARAVEL_GAPS.md`.
- H6 Classic HTTP runtime, PDO (SQLite & PostgreSQL), and transactional Invoice reference app: per-request isolated HTTP/1.1 server (`phpx serve` and `phpx -S`), superglobals (`$_GET`, `$_POST`, `$_COOKIE`, `$_REQUEST`, `$_SERVER`, `$_SESSION`), `php://input`, `header()`, `http_response_code()`, multi-`Set-Cookie` without folding, file-backed sessions (`session_start`/`session_id`/`session_destroy`), audited minimal `libsqlite3` FFI boundary crate (`crates/phpx-pdo-sqlite`) preserving core `#![forbid(unsafe_code)]`, pure safe-Rust PostgreSQL v3.0 wire protocol client (`src/pdo_pgsql.rs`), `PDO`/`PDOStatement`/`PDOException` with SQLSTATE codes, unmodified reference Invoice app (`examples/invoice-app/public/index.php`) passing **10/10** differential HTTP/PDO checks vs PHP `8.5.14` (`reports/h6-invoice-parity.json`) and all **5/5** Brief §8 scenarios including real PostgreSQL 18 concurrent `SELECT ... FOR UPDATE` contention and non-retried `08006` COMMIT-drop handling (`docs/H6_HTTP_PDO_AND_LARAVEL_STATUS.md`).
- Composer/Laravel core extensions & Claude Opus P0 security/soundness hardening: added `ext-pcre` (audited `crates/phpx-pcre2` linking `libpcre2-8`), `ext-zlib` (audited `crates/phpx-zlib` linking `libz`), `ext-hash` (pure safe-Rust SHA-256/SHA-512/SHA-1/MD5/CRC32/HMAC/CSPRNG `random_bytes`/`random_int`), `ext-date` (`DateTimeImmutable`/`DateTime`/`DateTimeZone`/`DateInterval`/`date`/`strtotime`), `ext-ctype`, `ext-mbstring`, `ext-filter`, `ext-tokenizer`, `ext-fileinfo`, `ext-xml`/`DOMDocument`, output buffering (`ob_*`), `ArrayAccess`/`Countable`/`__toString`/`JsonSerializable`/`__invoke`/`IteratorAggregate` engine hooks, type casts, bitwise/power/spaceship/Elvis/`??=` operators, heredoc/nowdoc, and shebang support; fixed all P0 security & soundness findings from independent Claude Opus audit (HTTP path traversal, `.env`/non-PHP execution, `Content-Length` DoS, CRLF header splitting, CSPRNG session IDs & fixation protection, `exit()` propagation across callbacks, GC root completeness & release generation checks, SQLite FFI `c_int::try_from` length guard, PDO UTF-8 SQL scanner & `HY093` missing-bind errors, `json_encode` visibility filtering, static visibility, array CoW ref unwrapping, and `LogicException` hierarchy; `42/42` release tests PASS).
- Built-in `phpinfo()` (`INFO_GENERAL`..`INFO_ALL`) supporting CLI plain-text and HTTP HTML output with `ob_*` capture, embedded PHPX logo, honest loaded-module table, and strict HTML escaping on live request variables (`src/phpinfo.rs`, `examples/phpinfo/index.php`, `tests/phpinfo.rs`).
- Remaining engine & PDO contracts (`tests/h7_remaining_contracts.rs`, zero-leak heap checks): user classes extending `Exception`/`RuntimeException` (custom constructors with `parent::__construct`, `instanceof`, `previous` chaining, native callbacks, and `Generator::throw()`), shared variable scope in `include`/`require` (including `$this` in method includes) + `global $x`, array destructuring (`[$a, $b] = ...`, `list(...)`, keyed, skipped, nested), argument unpacking (`...$args` across user calls, constructors, built-ins, named keys, and generators), property array append & nested writes (`$this->items[] = $x`, `$obj->map['k'][] = $v`), user `Iterator`/`IteratorAggregate` objects in `foreach`, `PDOStatement::bindParam()` by reference, pure safe-Rust PostgreSQL SCRAM-SHA-256 & MD5 authentication, and real PostgreSQL TLS (`sslmode=require`/`verify-ca`/`verify-full`, `sslrootcert`) via minimal audited `crates/phpx-openssl` preserving core `#![forbid(unsafe_code)]`.

- H7 supervised service (`docs/SERVICE.md`, ADR-002): `phpx serve` runs a supervisor with worker processes, one request at a time per worker, a bounded first-come queue, crash containment without retries, worker retirement, restart rate limiting, graceful drain, and reload with pre-flight check and rollback.
- Independent budgets for memory, CPU time, elapsed time, call depth, and open streams. Sleeps, SQLite statements and lock waits, and PostgreSQL I/O end at the elapsed-time deadline.
- Restricted capability profile (`--profile=restricted`, `--allow-read`, `--allow-write`, `--allow-net`, `--allow-env`).
- Working `ini_set()`/`-d` directives, `set_error_handler()`, `set_exception_handler()`, `set_time_limit()`, `eval()`, `ignore_user_abort()`, `connection_aborted()`, automatic cycle collection, and signature-checked built-in functions (`src/native.rs`).
- Expressions in strings and heredocs (`"{$a->b['c']}"`, `"$a[0]"`, `"${x}"`), `\u{...}` escapes, and nested query variables (`a[b][]=1`).
- Language: alternative control-structure syntax, `declare` blocks, `use function`/`use const` and grouped imports, trait conflict rules and aliases, dynamic member names, writes and references through any mix of variables, properties, static properties and elements, first-class callables, the pipe operator, `throw` and `print` as expressions, anonymous classes, `clone` with properties, `yield from`, asymmetric visibility, and constant expressions evaluated on first use.
- `Throwable` classes are ordinary PHP classes with real properties, `getTrace()`, `getTraceAsString()`, and chained output in uncaught errors. `debug_backtrace()`, `debug_print_backtrace()`, and `func_get_args()` are available. Built-in interfaces and exceptions are written in PHP (`src/prelude/`) and compiled on first use.
- All built-in functions check their arguments against PHP's signatures, with the same `TypeError`, `ArgumentCountError`, and deprecation messages. All constants of the implemented extensions are predefined.
- A frozen corpus of 14,069 official PHPT tests with a pass baseline (`tools/compat/phpt_corpus.py`, counts in `COMPATIBILITY.md`), and recorded-output language tests (`tests/language_fixtures.rs`).
- H8 optimizations, all off by default (`docs/OPTIMIZATIONS.md`): a content-addressed, verified bytecode cache (`--code-cache`), preloading of functions and classes (`--preload`), and a bootstrap file whose resulting state each request starts from (`--bootstrap`, `--snapshot`). Files whose result could differ between requests turn the option off and say why. The differential, HTTP, isolation, and PHPT suites pass with each option and with all together (`tools/compat/matrix.py`).
- About 290 more standard-library functions: arrays and sorting, strings, formatting, HTML entities, URLs, CSV, math and random numbers, `serialize()`, `pack()`, `sscanf()`, `password_*()` (bcrypt), output buffer callbacks, class and variable inspection, file status, `glob()`, and directory handles. The official PHPT tests that pass rise from 3,225 to 5,331 of 14,069, and to 6,713 with the other changes of this version.
- `preg_*` functions with all of PHP's flags, array patterns and subjects, `preg_filter()`, `preg_replace_callback_array()`, warnings, error codes, and `pcre.backtrack_limit`. Compiled patterns are kept between calls.
- `$GLOBALS`, including writes and references through it.
- Controlled benchmarks against PHP with OPcache and PHP-FPM, including the unfavourable results (`tools/bench/`, `reports/h8-benchmarks.md`).
- SPL: `ArrayObject`, `ArrayIterator`, lists, heaps, `SplPriorityQueue`, `SplFixedArray`, `SplObjectStorage`, `WeakMap`, the iterator classes, and the file and directory classes, compared with PHP 8.5.14 by three fixtures.
- `mbstring` for UTF-8, UTF-16, UTF-32, ISO-8859-1, ISO-8859-15, Windows-1252, and ASCII, with PHP's Unicode case and width tables. Other encodings are refused with a `ValueError`. `filter_var()` with every filter and flag, `filter_var_array()`, `hash_pbkdf2()`, all `ctype_*` functions, and `gz*()`/`zlib_*()` with levels and length limits.
- Adversarial tests in 512 MiB of address space (`tests/rc_memory_safety.rs`): decompression bombs, cyclic and exponentially shared data in JSON, comparisons and array functions, deep source nesting, and recursive magic methods.
- Dates: the complete grammar of `strtotime()`, every format character, `createFromFormat()`, time zones with their transitions from the operating system's database, `DateInterval`, `DatePeriod`, and the `date_*` and `timezone_*` functions, compared with PHP 8.5.14 by a fixture of 1,447 lines.
- Sessions: `session_regenerate_id()`, `session_write_close()`, `session_status()`, cookie parameters, `session_name()`, cache headers, `session_encode()`, garbage collection, and the `session.*` directives. Session data keeps objects. `header_remove()` and `setrawcookie()`.
- `goto`, `stream_get_meta_data()`, `stream_get_line()`, `stream_isatty()`, `fstat()` on memory streams, `php_uname()`, and `ReflectionClass::newInstanceWithoutConstructor()`.
- The deprecation of implicitly nullable parameters.
- A→B→A isolation tests on one reused worker process (`tests/h7_service.rs`), budget and queue-worker tests (`tests/h7_budgets.rs`), and a CI job comparing PHPX with PHP 8.5.14 built from source.

### Changed
- `dom`, `fileinfo`, `tokenizer`, and `xml` are no longer reported as loaded, and `DOMDocument`, `token_get_all()`, and `mime_content_type()` are gone. They were rough imitations that gave wrong results without an error.
- Session files have a new format and names. Sessions of earlier versions are not read.
- Objects without `ArrayAccess` can no longer be used as arrays, and a parent's private property reads as undefined from outside, as in PHP.
- `phpx serve` hides error messages from clients and logs them. Use `--display-errors` or `phpx -S` during development.
- Unknown command-line options are errors.
- Scripts have no instruction limit by default. Previously they stopped after 10,000,000 instructions.

### Fixed
- An object stored in `$_SESSION` came back as a string. Session files were never deleted, and a request waiting for another one of the same session ignored its time limit.
- `strict_types=1` also applied to calls that built-in functions make to callbacks (`array_map('strlen', [12])`).
- `strtotime()` with several megabytes of invalid text could exhaust memory or take minutes.
- Text in stack traces is escaped, and `php://memory` opened for reading cannot be written.
- `ini_set('date.timezone', ...)` accepted time zones that do not exist. Former names such as `US/Eastern` work even if the distribution does not install them.
- `gzdecode()`, `gzuncompress()`, and `gzinflate()` ignored their length limit and could expand a small input far beyond `memory_limit`. Decompression now stops at either limit.
- `json_encode()` and `json_decode()` no longer recurse natively, report every error code, and stop at the memory limit. `json_encode()` showed private properties when `jsonSerialize()` returned `$this`, and `json_decode()` accepted one nesting level too many.
- Nested `getIterator()` calls, `http_build_query()` and `mb_convert_encoding()` on cyclic or deeply nested arrays, `unpack()`, `array_fill()`, `array_fill_keys()`, and `array_pad()` could exhaust the native stack or memory.
- Freeing a long chain of objects with destructors ended with a nesting error. Comparing cyclic values throws an `Error`, as in PHP, also in `in_array()`, `array_search()`, `max()`, and `min()`.
- `random_int()` was slightly biased for some ranges, and `openssl_digest()` took its arguments in the wrong order.
- Adding many dynamic properties to an object and nesting many output buffers took quadratic time.
- `max()` and `min()` with a single array returned the array. `intval()` ignored `$base`, `basename()` ignored `$suffix`, and `version_compare()` ignored suffixes such as `RC1` and all but some operators.
- `key()` copied the whole array on each call.
- Built-in functions called with `...` after a by-reference argument (`sort($a, ...$flags)`) changed a copy. `$GLOBALS` as an argument of a method or constructor was undefined.
- **TLS to PostgreSQL ignored the elapsed-time limit.** A server that stopped answering held the request until the supervisor killed the worker.
- `array_slice()` ignored `$preserve_keys`, `array_keys()` its filter, and `explode()` its limit. `extract()` could crash if it overwrote its own argument.
- Inputs over 4 GiB to zlib functions were cut off without an error.
- Functions whose result is much longer than their input end with the memory-limit error instead of terminating the process.
- `yield` outside a function and in the `finally` block of a destroyed generator crashed the process. `foreach` by reference over an iterator never ended.
- **Host memory exhaustion:** `var_dump()`, `print_r()`, and `var_export()` of objects or arrays that contain themselves recursed without end and grew their output far beyond `memory_limit`. They now print `*RECURSION*`, stop at the memory limit, and match PHP's visibility labels. As a second line of defence, the allocator refuses to grow past four times the memory limit plus 64 MiB. Cyclic interface declarations and comparisons of cyclic values also end with an error instead of looping (`tests/rc_memory_safety.rs`).
- A SQLite lock wait could end up to a millisecond before the elapsed-time deadline and throw a catchable `database is locked` exception instead of the time-limit error.
- Object handles (`#1`) are reused as in PHP, and closures are named `{closure:function():line}`.
- Very long operator chains no longer overflow the native stack.
- Conflicting or signed `Content-Length` headers are rejected. The `Proxy` request header is not exposed as `HTTP_PROXY`.
- Remaining P0 and high-impact P1 findings of the Claude Opus audit, with regression tests in `tests/h7_opus_audit_p1.rs` (golden outputs captured from PHP 8.5, plus a zero-leak heap check per script):
  - **Heap/GC:** releasing nested values is iterative; the cycle sweep releases surviving children; the collector keeps values held only by native code; generation checks are unconditional.
  - **Control flow:** `foreach` state is unwound on `catch` and kept across generator suspension; `break`/`continue`/`return` run `finally`; `@` depth is restored on unwinding; exceptions cross callbacks, magic methods, and generators; objects whose constructor throws are not destructed; `exit()` runs shutdown functions before destroying globals.
  - **PDO:** connections and statements are released with their objects, rolling back open transactions; `ATTR_ERRMODE`, `ATTR_DEFAULT_FETCH_MODE`, constructor options, `errorCode()`/`errorInfo()`, `FETCH_OBJ`/`FETCH_COLUMN`/`FETCH_KEY_PAIR`; surplus binds raise `HY093`; PostgreSQL lengths are checked and `sslmode=require`/`verify-*` is refused because the driver has no TLS.
  - **HTTP:** `setcookie()` option array, validation, and value encoding; cookie values are URL-decoded; bounded header lines, whole-request deadline, connection cap, `501` for chunked bodies; sessions are locked for the request.
  - **Types and classes:** class, interface, `Closure`, `callable`, and relative type checks; `static $x`; array constant defaults; `__callStatic`; array union; `Error` for undefined class constants, static properties, functions, and methods of built-in classes; shared inherited static properties; per-class trait members; PHP float formatting; exception codes and `getPrevious()`.
  - **Performance:** functions, classes, and methods are shared through `Arc` instead of being cloned per call, and frames no longer grow with the length of the function body.

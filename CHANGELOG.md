# Changelog

All notable changes to PHPX will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and PHPX adheres to independent [Semantic Versioning](https://semver.org/) (separate from the target PHP version).

## [Unreleased]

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

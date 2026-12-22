# Compatibility Profiles & Reporting Policy

PHPX targets observable behavioral parity with pinned official PHP releases. We do **not** publish vague percentage claims (such as "90% PHP compatible"). Instead, every profile freezes its test corpus before running and reports exact counts with visible exclusions and pending items.

## Target Reference Profile (Initial)

| Dimension | Pinned Target |
|---|---|
| **PHP Version** | PHP `8.5.14` (CLI SAPI, 64-bit integers, NTS) |
| **Platform** | Linux `x86_64` |
| **Execution Path** | Independent Rust runtime (zero Zend / `libphp` in execution path) |
| **Status** | Experimental / H8 complete (`20 of 20` Stage 4 PASS, `10 of 10` official `run-tests.php` PASS, `10 of 10` H6 HTTP/PDO Invoice parity PASS + real PostgreSQL 18) |
| **PHPX Release Version** | `0.1.0-alpha.0` (versioned independently from PHP) |

## Consolidated Test Outcome Taxonomy

| Outcome | Meaning |
|---|---|
| `PASS` | Candidate matches verified reference behavior in the declared environment. |
| `DIFF` / `FAIL` | Observable discrepancy (stdout, stderr, exit code, or state) vs reference. Requires a minimal reproducer. |
| `CRASH` / `TIMEOUT` / `ERROR` | Runtime crash/signal, execution timeout, or test harness/environment error (recorded distinctly). |
| `SKIP` / `XFAIL` / `XPASS` | Skipped, expected failure, or unexpected pass — published separately and audited on every change. |
| `Pending` / `Out-of-scope` | Unimplemented feature within profile scope vs outside the declared target profile. |

## Quick Development Suite (`tools/compat/cases/`)

The initial 20 differential cases are rapid milestone smoke checks (Stages 1–4) and **never** represent a percentage of full PHP compatibility. Official `php-src` PHPT suites are frozen and added starting in H2/H5.

| Stage | Milestone | Cases | Current Status |
|---|---|---|---|
| Stage 1 | H1 · First Execution | 3 cases (`1_01`–`1_03`) | **3 of 3 PASS** (`reports/h1-stage1-release.json`) |
| Stage 2 | H2 · Control Flow & Diagnostics | 9 cumulative (`1_01`–`2_09`) | **9 of 9 PASS** (`reports/h2-stage2-release.json`) + **6 of 6** `php-src` PHPT (`reports/h2-phpt-lang.json`) |
| Stage 3 | H3 · Arrays, Refs, Functions, Exceptions | 16 cumulative (`1_01`–`3_16`) | **16 of 16 PASS** (`reports/h3-stage3-release.json`) + **10 of 10** `php-src` PHPT (`reports/h3-phpt-lang.json`) |
| Stage 4 | H4 · Objects, Autoload, Generators, GC | 20 cumulative (`1_01`–`4_20`) | **20 of 20 PASS** (`reports/h4-stage4-release.json`) + PSR-4 autoload library + cycle GC verified |
| H5 Suite | H5 · Modern PHP 8.5, Reflection, JSON, SPL, CLI | 20 Stage 4 + 10 `run-tests.php` + 4 H5 suites | **20 of 20** Stage 4 (`reports/h5-stage4-release.json`) + **10 of 10** official `run-tests.php` + Reflection/Attributes DI CLI app (`docs/H5_COMPOSER_LARAVEL_GAPS.md`) |
| H6 Suite | H6 · Classic HTTP, PDO (SQLite & PostgreSQL), Invoice App | 10 HTTP/PDO diff checks + 5 Brief §8 scenarios | **10 of 10** HTTP/PDO parity vs PHP `8.5.14` (`reports/h6-invoice-parity.json`) + all **5 of 5** transactional Invoice scenarios on SQLite & real PostgreSQL 18 (`docs/H6_HTTP_PDO_AND_LARAVEL_STATUS.md`) |
| H7 Suite | H7 · Supervised service, isolation, budgets | 11 service tests + 4 budget tests | A→B→A on one worker process after normal end, `exit`, exception, fatal error, recursion, timeout, and client abort; under concurrency, disconnects, and reloads. **10 of 10** HTTP/PDO parity also through `phpx serve` (`tests/h7_service.rs`, `tests/h7_budgets.rs`) |
| H8 Suite | H8 · Code cache, preload, bootstrap snapshot | 7 combinations of options | Differential (**20 of 20**), HTTP/PDO parity (**10 of 10**), and A→B→A isolation pass with each option off, alone, and with all together. The PHPT corpus has no regressions; three tests that print `get_included_files()` also list the bootstrap file, as PHP does with `auto_prepend_file` (`tools/compat/matrix.py`, `tests/h8_optimizations.rs`) |

## Official PHPT Corpus

The corpus is frozen: every `.phpt` file of php-src `190cfe45` (tag `php-8.5.14`) below `Zend/tests`, `tests`, and the `ext/` directories of the extensions listed here, whether or not PHPX implements what a test covers. Corpus: 14069 tests, SHA-256 `a56fb183035ce517cea72c0f517ebae4e214606df7d330ec73873998f0550db7`.

Results on Linux x86_64, run with the official `run-tests.php`, each engine process limited to 512 MiB of address space, 20 s of CPU time, and 16 MiB of output:

| Area | PASSED | FAILED | SKIPPED | BORKED | XFAILED | NOT RUN |
|---|---:|---:|---:|---:|---:|---:|
| `Zend` | 2483 | 2816 | 140 | 0 | 1 | 0 |
| `ext/bcmath` | 0 | 1 | 169 | 0 | 0 | 0 |
| `ext/ctype` | 30 | 18 | 1 | 0 | 0 | 0 |
| `ext/date` | 39 | 650 | 16 | 5 | 0 | 0 |
| `ext/filter` | 24 | 102 | 1 | 0 | 3 | 0 |
| `ext/hash` | 5 | 73 | 8 | 0 | 0 | 0 |
| `ext/json` | 41 | 53 | 3 | 0 | 0 | 0 |
| `ext/mbstring` | 34 | 284 | 135 | 0 | 0 | 0 |
| `ext/pcre` | 144 | 13 | 12 | 6 | 0 | 0 |
| `ext/pdo` | 1 | 6 | 128 | 0 | 0 | 0 |
| `ext/pdo_sqlite` | 9 | 79 | 7 | 1 | 0 | 1 |
| `ext/reflection` | 17 | 516 | 11 | 0 | 0 | 0 |
| `ext/session` | 10 | 265 | 0 | 1 | 1 | 0 |
| `ext/spl` | 520 | 274 | 8 | 0 | 1 | 0 |
| `ext/standard` | 2046 | 1250 | 617 | 38 | 0 | 0 |
| `ext/tokenizer` | 2 | 52 | 0 | 0 | 0 | 0 |
| `tests` | 463 | 377 | 56 | 1 | 1 | 0 |
| **Total** | **5868** | **6829** | **1312** | **52** | **7** | **1** |

`FAILED` includes tests for functions, classes, and syntax PHPX does not have yet; they are not hidden as skips. `BORKED` tests need files from other extensions' test directories or are malformed for the harness. One test is not run because it is a redirect the harness does not report.

`tools/compat/phpt-passing.txt` lists the passing tests. This command repeats the run and fails if any of them regressed:

```bash
python3 tools/compat/phpt_corpus.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --src <php-src>
```

### Known language gaps

- Property hooks, `goto`, fibers, and lazy objects are not implemented and end with an error.
- Functions declared with `&` return a copy: `$x = &f()` does not alias.
- A static property cannot be made a reference (`A::$x = &$y`).
- `"${var}"` works but does not report PHP 8.2's deprecation.
- Stack traces of functions declared without parameters do not show surplus arguments.
- An enum's cases take their object numbers (`#3` in `var_dump()`) when the enum is declared, not when a case is first used.
- Memory-limit messages state a different allocation size.
- With `--bootstrap`, `get_included_files()` lists the bootstrap file first; PHP lists the main script before the `auto_prepend_file`.
- Strings are copied when they are assigned, not shared. Many copies of a long string use more memory than in PHP.
- PHPX has 530 of the 989 functions of the reference build. `function_exists()` tells which.
- `Reflection`, `date`, and `standard` are partial, as the counts show.
- SPL's classes are written in PHP and slower than PHP's. A plain array is the faster choice for large data.

## Non-Goals for Initial Profiles

- Binary compatibility with Zend C extensions (`.so` compiled against Zend Engine headers).
- Framework-specific workarounds inside the VM.
- Silent fallbacks for unimplemented PHP 8.5 features (unsupported features must emit an explicit diagnostic).

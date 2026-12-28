# Compatibility Profiles & Reporting Policy

cuaPHP targets observable behavioral parity with pinned official PHP releases. We do **not** publish vague percentage claims (such as "90% PHP compatible"). Instead, every profile freezes its test corpus before running and reports exact counts with visible exclusions and pending items.

## Supported Profile

| Dimension | Pinned Target |
|---|---|
| **PHP Version** | PHP `8.5.14` (CLI SAPI, 64-bit integers, NTS) |
| **Platform** | Linux `x86_64` |
| **Execution Path** | Independent Rust runtime (zero Zend / `libphp` in execution path) |
| **cuaPHP version** | `0.1.0` (`cphp`, versioned independently from PHP) |
| **Included** | Command-line scripts. The *Classic Supervised HTTP* service: `cphp serve`, one request at a time per worker process, in the `classic` or `restricted` profile |
| **Extensions** | Core, ctype, date, filter, hash, json, mbstring, pcre, PDO, pdo_pgsql, pdo_sqlite, Reflection, session, SPL, standard, zlib. Several are partial: see the counts and gaps below |
| **Status** | **Stable for the declared profile.** Every suite in this repository passes on two Linux x86-64 machines (including a clean PHP-less host), the 24-hour soak passed with 0 failures, and 0 critical/high/medium security findings remain open (remaining low-severity findings of the [security audit](SECURITY.md#security-audit-of-the-engine) are deferred to `0.2.0`) |

**Not included:** other operating systems and architectures, the development server `cphp -S` in production, other databases, ZTS, frameworks, and Composer. They may work, but nobody has verified them.

### Evidence for this version

| Check | Result | Repeat it with |
|---|---|---|
| Rust tests, debug and release | 209 of 209 | `cargo test --workspace --locked` |
| Recorded-output language tests, included above | 22 fixtures, each identical to PHP 8.5.14 | `cargo test --test language_fixtures` |
| Differential cases | 20 of 20 | `tools/compat/compare.py` |
| HTTP and PDO parity, through `cphp -S` and `cphp serve` | 10 of 10 each | `tools/compat/verify_h6_parity.py` |
| The same suites with each optimization and all together | 7 combinations, all pass | `tools/compat/matrix.py` |
| Official PHPT corpus | 6,752 of 14,069 pass | `tools/compat/phpt_corpus.py` |
| Runs without PHP | No `libphp`, no `PATH` | CI, step *Verify PHP-less binary execution* |
| Soak | **Passed: 12,016,983 requests in 24 hours** (0 failures, −109 KiB tree / +24 KiB supervisor memory growth, 1,191 worker kills, 1,194 deploys, 1,193 rollbacks) | [24h Report](reports/v0.1.0-soak-24h.json), [how to run it](docs/SOAK.md) |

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
| H7 Suite | H7 · Supervised service, isolation, budgets | 11 service tests + 4 budget tests | A→B→A on one worker process after normal end, `exit`, exception, fatal error, recursion, timeout, and client abort; under concurrency, disconnects, and reloads. **10 of 10** HTTP/PDO parity also through `cphp serve` (`tests/h7_service.rs`, `tests/h7_budgets.rs`) |
| H8 Suite | H8 · Code cache, preload, bootstrap snapshot | 7 combinations of options | Differential (**20 of 20**), HTTP/PDO parity (**10 of 10**), and A→B→A isolation pass with each option off, alone, and with all together. The PHPT corpus has no regressions; three tests that print `get_included_files()` also list the bootstrap file, as PHP does with `auto_prepend_file` (`tools/compat/matrix.py`, `tests/h8_optimizations.rs`) |

## Official PHPT Corpus

The corpus is frozen: every `.phpt` file of php-src `190cfe45` (tag `php-8.5.14`) below `Zend/tests`, `tests`, and the `ext/` directories of the extensions listed here, whether or not cuaPHP implements what a test covers. Corpus: 14069 tests, SHA-256 `a56fb183035ce517cea72c0f517ebae4e214606df7d330ec73873998f0550db7`.

Results on Linux x86_64, run with the official `run-tests.php`, each engine process limited to 512 MiB of address space, 20 s of CPU time, and 16 MiB of output:

| Area | PASSED | FAILED | SKIPPED | BORKED | XFAILED | NOT RUN |
|---|---:|---:|---:|---:|---:|---:|
| `Zend` | 2549 | 2748 | 142 | 0 | 1 | 0 |
| `ext/bcmath` | 0 | 1 | 169 | 0 | 0 | 0 |
| `ext/ctype` | 37 | 11 | 1 | 0 | 0 | 0 |
| `ext/date` | 511 | 178 | 16 | 5 | 0 | 0 |
| `ext/filter` | 80 | 46 | 1 | 0 | 3 | 0 |
| `ext/hash` | 16 | 62 | 8 | 0 | 0 | 0 |
| `ext/json` | 85 | 9 | 3 | 0 | 0 | 0 |
| `ext/mbstring` | 118 | 200 | 135 | 0 | 0 | 0 |
| `ext/pcre` | 144 | 13 | 12 | 6 | 0 | 0 |
| `ext/pdo` | 1 | 6 | 128 | 0 | 0 | 0 |
| `ext/pdo_sqlite` | 9 | 79 | 7 | 1 | 0 | 1 |
| `ext/reflection` | 21 | 508 | 15 | 0 | 0 | 0 |
| `ext/session` | 94 | 181 | 0 | 1 | 1 | 0 |
| `ext/spl` | 520 | 273 | 9 | 0 | 1 | 0 |
| `ext/standard` | 2100 | 1196 | 617 | 38 | 0 | 0 |
| `ext/tokenizer` | 0 | 0 | 54 | 0 | 0 | 0 |
| `tests` | 467 | 373 | 56 | 1 | 1 | 0 |
| **Total** | **6752** | **5884** | **1373** | **52** | **7** | **1** |

### Exclusions

Nothing was left out of the areas above because it fails. These are the reasons why a test has no verdict:

| Outcome | Why |
|---|---|
| `SKIPPED` | The test asks for something this environment or cuaPHP lacks: extensions that `cphp -m` does not list (all of `bcmath` and `tokenizer`), other platforms, root, network access, or a database server |
| `BORKED` | The test needs files from the test directories of other extensions, or is malformed for the harness |
| `NOT RUN` | One test is a redirect the harness does not report |

Not part of the corpus: tests of extensions cuaPHP does not have (cURL, DOM, GD, intl, MySQL, OpenSSL, Phar, and others), of OPcache and its JIT, and of the FPM, CGI, and phpdbg interfaces. They would all be skipped.

`FAILED` includes tests for functions, classes, and syntax cuaPHP does not have yet; they are not hidden as skips.

`tools/compat/phpt-passing.txt` lists the passing tests. This command repeats the run and fails if any of them regressed:

```bash
python3 tools/compat/phpt_corpus.py --php .local/php-8.5.14/bin/php --engine target/release/cphp --src <php-src>
```

Eight tests that passed before `0.1.0-rc.1` do not pass now, for these reasons:

- `ext/mbstring`: `bug25140`, `bug60306`, `bug81693`, `oom_mb_str_split_length`, and `oom_mb_substr_length` use encodings that cuaPHP used to ignore and now refuses.
- `ext/tokenizer`: `003` and `no_inline_html_split`. The extension was an imitation and has been removed.
- `ext/filter/tests/filter_throw_on_failure_leak` compares `memory_get_usage()` exactly. Memory does not grow, but differs by one byte.

### Known language gaps

- Property hooks, fibers, and lazy objects are not implemented and end with an error.
- Functions declared with `&` return a copy: `$x = &f()` does not alias.
- A static property cannot be made a reference (`A::$x = &$y`).
- `"${var}"` works but does not report PHP 8.2's deprecation.
- Stack traces of functions declared without parameters do not show surplus arguments.
- An enum's cases take their object numbers (`#3` in `var_dump()`) when the enum is declared, not when a case is first used.
- Memory-limit messages state a different allocation size.
- With `--bootstrap`, `get_included_files()` lists the bootstrap file first; PHP lists the main script before the `auto_prepend_file`.
- Strings are copied when they are assigned, not shared. Many copies of a long string use more memory than in PHP.
- cuaPHP has 591 of the 989 functions of the reference build. `function_exists()` tells which.
- `Reflection` covers constructor injection and attributes, and little else. `new ReflectionMethod(...)`, `ReflectionFunction`, and `ReflectionEnum` do not exist. This is the most common reason why a library fails.
- `date`: `DateTimeZone::listAbbreviations()`, `strftime()`, and the sunrise functions do not exist. Only common abbreviations of time zones are known. Zones come from the embedded IANA `2026f` main-format database. Comparing two `DateInterval` objects gives `false` without PHP's warning.
- `mbstring` refuses encodings other than UTF-8, UTF-16, UTF-32, ISO-8859-1, ISO-8859-15, Windows-1252, and ASCII.
- `hash()` has MD5, SHA-1, SHA-2, and CRC32, and no incremental functions. `zlib` has no functions on files.
- `session`: files only. The cookie is named `CPHPSESSID` and is `HttpOnly`, and only IDs created by the server are accepted (`session.use_strict_mode`).
- Messages about headers that were already sent do not say where output began.
- SPL's classes are written in PHP and slower than PHP's. A plain array is the faster choice for large data.

## Non-Goals for Initial Profiles

- Binary compatibility with Zend C extensions (`.so` compiled against Zend Engine headers).
- Framework-specific workarounds inside the VM.
- Silent fallbacks for unimplemented PHP 8.5 features (unsupported features must emit an explicit diagnostic).

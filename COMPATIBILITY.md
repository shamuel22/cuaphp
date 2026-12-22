# Compatibility Profiles & Reporting Policy

PHPX targets observable behavioral parity with pinned official PHP releases. We do **not** publish vague percentage claims (such as "90% PHP compatible"). Instead, every profile freezes its test corpus before running and reports exact counts with visible exclusions and pending items.

## Target Reference Profile (Initial)

| Dimension | Pinned Target |
|---|---|
| **PHP Version** | PHP `8.5.14` (CLI SAPI, 64-bit integers, NTS) |
| **Platform** | Linux `x86_64` |
| **Execution Path** | Independent Rust runtime (zero Zend / `libphp` in execution path) |
| **Status** | Experimental / H7 complete (`20 of 20` Stage 4 PASS, `10 of 10` official `run-tests.php` PASS, `10 of 10` H6 HTTP/PDO Invoice parity PASS + real PostgreSQL 18) |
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

## Non-Goals for Initial Profiles

- Binary compatibility with Zend C extensions (`.so` compiled against Zend Engine headers).
- Framework-specific workarounds inside the VM.
- Silent fallbacks for unimplemented PHP 8.5 features (unsupported features must emit an explicit diagnostic).

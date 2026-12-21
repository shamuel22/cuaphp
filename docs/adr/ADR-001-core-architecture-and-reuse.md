# ADR-001: Core Runtime Architecture and Build-vs-Reuse Decision

- **Status:** Accepted
- **Date:** 2026-12-21
- **Milestone:** H0 — Reference Baseline & Architecture Decision
- **Reference Oracle:** Official PHP `8.5.14` CLI (64-bit, NTS, Linux `x86_64`, SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`)
- **Host Toolchain:** `rustc 1.97.1`, `cargo 1.97.1`, Ubuntu Linux `x86_64`

---

## 1. Context

Before writing PHPX's own compiler and virtual machine, we performed a timeboxed, empirical evaluation of existing Rust PHP implementations and parser components against PHPX's non-negotiable engineering contract:

1. **Zero Zend in the execution path** (independent Rust runtime).
2. **`#![forbid(unsafe_code)]` in the core engine** (any unavoidable FFI isolated in audited boundary crates).
3. **Raw byte fidelity** for PHP source files and strings (arbitrary `\x00` and non-UTF-8 bytes such as `0xFF` must never be silently corrupted or rejected as invalid UTF-8).
4. **Exact PHP 8.5.14 observable parity** (stdout, stderr, exit codes, parse errors halting execution before side effects, CoW + reference semantics, deterministic destructor timing).
5. **Maintainable, clean-room MIT-licensed codebase** with fast iteration cycles and no framework-specific VM hacks.

All testable candidates were checked out at fixed commits, audited statically (`unsafe` density, native C dependencies, licenses, LOC), built when host prerequisites allowed, and evaluated against our 20 staged differential cases (`tools/compat/compare.py --stage 4`) plus an explicit raw non-UTF-8 PHP source test (`echo "raw:\xff\x00end\n";` with literal byte `0xFF` in the source file).

---

## 2. Empirical Candidate Evaluation

### Summary Matrix

| Candidate | Pinned Commit & Date | License | Size (`.rs` LOC) | `unsafe` Occurrences | Build Status on Host | Stage 4 Parity (20 cases) | Raw Non-UTF-8 Source (`0xFF`) |
|---|---|---|---|---|---|---|---|
| **`jolicode/rphp`** | `67ef61e6` (2026-07-29) | MIT | 118,584 (32 crates) | **233** (186 in `rphp-vm`, 0 `forbid`) | Compiled (`cargo build --release -p rphp`, 3m53s) | **18 / 20 PASS** | **FAIL** (corrupts `0xFF` → `U+FFFD` `\xef\xbf\xbd`) |
| **`wudi/php-rs`** | `16baa777` (2026-12-21) | MIT | 735,213 (8 crates) | **5,922** (5,815 in `php-engine`, 107 in `php-cli`) | **Did not compile here** (missing `libcurl` C dev headers required by `curl-sys` in `php-cli`) | Not run (build prereq missing) | Not run |
| **`yingkitw/phprs`** | `1b88a5d0` (2026-12-10) | Apache-2.0 | 55,055 | **58** (52 in `src/engine`, 0 `forbid`) | Compiled (`cargo build --release --bin phprs`, 5m53s; requires `run` subcommand wrapper) | **5 / 20 PASS** | **FAIL** (`stream did not contain valid UTF-8`) |
| **`Rapira`** | Docs reviewed (2026-12-21) | N/A | N/A | N/A | N/A (embeds Zend PHP) | Out of scope for VM core | N/A |
| **`carthage-software/mago`** (`mago-syntax`) | `c90464e3` (2026-12-21) | MIT OR Apache-2.0 | Parser/toolchain | Safe Rust | Requires `rustc 1.100.0` at HEAD (`1.40.2` tested indirectly via `rphp`) | N/A (frontend only) | **FAIL** (UTF-8 `&str` frontend causes lossy conversion in `rphp`) |

---

### Detailed Candidate Notes

#### A. `jolicode/rphp` (`67ef61e68048a2a508cae3bb0834cfe69863fe46`)
- **Build recipe:** `cargo build --release -p rphp` (succeeded in 3m53s).
- **Native dependencies:** `libc`, `pcre2-sys`, bundled `libsqlite3-sys`, `blake3` (C/asm), optional `cranelift` JIT; workspace also patches `xitca-web` from a personal git branch (`joelwurtz/xitca-web` branch `redirectionio`).
- **Observed divergences vs PHP 8.5.14:**
  - `cases/2_06_warning.php` (`DIFF err`): emits an extra leading `\n` before `Warning:` on stderr.
  - `cases/2_08_syntax_error.php` (`DIFF out,err`): prints `Parse error:` to stdout with a relative path instead of stderr with the resolved path.
  - Raw non-UTF-8 source test: silently mutates literal byte `0xFF` into UTF-8 replacement sequence `\xef\xbf\xbd` (`U+FFFD`) due to `mago-syntax` operating on UTF-8 strings.
- **Assessment:** Impressive register-VM prototype and strong architectural study reference (18/20 Stage 4 pass, clean `rphp-ext-*` separation). However, it violates PHPX's `#![forbid(unsafe_code)]` core contract (186 `unsafe` occurrences inside `rphp-vm`), corrupts raw non-UTF-8 source bytes, depends on a personal `xitca-web` git fork, is explicitly labeled a research experiment ("do not run in production"), and has seen no commits for ~5 months.

#### B. `wudi/php-rs` (`16baa77798a9cd72bdb82d281865b01285cfe45e`)
- **Build status (distinguishing environment vs semantics):** Did **not** compile on this host because `php-cli` requires `libcurl` (`libcurl4-openssl-dev`) via `curl-sys` even under minimal builds. Additionally, its root `Cargo.toml` documents an active `rustc 1.97.1` incremental miscompile in `php-engine` and cross-crate LTO issues.
- **Native dependencies in core:** `php-engine` directly references `cc`, `libc`, `pcre2-sys`, `curl-sys`, `openssl-sys`, `libsqlite3-sys`, `bzip2-sys`, `libz-sys`.
- **Safety & auditability:** Contains **5,922 `unsafe` occurrences** (5,815 inside `php-engine`, custom `KernelRc` and slab allocators, raw `Zval` layouts) across 735k LOC and explicitly warns it is not security audited.
- **Notable component to monitor:** Its separated MIT-licensed `php-lexer` / `php-parser` / `php-ast` crates (LR grammar with byte-accurate spans) are cleanly decoupled from `php-engine` and remain an option for future evaluation behind an adapter if needed.
- **Assessment:** Architecturally incompatible with PHPX's safe-Rust core and lean, auditable FFI boundary contract; too large (735k LOC) and `unsafe`-dense to fork or audit.

#### C. `yingkitw/phprs` (`1b88a5d0f931dac931f23e9df62a4b5d0173f3fc`)
- **Build recipe:** `cargo build --release --bin phprs` (succeeded in 5m53s). Executed via documented wrapper `exec phprs run "$1"`.
- **Observed divergences vs PHP 8.5.14 (5/20 PASS, 15 failures):**
  - `1_02_bytes.php`: prints literal `Ax00BxFF` instead of decoded binary bytes `\x00` and `\xFF`.
  - Raw non-UTF-8 source: fails to compile (`stream did not contain valid UTF-8`).
  - `2_05_coercion.php`: PHP 7-era coercion bug (`0 == "text"` evaluates `true`; `"5" + 2` returns `float(7)` instead of `int(7)`).
  - `2_08_syntax_error.php`: executes `echo "never\n"` and exits `0` despite a fatal parse error in the same file.
  - Missing references (`&`), `foreach` aliases, closures with `use (&$x)`, `finally` on `return`, strict types, object identity/cloning, destructors, autoloading, and generators.
  - Also contains 58 `unsafe` occurrences (52 in `src/engine`), uses `fancy-regex` rather than PCRE2, and is Apache-2.0 licensed.
- **Assessment:** Too semantically divergent from PHP 8.5 to serve as a foundation.

#### D. `Rapira`
- Embeds official Zend PHP inside a Rust HTTP server/worker supervisor.
- **Assessment:** Useful as an external HTTP worker-lifecycle and benchmark reference in H6–H8, not a VM candidate.

---

## 3. Decision

**Build a clean-room, safe-Rust PHPX core (`#![forbid(unsafe_code)]`) starting as a single Cargo package (library + thin CLI binary), with a register-based bytecode VM and an adapter-isolated frontend.**

Specifically:
1. **Single Cargo package initially** (`src/source`, `src/syntax`, `src/compiler`, `src/bytecode`, `src/value`, `src/heap`, `src/vm`, `src/host`, `src/cli`), splitting into workspace crates only when an independent consumer, an FFI safety boundary, or a measured compile-time bottleneck justifies it.
2. **Byte-first everywhere:** Lexer, parser, AST literals, string values, array string keys, and host stdout/stderr operate on raw byte slices (`&[u8]` / `Vec<u8>`) from H1 onward.
3. **Adapter-isolated parser:** The compiler consumes PHPX's internal AST representation, keeping the door open to swap or adopt an external byte-safe PHP 8.5 parser later without rewriting the compiler or VM.
4. **Register-based bytecode VM with explicit bytecode verification:** Every compiled `Program` is immutable and verified (register bounds, constant indices, jump targets, exception regions) before execution.
5. **Safe Rust core + isolated FFI boundaries:** Core runtime enforces `#![forbid(unsafe_code)]`. Future native integrations (OpenSSL/TLS, PCRE2, PDO drivers) will live strictly in audited boundary crates outside the core.
6. **Differential-first engineering:** Every milestone and feature is driven by pinned PHP `8.5.14` differential tests and frozen `php-src` PHPT subsets.

---

## 4. Consequences

### Positive
- Zero `unsafe` technical debt in the compiler, value model, heap, and VM from day one.
- Native handling of non-UTF-8 PHP sources and binary strings (avoids the `U+FFFD` corruption observed in `rphp` and UTF-8 crashes observed in `phprs`).
- Fast incremental compile/test loops (seconds rather than 4–6 minutes) with zero system C header requirements for H1–H4.
- Clean MIT provenance across the entire core.

### Trade-offs / Costs
- Higher upfront implementation effort for the full PHP 8.5 grammar and standard library compared to forking an existing prototype.
- Mitigated by incremental milestone delivery (H1 → H9), strict scope discipline, and reusing well-maintained pure-Rust crates where semantics match.

---

## 5. Reversal / Re-evaluation Criteria

This decision will be explicitly revisited if any of the following occur:
1. **Frontend bottleneck (H4–H5):** Maintaining PHPX's own parser for full PHP 8.5 syntax (heredoc/nowdoc interpolation, property hooks, asymmetric visibility, attributes) consumes disproportionate engineering time **and** an external MIT/Apache-2.0 parser crate (such as `php-lexer`/`php-parser` or a byte-safe `mago-syntax`) demonstrates 100% raw non-UTF-8 byte fidelity, stable Rust compatibility, and clean error recovery behind our AST adapter.
2. **Audited extension reuse (H5–H6):** An external Rust crate implementing a self-contained PHP extension (e.g., `date`, `hash`, `spl`) passes our pinned PHP 8.5.14 PHPT subset with compatible licensing and audited safety boundaries.

# Development Status

## Resume Context

- **Active milestone:** H1 complete — ready to begin **H2 (Control Flow, Scalars, Diagnostics & Initial PHPT)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H1 closure commit (prior commit: `2492784`)
- **What works (with evidence):**
  - Clean-room safe-Rust Cargo package (`#![forbid(unsafe_code)]`, `rust-toolchain.toml` pinned to `1.97.1`, tracked `Cargo.lock`, zero external runtime crates).
  - End-to-end pipeline: `source` → byte-safe `syntax` (lexer + Pratt parser) → `compiler` → verified `bytecode::Program` → register `vm` (with step budget) → `host` → thin `cli` (`phpx`).
  - Quality gates green: `cargo fmt --check`, `cargo clippy -- -D warnings`, `9/9` debug & release integration/unit tests, `9/9` comparator self-tests.
  - **Stage 1 differential parity:** `3 / 3 PASS` against pinned PHP `8.5.14` (`reports/h1-stage1-release.json`: `1_01_hello.php`, `1_02_bytes.php`, `1_03_precedence.php`).
  - Verified byte-for-byte parity on raw non-UTF-8 PHP sources (`0xFF`, `0x00` verbatim — zero `U+FFFD` corruption) and `2_08_syntax_error.php` (zero stdout, exact stderr, exit code `255`).
  - Verified PHP-less execution (`env -i PATH=/nonexistent ./target/release/phpx tools/compat/cases/1_03_precedence.php` → `31 34 0a`) and `ldd` confirms zero `libphp` / Zend linkage.
  - GitHub Actions CI workflow added in `.github/workflows/ci.yml`.
- **Pending difference / objective:** Begin **H2** — implement remaining Stage 2 cases (`2_04_short_circuit.php`, `2_05_coercion.php`, `2_06_warning.php`, `2_07_exit.php`, `2_09_loop.php`) and freeze initial `php-src` PHPT `TEST/FILE/EXPECT` subset.
- **Exact reproduction command (from repo root):**
  ```bash
  cargo fmt --all -- --check && \
  cargo clippy --workspace --all-targets --locked -- -D warnings && \
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --stage 1
  ```
- **Next single-session task:** H2.1 — implement scalar booleans/null, centralized PHP 8.5 `==` / `===` coercion rules, and `var_dump()` to pass `2_05_coercion.php` (plus positive/negative/variant tests).
- **Open decisions & review triggers:** None blocking H2.

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli) (built: Dec 21 2026 17:48:40) (NTS)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **Effective PHP flags:** `-n -d display_errors=stderr -d log_errors=0 -d error_reporting=-1 -d html_errors=0 -d date.timezone=UTC -d opcache.enable_cli=0`
- **php-src commit & PHPT selection:** Pending H2 freeze
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `phpx 0.1.0-alpha.0` (`--release --locked`, `#![forbid(unsafe_code)]`)
- **Host platform:** Linux `7.0.0-48-generic` `x86_64` (Ubuntu), `LC_ALL=C`, `TZ=UTC`
- **Reference application / DB:** Not yet active (H5–H6)
- **Latest compatibility report:** `reports/h1-stage1-release.json` — Stage 1: **3 of 3 PASS**, 0 diffs, 0 errors

## Session Exit Criteria (H1)

- [x] Stage 1 cases (`3/3`) pass byte-for-byte against pinned PHP `8.5.14`.
- [x] Negative controls (syntax error zero stdout + exit 255, verifier out-of-bounds rejection, step budget limit) and unseen variants added.
- [x] Standalone register VM unit test passes without parser or filesystem.
- [x] PHP-less execution and zero Zend linkage verified; next H2 command recorded.

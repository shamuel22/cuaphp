# Development Status

## Resume Context

- **Active milestone:** H2 complete — starting **H3 (Ordered Arrays, CoW/References, Functions, Closures, Strict Types & Exceptions)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H2 closure commit (prior commit: `9e0a496`)
- **What works (with evidence):**
  - **Stage 2 differential parity:** `9 of 9 PASS` against pinned PHP `8.5.14` (`reports/h2-stage2-release.json`).
  - **Official `php-src` PHPT (`190cfe4561e2cb241c255bb77e81eb51312faf2b`):** `6 of 6 PASS` via strict partial `TEST/FILE/EXPECT` runner (`tools/compat/phpt.py`, `reports/h2-phpt-lang.json`: `tests/lang/001.phpt`–`006.phpt`).
  - All Rust tests (`16/16` debug & release), comparator self-tests (`9/9`), and PHPT adapter tests (`5/5`) green with `#![forbid(unsafe_code)]` and `clippy -D warnings`.
- **Pending difference / objective:** Implement H3 data structures & execution semantics (`3_10_keys.php` through `3_16_strict_types.php`): ordered PHP arrays, CoW containers + shared reference cells (`&`), `foreach` by-value and by-ref, user functions, closures (`use (&$x)`), named arguments, default params, `declare(strict_types=1)`, and `try`/`catch`/`finally` + `TypeError`.
- **Exact reproduction command (from repo root):**
  ```bash
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --stage 2 && \
  python3 tools/compat/phpt.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --root .local/build/php-8.5.14 --manifest tools/compat/phpt_h2_manifest.txt
  ```
- **Next single-session task:** H3 implementation (`heap`, ordered `PhpArray`, `RefCell` handles, `foreach`, functions/closures, `strict_types`, `try/catch/finally`).

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **php-src commit:** `190cfe4561e2cb241c255bb77e81eb51312faf2b` (tag `php-8.5.14`)
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `phpx 0.1.0-alpha.0` (`--release --locked`, `#![forbid(unsafe_code)]`)
- **Latest compatibility reports:** `reports/h2-stage2-release.json` (**9 of 9 PASS**), `reports/h2-phpt-lang.json` (**6 of 6 PASS**)

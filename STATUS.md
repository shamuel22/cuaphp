# Development Status

## Resume Context

- **Active milestone:** H3 complete — ready to begin **H4 (Objects, Namespaces, Autoload, Files, Generators & Cycle GC)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H3 closure commit (prior commit: `738691c`)
- **What works (with evidence):**
  - **Stage 3 differential parity:** `16 of 16 PASS` against pinned PHP `8.5.14` (`reports/h3-stage3-release.json`), covering ordered arrays (`"8"` vs `"08"`, negative keys, next free int key), nested CoW separation, preserved inner `&` aliases on container copy (`9298`), `foreach` by-ref + by-value alias behavior, closures (`use (&$x)`), named arguments, default params, variadics, `declare(strict_types=1)`, `TypeError`, and `try`/`catch`/`finally` deferred returns.
  - **Official `php-src` PHPT (`190cfe4561e2cb241c255bb77e81eb51312faf2b`):** `10 of 10 PASS` via strict partial `TEST/FILE/EXPECT` runner (`reports/h3-phpt-lang.json`: `tests/lang/001`–`006`, `009`, `010`, `012`, `array_shortcut_001`).
  - **Zero-leak memory pressure verified:** 2,000 iterations of nested CoW arrays + `&` aliases reclaim down to `0` live arrays and `0` live refs (`tests/h3_data_and_functions.rs`).
  - All Rust tests (`22/22` debug & release), comparator self-tests (`9/9`), and PHPT adapter tests (`5/5`) green under `#![forbid(unsafe_code)]` and `clippy -D warnings`.
- **Pending difference / objective:** Begin **H4** (`4_17_identity.php`, `4_18_destructor.php`, `4_19_autoload.php`, `4_20_generator.php` + separate feature-family suites + cycle GC + PSR-4 autoload library running without Zend).
- **Exact reproduction command (from repo root):**
  ```bash
  cargo fmt --all -- --check && \
  cargo clippy --workspace --all-targets --locked -- -D warnings && \
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --stage 3 && \
  python3 tools/compat/phpt.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --root .local/build/php-8.5.14 --manifest tools/compat/phpt_h3_manifest.txt
  ```
- **Next single-session task:** H4.1 — implement classes, typed properties, object handles (`ObjectId`), `new`, `->`, `clone`, object identity (`===`), and deterministic refcount-triggered `__destruct()` (`4_17_identity.php`, `4_18_destructor.php`).

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **php-src commit:** `190cfe4561e2cb241c255bb77e81eb51312faf2b` (tag `php-8.5.14`)
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `phpx 0.1.0-alpha.0` (`--release --locked`, `#![forbid(unsafe_code)]`)
- **Latest compatibility reports:** `reports/h3-stage3-release.json` (**16 of 16 PASS**), `reports/h3-phpt-lang.json` (**10 of 10 PASS**)

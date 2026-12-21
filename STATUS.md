# Development Status

## Resume Context

- **Active milestone:** H4 complete — starting **H5 (Modern PHP 8.5, Reflection, Attributes, SPL, Streams & CLI Apps)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H4 closure commit (prior commit: `50b5e55`)
- **What works (with evidence):**
  - **Stage 4 differential parity:** **`20 of 20 PASS`** against pinned PHP `8.5.14` (`reports/h4-stage4-release.json`), completing the entire initial 20-case staged suite (`1_01`–`4_20`) with zero issues.
  - **Official `php-src` PHPT (`190cfe4561e2cb241c255bb77e81eb51312faf2b`):** `10 of 10 PASS`.
  - **OOP, Memory & Loading verified (`tests/h4_objects_and_loading.rs`):** object identity (`===`), `clone` + `__clone`, inheritance, interfaces, traits, `self`/`parent`/`static` (LSB), `public`/`protected`/`private` visibility enforcement, deterministic refcount-triggered `__destruct()`, mark-and-sweep cycle GC (`gc_collect_cycles()`), `WeakReference`, namespaces + `use` FQN resolution, `include`/`require`/`_once`, `spl_autoload_register`, suspendable generators (`yield`, `send`, `finally` on `unset`), and a real PSR-4 autoload mini-library running without Zend.
  - All Rust tests (`26/26` debug & release), comparator self-tests (`9/9`), and PHPT adapter tests (`5/5`) green under `#![forbid(unsafe_code)]`, `clippy -D warnings`, and zero external runtime crates.
- **Pending difference / objective:** Begin **H5** — Reflection (`ReflectionClass`, `ReflectionMethod`, `ReflectionParameter`, `ReflectionProperty`, `ReflectionNamedType`), attributes (`#[...]`), modern PHP 8.x/8.5 types (enums, readonly, union types, constructor promotion, `match`, `??`, arrow functions `fn`), SPL, streams, JSON, PCRE, official `run-tests.php` integration, CLI/DI apps, and Composer/Artisan compatibility audit.
- **Exact reproduction command (from repo root):**
  ```bash
  cargo fmt --all -- --check && \
  cargo clippy --workspace --all-targets --locked -- -D warnings && \
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --stage 4
  ```

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **php-src commit:** `190cfe4561e2cb241c255bb77e81eb51312faf2b` (tag `php-8.5.14`)
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `phpx 0.1.0-alpha.0` (`--release --locked`, `#![forbid(unsafe_code)]`)
- **Latest compatibility reports:** `reports/h4-stage4-release.json` (**20 of 20 PASS**), `reports/h3-phpt-lang.json` (**10 of 10 PASS**)

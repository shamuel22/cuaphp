# Development Status

## Resume Context

- **Active milestone:** H5 complete — starting **H6 (Classic HTTP Runtime, PDO SQLite/PostgreSQL & Transactional Invoice App)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H5 closure commit (prior commit: `086198f`)
- **What works (with evidence):**
  - **Stage 4 differential parity:** **`20 of 20 PASS`** against pinned PHP `8.5.14` (`reports/h5-stage4-release.json`).
  - **Official `php-src` `run-tests.php` (`190cfe4561e2cb241c255bb77e81eb51312faf2b`):** **`10 of 10 PASS (100.0%)`** executing `target/release/phpx` directly via `TEST_PHP_EXECUTABLE`.
  - **Official PHPT adapter (`tools/compat/phpt.py`):** **`10 of 10 PASS`** (`reports/h5-phpt-lang.json`).
  - **Modern PHP 8.5, Reflection, JSON, SPL, Streams & CLI (`tests/h5_modern_php_and_cli.rs`):** backed & unit `enum` (`cases`/`from`/`tryFrom`/`ValueError`), `readonly` classes & properties, constructor property promotion, union types (`int|string`), PHP 8 attributes (`#[...]`), `match` (strict `===`, `UnhandledMatchError`), `??`, `?->` short-circuiting, arrow functions (`fn`), `ReflectionClass`/`ReflectionMethod`/`ReflectionProperty`/`ReflectionParameter`/`ReflectionNamedType`/`ReflectionAttribute`, pure-Rust RFC 8259 `json_encode`/`json_decode` + `JsonException`, SPL (`ArrayObject`, `SplStack`, `SplQueue`), file streams (`fopen`/`fread`/`fwrite`/`fclose`/`stream_get_contents`), PHP CLI flags (`-r`, `-f`, `-n`, `-d`, `-v`, `-m`, `--`, `$argv`, `$argc`), and a Reflection + Attributes DI container CLI app running without Zend.
  - **Ecosystem Gap Report:** `docs/H5_COMPOSER_LARAVEL_GAPS.md` documents exact remaining gaps for unmodified Composer 2.9.5 and Laravel 13 `artisan` with zero fake `ext-*` claims.
  - All Rust tests (`30/30` debug & release), comparator self-tests (`9/9`), and PHPT adapter tests (`5/5`) green under `#![forbid(unsafe_code)]`, `clippy -D warnings`, and zero external runtime crates.
- **Pending difference / objective:** Implement **H6** — Classic per-request HTTP server (`phpx serve`), HTTP superglobals (`$_GET`, `$_POST`, `$_SERVER`, `$_COOKIE`, `$_SESSION`), `header()`/`http_response_code()`/multi-`Set-Cookie`, real transactional `PDO` (SQLite + PostgreSQL), and verify all 5 Brief §8 transactional Invoice scenarios against both PHP `8.5.14` and PHPX.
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
- **Latest compatibility reports:** `reports/h5-stage4-release.json` (**20 of 20 PASS**), `reports/h5-phpt-lang.json` (**10 of 10 PASS**), official `run-tests.php` (**10 of 10 PASS**)

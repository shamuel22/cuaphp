# Development Status

## Resume Context

- **Active milestone:** H6 complete (Classic HTTP Runtime, PDO SQLite/PostgreSQL & Brief §8 Transactional Invoice Parity) — ready for **H7 (Maintainable Service, Isolation, Budgets & Resilience)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H6 closure commit (prior commit: `1a0c22a`)
- **What works (with evidence):**
  - **Stage 4 differential parity:** **`20 of 20 PASS`** against pinned PHP `8.5.14` (`reports/h6-stage4-release.json`).
  - **Official `php-src` `run-tests.php` (`190cfe4561e2cb241c255bb77e81eb51312faf2b`):** **`10 of 10 PASS (100.0%)`** executing `target/release/phpx`.
  - **H6 Invoice HTTP/PDO differential parity (`reports/h6-invoice-parity.json`):** **`10 of 10 PASS`** running unmodified `examples/invoice-app/public/index.php` on BOTH pinned PHP `8.5.14` (`php -S`) and PHPX (`phpx -S`) across HTML escaping, multi-`Set-Cookie` (zero folding), `302` redirect, `404`/`422`, and Brief §8 Scenarios 1, 2, 3 on SQLite.
  - **H6 Real PostgreSQL 18 & Fault Safety (`tests/h6_http_and_pdo.rs`):** All 5 Brief §8 transactional Invoice scenarios verified end-to-end, including Scenario 4 (two concurrent HTTP requests racing for the last 1 unit under `SELECT ... FOR UPDATE` on real PostgreSQL 18 → exactly one `201` + one `409 Conflict`, `stock_qty=0`, zero oversell) and Scenario 5 (TCP drop during `COMMIT` → `PDOException` SQLSTATE `08006` uncertain outcome, `inTransaction() === false`, zero automatic retry).
  - **Core Safety Boundary:** Core `phpx` crate strictly enforces `#![forbid(unsafe_code)]`; `libsqlite3` FFI is isolated in audited `crates/phpx-pdo-sqlite`; PostgreSQL driver (`src/pdo_pgsql.rs`) is 100% safe-Rust wire protocol v3.0. Zero `libphp`/Zend in execution path.
  - **Honest Ecosystem Scope:** Unmodified Composer 2.9.5, Laravel 13, Symfony, and WordPress do not yet boot; exact remaining extensions & engine hooks are documented in `docs/H5_COMPOSER_LARAVEL_GAPS.md` and `docs/H6_HTTP_PDO_AND_LARAVEL_STATUS.md`.
  - All Rust workspace tests (`35/35` debug & release), comparator self-tests (`9/9`), and PHPT adapter tests (`5/5`) green under `clippy -D warnings` and `rustfmt --check`.
- **Pending difference / objective:** Begin **H7** (supervisor + worker pool, per-request resource budgets, capability profile, sustained A/B/A isolation stress & fault injection) or progressively close the remaining Laravel 13 extensions (`ext-pcre`, `ext-mbstring`, `ext-hash`, `DateTimeImmutable`, `ArrayAccess`/`IteratorAggregate`).
- **Exact reproduction command (from repo root):**
  ```bash
  cargo fmt --all -- --check && \
  cargo clippy --workspace --all-targets --locked -- -D warnings && \
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --stage 4 && \
  python3 tools/compat/verify_h6_parity.py --php .local/php-8.5.14/bin/php --engine target/release/phpx --json /tmp/h6-check.json
  ```

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **php-src commit:** `190cfe4561e2cb241c255bb77e81eb51312faf2b` (tag `php-8.5.14`)
- **PostgreSQL verified locally:** PostgreSQL `18` (`/usr/lib/postgresql/18/bin/`)
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `phpx 0.1.0-alpha.0` (`--release --locked`, core `#![forbid(unsafe_code)]`)
- **Latest compatibility reports:** `reports/h6-stage4-release.json` (**20 of 20 PASS**), `reports/h5-phpt-lang.json` (**10 of 10 PASS**), `reports/h6-invoice-parity.json` (**10 of 10 PASS**)

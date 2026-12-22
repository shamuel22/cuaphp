# H6 Report: Classic HTTP Runtime, PDO (SQLite & PostgreSQL) & Transactional Invoice Parity

> **Historical report.** It describes the state at the end of this milestone. Many of the gaps it lists have since been closed. The current state is in [COMPATIBILITY.md](../COMPATIBILITY.md) and [MIGRATION.md](MIGRATION.md).

> **Honest Scope Statement:** Milestone H6 delivers PHPX's Classic per-request HTTP server, real transactional PDO drivers (SQLite & PostgreSQL), and full verification of the Brief §8 transactional Invoice Reference Application (`examples/invoice-app/public/index.php`) against both pinned PHP `8.5.14` and real PostgreSQL 18. Unmodified Laravel 13, Symfony, and WordPress do **not** yet boot on PHPX because the remaining extensions and engine hooks documented in [`docs/H5_COMPOSER_LARAVEL_GAPS.md`](H5_COMPOSER_LARAVEL_GAPS.md) (`ext-pcre`, `ext-mbstring`, `ext-openssl`, `ext-hash`, `ext-curl`, `ext-dom`/`xml`, `ext-fileinfo`, `ext-filter`, `ext-ctype`, `ext-tokenizer`, `DateTimeImmutable`, and native `ArrayAccess`/`IteratorAggregate` dispatch) remain pending.

## 1. Delivered Architecture

### Classic HTTP Runtime (`src/http.rs`)
- **CLI entrypoints:** `phpx serve --host 127.0.0.1 --port <port> --root <dir> [--router <file>]` and PHP-compatible `phpx -S <host:port> [-t <docroot>] [router.php]`.
- **Strict per-request execution isolation:** Every incoming HTTP request constructs a fresh `Vm::new(...)` with isolated heap, superglobals (`$_GET`, `$_POST`, `$_COOKIE`, `$_REQUEST`, `$_SERVER`, `$_SESSION`), `php://input`, HTTP headers, and PDO connections.
- **HTTP semantics:** Multi-threaded request handling for real concurrency, `header()`, `http_response_code()`, `setcookie()`, `headers_sent()`, `headers_list()`, multiple `Set-Cookie` headers preserved without folding, 302 redirects, 404/422/500 responses, HTML escaping (`htmlspecialchars`), file-backed sessions (`session_start()`, `session_id()`, `session_destroy()`), and no duplicate response after output/headers have been produced.

### PDO Persistence (`src/pdo.rs`, `src/pdo_pgsql.rs`, `crates/phpx-pdo-sqlite`)
- **Core `#![forbid(unsafe_code)]` preserved:** Core `phpx` remains 100% safe Rust.
- **SQLite 3 (`crates/phpx-pdo-sqlite`):** Isolated, audited FFI boundary crate linking system `libsqlite3` (`SQLITE_TRANSIENT` parameter copies, `sqlite3_close_v2` `Drop` cleanup, `sqlite3_busy_timeout`, SQLSTATE `23000` constraint mapping).
- **PostgreSQL (`src/pdo_pgsql.rs`):** Pure safe-Rust PostgreSQL v3.0 wire protocol directly over `std::net::TcpStream` supporting Startup handshake, Simple Query (`BEGIN`/`COMMIT`/`ROLLBACK`/DDL), Extended Query Protocol (`Parse`/`Bind`/`Describe`/`Execute`/`Sync`), exact SQLSTATE parsing (`23505`, `40001`, `08006`), and explicit uncertain-COMMIT reporting without automatic retry.
- **PDO API:** `PDO`, `PDOStatement`, `PDOException` (with SQLSTATE `getCode()`), positional `?` and named `:param` placeholder rewriting, `FETCH_ASSOC`/`FETCH_NUM`/`FETCH_BOTH`, `fetch()`, `fetchAll()`, `fetchColumn()`, `rowCount()`, `lastInsertId()`, `beginTransaction()`, `commit()`, `rollBack()`, `inTransaction()`.

## 2. Brief §8 Transactional Invoice Verification Matrix

All 5 mandatory transactional Invoice scenarios were verified using the unmodified PHP application [`examples/invoice-app/public/index.php`](../examples/invoice-app/public/index.php):

| Scenario | Description | SQLite (PHP 8.5.14 vs PHPX) | Real PostgreSQL 18 (PHPX) |
|---|---|---|---|
| **1. Happy path** | Company A, 10 units → invoice 2 @ 12,500 cents | **PASS** — HTTP `201`, `total_cents=25000`, 1 invoice, 1 line, `stock_qty=8` (`reports/h6-invoice-parity.json`) | **PASS** — HTTP `201`, `total_cents=25000`, `stock_qty=8` |
| **2. Idempotent retry** | Same `(company_id, idempotency_key)` | **PASS** — HTTP `200`, `idempotent_replay=true`, still 1 invoice & `stock_qty=8` | **PASS** — HTTP `200`, `idempotent_replay=true`, `stock_qty=8` |
| **3. Pre-COMMIT rollback** | Exception thrown after inventory deduction before `COMMIT` | **PASS** — HTTP `500`, full rollback: `stock_qty=10`, 0 invoices, 0 lines | **PASS** — HTTP `500`, full rollback verified |
| **4. Concurrent contention** | Two concurrent HTTP requests racing for last 1 unit with distinct keys (`SELECT ... FOR UPDATE`) | N/A (row-level contention verified on real PostgreSQL) | **PASS** — exactly one HTTP `201` and one HTTP `409 Conflict`, `stock_qty=0`, 0 oversell |
| **5. COMMIT connection drop** | TCP socket drops during `COMMIT` | Verified on PostgreSQL v3 wire protocol mock (`pgsql_commit_drop_reports_uncertain_08006_and_never_retries`) | **PASS** — throws `PDOException` SQLSTATE `08006` (uncertain outcome), `inTransaction() === false`, **commit count = 1 (zero auto-retry)** |

Additional HTTP checks verified with exact PHP `8.5.14` parity (`reports/h6-invoice-parity.json`):
- Multi-`Set-Cookie` preservation (`set_cookie_count == 2`, zero folding)
- HTML escaping (`htmlspecialchars` on `?company=...`)
- `302` redirect (`Location: /`)
- `404 Not Found` and `422 Unprocessable Entity`
- `A → B → A` session isolation across concurrent requests on PHPX (`classic_http_cookies_escaping_redirects_sessions_and_isolation`)

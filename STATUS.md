# Development Status

## Resume Context

- **Active milestone:** All Opus audit P0/P1 & remaining engine/PDO contracts closed — ready for **H7 (Maintainable Service, Isolation, Budgets & Resilience)** and **Tier 1 Ecosystem Extensions (`ext-openssl`, `ext-curl`, `ext-phar`, `ext-zip`, `pdo_mysql`, `ext-bcmath`)**
- **Session date:** 2026-12-21
- **Last verified commit:** `main` (remaining engine & PDO contracts closed: `Exception` subclasses, shared `include` scope + `global`, destructuring, `...$args`, `$this->items[] = $x`, user `Iterator` in `foreach`, `PDOStatement::bindParam()` by-ref, PostgreSQL SCRAM-SHA-256 + TLS via `crates/phpx-openssl`)
- **What works (with evidence):**
  - **20 honest built-in PHP modules (`phpx -m`):** `Core`, `ctype`, `date`, `dom`, `fileinfo`, `filter`, `hash`, `json`, `mbstring`, `pcre` (`libpcre2-8`), `PDO`, `pdo_pgsql` (safe-Rust wire v3.0), `pdo_sqlite` (`libsqlite3`), `Reflection`, `session`, `SPL`, `standard`, `tokenizer`, `xml`, `zlib` (`libz`).
  - **Engine hooks & modern syntax:** `static function`/`static fn`, casts `(int)`/`(float)`/`(string)`/`(bool)`/`(array)`/`(object)`, bitwise ops (`&`, `|`, `^`, `~`, `<<`, `>>`), `**`, `<=>`, `?:`, `??=`, heredoc/nowdoc, hex/bin/oct/sci numbers, shebang `#!`, `<?=`, `const`, `ob_start`/`ob_get_clean`, `ArrayAccess`, `Countable`, `__toString()`, `JsonSerializable`, `__invoke()`, `IteratorAggregate`.
  - **Independent Claude Opus Adversarial Audit (`00a83c7`):** P0 security & soundness fixes applied and regression-tested in `tests/h6_extensions_and_audit_fixes.rs`:
    - HTTP path traversal, dotfile (`.env`), non-PHP execution, `Content-Length` DoS (`413`), header CRLF response splitting, predictable/fixated session IDs, session `.tmp` race, duplicate `Content-Length`, and `HEAD` body suppression.
    - `exit()` propagation across nested native/callback frames (`array_map`, magic methods).
    - GC root completeness (superglobals, constants, class constants, enum cases, shutdown/error callbacks) + unconditional generation checks in release builds.
    - SQLite FFI `c_int::try_from` length guard (closing >2 GiB UB) and last-statement `changes` accuracy.
    - PDO UTF-8 safe SQL placeholder scanner (comments, quoted identifiers, `??`, `::`) + `SQLSTATE[HY093]` on missing bindings + `PDO::quote()`.
    - `json_encode` visibility filtering (never leaks `private`/`protected` properties), static method visibility enforcement, array copy refcount-1 alias unwrapping, `InvalidArgumentException` -> `LogicException` hierarchy, and `str_repeat`/`range` allocation bounds.
  - **Built-in `phpinfo()`:** CLI plain-text and HTTP HTML renderer (`src/phpinfo.rs`, `examples/phpinfo/index.php`, `tests/phpinfo.rs`) with `INFO_*` constants, output buffering support, embedded PHPX logo, and strict HTML escaping on live superglobals.
  - **Opus 5.6 audit P0/P1 round:** see the `Fixed` section of `CHANGELOG.md`; 25 regression tests in `tests/h7_opus_audit_p1.rs` (zero-leak heap checks + PHP 8.5 golden outputs).
  - **Remaining engine & PDO contracts closed (`tests/h7_remaining_contracts.rs`):** user classes extending `Exception`/`RuntimeException` (custom constructors + `parent::__construct`, `instanceof`, `previous` chaining, callbacks, `Generator::throw()`), shared variable scope in `include`/`require` (including `$this`) + `global $x`, array destructuring (`[$a, $b] = ...`, `list(...)`, keyed, skipped, nested), argument unpacking (`...$args` across functions, methods, constructors, built-ins, named keys, generators), property array append & nested writes (`$this->items[] = $x`, `$obj->map['k'][] = $v`), user `Iterator`/`IteratorAggregate` in `foreach`, `PDOStatement::bindParam()` by reference, and real PostgreSQL SCRAM-SHA-256 + TLS (`sslmode=require`/`verify-ca`/`verify-full` via audited `crates/phpx-openssl`).
  - **Verification:** `78/78` Rust workspace tests PASS (release), `20/20` Stage 4 differential PASS, `10/10` official `php-src/run-tests.php` PASS, `10/10` HTTP/PDO Invoice parity vs PHP `8.5.14` PASS, real PostgreSQL 18 TLS + SCRAM-SHA-256 PASS, and all `5/5` Brief §8 Invoice scenarios PASS on SQLite & real PostgreSQL 18.
- **Next atomic objective (H7 & Tier 1 ecosystem):**
  1. Execute **H7** (supervisor + worker architecture, independent resource budgets, restricted capability profile, mandatory **A -> B -> A** cross-request isolation suite, Tokio async I/O reactor, and queue worker soak).
  2. Expand official `php-src/run-tests.php` parity (`tests/lang/`, `ext/standard/`, `ext/spl/`) and implement Tier 1 adoption extensions (`ext-openssl`, `ext-curl`, `ext-phar`, `ext-zip`, `pdo_mysql`, `ext-bcmath`).
  3. Run differential + HTTP parity suites in GitHub Actions CI.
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

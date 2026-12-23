# Development Status

## Resume Context

- **Active milestone:** H9, release candidate `0.1.0-rc.5` (**renamed from PHPX to cuaPHP / `cphp`**; 0 critical, 0 high, 0 medium open). A stable `0.1.0` now only needs the 24-hour soak and second-machine verification of the exact `cphp` binary.
- **Session date:** 2026-12-23
- **Last verified version:** `0.1.0-rc.5` (`cphp`, 209 workspace tests, differential and HTTP parity with each optimization on and off, 6,752 of 14,069 PHPT tests)
- **What works (with evidence):**
  - **16 built-in PHP modules (`cphp -m`):** `Core`, `ctype`, `date`, `filter`, `hash`, `json`, `mbstring`, `pcre` (`libpcre2-8`), `PDO`, `pdo_pgsql` (safe-Rust wire v3.0), `pdo_sqlite` (`libsqlite3`), `Reflection`, `session`, `SPL`, `standard`, `zlib` (`libz`).
  - **Engine hooks & modern syntax:** `static function`/`static fn`, casts `(int)`/`(float)`/`(string)`/`(bool)`/`(array)`/`(object)`, bitwise ops (`&`, `|`, `^`, `~`, `<<`, `>>`), `**`, `<=>`, `?:`, `??=`, heredoc/nowdoc, hex/bin/oct/sci numbers, shebang `#!`, `<?=`, `const`, `ob_start`/`ob_get_clean`, `ArrayAccess`, `Countable`, `__toString()`, `JsonSerializable`, `__invoke()`, `IteratorAggregate`.
  - **Independent Claude Opus Adversarial Audit (`00a83c7`):** P0 security & soundness fixes applied and regression-tested in `tests/h6_extensions_and_audit_fixes.rs`:
    - HTTP path traversal, dotfile (`.env`), non-PHP execution, `Content-Length` DoS (`413`), header CRLF response splitting, predictable/fixated session IDs, session `.tmp` race, duplicate `Content-Length`, and `HEAD` body suppression.
    - `exit()` propagation across nested native/callback frames (`array_map`, magic methods).
    - GC root completeness (superglobals, constants, class constants, enum cases, shutdown/error callbacks) + unconditional generation checks in release builds.
    - SQLite FFI `c_int::try_from` length guard (closing >2 GiB UB) and last-statement `changes` accuracy.
    - PDO UTF-8 safe SQL placeholder scanner (comments, quoted identifiers, `??`, `::`) + `SQLSTATE[HY093]` on missing bindings + `PDO::quote()`.
    - `json_encode` visibility filtering (never leaks `private`/`protected` properties), static method visibility enforcement, array copy refcount-1 alias unwrapping, `InvalidArgumentException` -> `LogicException` hierarchy, and `str_repeat`/`range` allocation bounds.
  - **Built-in `phpinfo()`:** CLI plain-text and HTTP HTML renderer (`src/phpinfo.rs`, `examples/phpinfo/index.php`, `tests/phpinfo.rs`) with `INFO_*` constants, output buffering support, embedded cuaPHP Hispaniolan cuckoo logo, and strict HTML escaping on live superglobals.
  - **Opus 5.6 audit P0/P1 round:** see the `Fixed` section of `CHANGELOG.md`; 25 regression tests in `tests/h7_opus_audit_p1.rs` (zero-leak heap checks + PHP 8.5 golden outputs).
  - **Remaining engine & PDO contracts closed (`tests/h7_remaining_contracts.rs`):** user classes extending `Exception`/`RuntimeException` (custom constructors + `parent::__construct`, `instanceof`, `previous` chaining, callbacks, `Generator::throw()`), shared variable scope in `include`/`require` (including `$this`) + `global $x`, array destructuring (`[$a, $b] = ...`, `list(...)`, keyed, skipped, nested), argument unpacking (`...$args` across functions, methods, constructors, built-ins, named keys, generators), property array append & nested writes (`$this->items[] = $x`, `$obj->map['k'][] = $v`), user `Iterator`/`IteratorAggregate` in `foreach`, `PDOStatement::bindParam()` by reference, and real PostgreSQL SCRAM-SHA-256 + TLS (`sslmode=require`/`verify-ca`/`verify-full` via audited `crates/cuaphp-openssl`).
  - **Verification:** `209/209` Rust workspace tests PASS (debug and release), `20/20` Stage 4 differential PASS, `10/10` HTTP/PDO Invoice parity vs PHP `8.5.14` PASS (in-process & supervised, across all 7 optimization modes), `6,752/14,069` frozen official PHPT PASS, real PostgreSQL TLS + SCRAM-SHA-256 PASS, and all `5/5` Brief §8 Invoice scenarios PASS.
  - **Security audit (`SECURITY.md`):** unit-by-unit review, independent verification, and cross-component runtime review complete with AI models. All 4 high-severity, 45 medium-severity (43 + 2 cross-component), and the highest-impact low-severity findings are fixed with regression tests in `tests/h10_security_audit.rs` and `crates/cuaphp-pdo-sqlite`.
  - **H7 service:** supervisor and workers, budgets, restricted profile, drain, reload, rollback (`docs/SERVICE.md`, ADR-002; `tests/h7_service.rs`, `tests/h7_budgets.rs`).
  - **H8 optimizations:** code cache, preload, and bootstrap snapshot, off by default (`docs/OPTIMIZATIONS.md`; `tests/h8_optimizations.rs`, `tools/compat/matrix.py`). Benchmarks in `reports/h8-benchmarks.md`: cuaPHP starts faster than PHP but runs code much slower.
- **Known gaps:** execution speed; Reflection; fibers and property hooks; tokenizer, DOM, cURL, and Phar; multipart uploads; and the gaps listed in `COMPATIBILITY.md`.
- **Next objectives:**
  1. Complete the 24-hour soak (`docs/SOAK.md`) and clean second-machine verification of the exact `cphp 0.1.0-rc.5` binary to graduate `0.1.0`.
  2. Begin `0.2.0` on `dev/0.2.0`: VM performance (CoW strings, `array_shift()`, dispatch, HTTP concurrency), complete `Reflection`, `Fiber`, real `tokenizer`, and Tier 1 ecosystem extensions (`pdo_mysql`, `ext-openssl`, `ext-curl`, `ext-phar`, `ext-zip`, `ext-bcmath`).
- **Exact reproduction command (from repo root):**
  ```bash
  cargo fmt --all -- --check && \
  cargo clippy --workspace --all-targets --locked -- -D warnings && \
  cargo test --workspace --release --locked && \
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --engine target/release/cphp --stage 4 && \
  python3 tools/compat/verify_h6_parity.py --php .local/php-8.5.14/bin/php --engine target/release/cphp --json /tmp/h6-check.json && \
  python3 tools/compat/verify_h6_parity.py --php .local/php-8.5.14/bin/php --engine target/release/cphp --serve --json /tmp/h6-serve.json
  ```

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **php-src commit:** `190cfe4561e2cb241c255bb77e81eb51312faf2b` (tag `php-8.5.14`)
- **PostgreSQL verified locally:** PostgreSQL `18` (`/usr/lib/postgresql/18/bin/`)
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` · `cuaphp 0.1.0-rc.5` (`cphp`, `--release --locked`, core `#![forbid(unsafe_code)]`)

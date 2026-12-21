# Development Status

## Resume Context

- **Active milestone:** H6 + Core Composer/Laravel Extensions + Claude Opus P0 Security/Soundness Audit Fixes complete — next: **Opus P1 Engine Contracts (unify Throwable/Closure/Generator as objects, `static $var`, `include` scope sharing, `Arc<FunctionChunk>` perf) & H7**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending commit (prior commit: `00a83c7`)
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
  - **Verification:** `42/42` Rust workspace tests PASS (release), `20/20` Stage 4 differential PASS, `10/10` official `php-src/run-tests.php` PASS, `10/10` HTTP/PDO Invoice parity vs PHP `8.5.14` PASS, and all `5/5` Brief §8 Invoice scenarios PASS on SQLite & real PostgreSQL 18.
- **Next atomic objective (Opus P1 + Composer/Laravel boot):**
  1. Unify `Throwable` (allowing `class MyEx extends Exception`), `Closure` (`$this` binding + `Closure` type hint), and `Generator` (full frame save across `foreach`) as real heap objects; allow exceptions to cross callbacks/generators.
  2. Support `static $var = init;` inside functions, shared variable scope in `include`/`require`, `[]` constant default expressions, `__callStatic`, and array destructuring `[$a, $b] = $arr`.
  3. Switch `FunctionChunk` & `ClassDef` to `Arc<...>` (eliminating per-call bytecode cloning identified by Opus) and run differential + HTTP parity suites in GitHub Actions CI.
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

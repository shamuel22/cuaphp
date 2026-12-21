# Development Status

## Resume Context

- **Active milestone:** H0 complete — ready to begin **H1 (First End-to-End Execution)**
- **Session date:** 2026-12-21
- **Last verified commit:** Pending H0 closure commit (prior commit: `d0f9e3c`)
- **What works (with evidence):**
  - Repository bootstrapped on `main` with English-default `README.md` + `assets/logo.png`, `README.es.md`, MIT `LICENSE`, governance docs, GitHub Issue templates, and 31 standard repository labels.
  - Official **PHP 8.5.14 CLI** compiled locally (SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`).
  - Comparator self-tests pass (`9/9 OK`).
  - Repeatable reference baselines captured in `reports/ref-8.5.14-stage1-initial.json` (3/3 `REF`) and `reports/ref-8.5.14-stage4-initial.json` (20/20 `REF`), including exact byte verification (`41 00 42 ff`, `31 34 0a`, `39 32 39 38 0a`).
  - Negative 1-byte output diff control verified (`DIFF out` on all 3 Stage 1 cases, exit code `1`).
  - Candidate Rust PHP engines empirically evaluated and decision recorded in `docs/adr/ADR-001-core-architecture-and-reuse.md` (decision: clean-room `#![forbid(unsafe_code)]` Rust core with byte-first pipeline and register VM).
- **Pending difference / objective:** No `phpx` runtime binary exists yet. Next objective is **H1**: initialize Cargo package (`lib` + thin `phpx` CLI), byte-safe source/lexer/parser, verified register bytecode, minimal VM, and pass Stage 1 (`1_01_hello.php`, `1_02_bytes.php`, `1_03_precedence.php`) + unseen variants + PHP-less execution check.
- **Exact reproduction command (from repo root):**
  ```bash
  python3 -B tools/compat/test_comparator.py
  python3 tools/compat/compare.py --php .local/php-8.5.14/bin/php --stage 1
  ```
- **Next single-session task:** Initialize the H1 Cargo package (`Cargo.toml`, `rust-toolchain.toml`, `Cargo.lock`, GitHub Actions CI) with `#![forbid(unsafe_code)]`, byte-safe output sink, minimal register VM unit test, and Stage 1 execution.
- **Open decisions & review triggers:** `ADR-001` accepted; revisit parser adapter reuse only if H4–H5 grammar maintenance becomes a bottleneck and a byte-safe external parser satisfies our criteria.

## Reference Execution Manifest

- **Reference PHP CLI:** `PHP 8.5.14 (cli) (built: Dec 21 2026 17:48:40) (NTS)` · SHA-256 `20b0ccb22d91001b18ce1616d10160ca186d2f435ad09746cfeac0555c25ba86`
- **Compiled PHP modules:** `Core ctype date dom fileinfo filter hash iconv json lexbor libxml openssl pcre PDO pdo_sqlite Phar posix random Reflection session SimpleXML SPL sqlite3 standard tokenizer uri xml xmlreader xmlwriter Zend OPcache zlib`
- **Effective PHP flags:** `-n -d display_errors=stderr -d log_errors=0 -d error_reporting=-1 -d html_errors=0 -d date.timezone=UTC -d opcache.enable_cli=0`
- **php-src commit & PHPT selection:** Pending H2 freeze
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` (candidate binary starts in H1)
- **Host platform:** Linux `7.0.0-48-generic` `x86_64` (Ubuntu), `LC_ALL=C`, `TZ=UTC`
- **Reference application / DB:** Not yet active (H5–H6)
- **Latest compatibility reports:** `reports/ref-8.5.14-stage1-initial.json` (`3 REF, 0 errors`), `reports/ref-8.5.14-stage4-initial.json` (`20 REF, 0 errors`)

## Session Exit Criteria (H0)

- [x] Minimal cases verified against pinned reference PHP `8.5.14`.
- [x] Negative 1-byte diff control verified (`DIFF out`, exit code `1`).
- [x] All comparator self-tests (`9/9`) preserved and passing.
- [x] `ADR-001` written with empirical build/test evidence and reversal criteria; next H1 task recorded.

# Changelog

All notable changes to PHPX will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and PHPX adheres to independent [Semantic Versioning](https://semver.org/) (separate from the target PHP version).

## [Unreleased]

### Added
- Initial repository structure with English-default `README.md`, Spanish `README.es.md`, and PHPX pangolin mascot (`assets/logo.png`).
- MIT `LICENSE`, `STATUS.md`, `COMPATIBILITY.md`, `CONTRIBUTING.md`, `SECURITY.md`, and GitHub Issue templates.
- Differential compatibility harness and 20 staged PHP test cases under `tools/compat/`.
- Certified PHP `8.5.14` reference captures (`reports/ref-8.5.14-stage1-initial.json`, `reports/ref-8.5.14-stage4-initial.json`).
- `docs/adr/ADR-001-core-architecture-and-reuse.md` recording empirical candidate engine evaluation and clean-room safe-Rust core decision.
- H1 clean-room safe-Rust core (`#![forbid(unsafe_code)]`): `source`, byte-safe `syntax` (lexer + Pratt parser), `compiler`, verified register `bytecode`, `value`, `vm` (with step budget), `host`, and thin `phpx` CLI passing Stage 1 (`3/3 PASS` vs PHP `8.5.14`) and PHP-less execution checks.
- GitHub Actions CI workflow (`.github/workflows/ci.yml`) enforcing `rustfmt`, `clippy -D warnings`, debug/release tests, comparator self-tests, and PHP-less binary verification.
- H2 control flow, scalar semantics, and diagnostics: PHP 8.5 loose/strict comparison (`==`, `===`, `<`, `<=`, `>`, `>=`), short-circuit `&&`/`||`, `++`/`--`, compound assignments, `if`/`elseif`/`else`, `while`, `do-while`, `for`, `switch`, `break`/`continue`, `exit()`/`die()`, `var_dump()`, `@` suppression, undefined-variable warnings (`9/9` Stage 2 PASS), and strict partial `TEST/FILE/EXPECT` PHPT runner (`6/6` official `php-src` `190cfe45` `tests/lang/001-006.phpt` PASS).

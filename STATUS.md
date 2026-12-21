# Development Status

## Resume Context

- **Active milestone:** H0 — Reference Baseline & Architecture Decision (`ADR-001`)
- **Session date:** 2026-12-21
- **Last verified commit:** Pending Phase 0 initial setup commit
- **What works (with evidence):** Repository initialized with English-default documentation, mascot logo, MIT license, and differential test harness in `tools/compat/`.
- **Pending difference / objective:** Capture official PHP 8.5.14 CLI reference baselines (`reports/ref-stage1-initial.json` through Stage 4), verify negative 1-byte diff control, and complete `docs/adr/ADR-001-core-architecture-and-reuse.md`.
- **Exact reproduction command (from repo root):**
  ```bash
  python3 -B tools/compat/test_comparator.py
  ```
- **Next single-session task:** Verify PHP 8.5.14 reference captures and evaluate candidate Rust PHP codebases for `ADR-001`.
- **Open decisions & review triggers:** Core architecture choice (build clean-room Rust VM vs reuse/fork/contribute to an existing Rust PHP engine) — to be finalized in `ADR-001`.

## Reference Execution Manifest

- **Reference PHP CLI:** PHP 8.5.14 (64-bit, CLI SAPI, NTS — pending build completion & SHA-256 recording)
- **Effective PHP flags:** `-n -d display_errors=stderr -d log_errors=0 -d error_reporting=-1 -d html_errors=0 -d date.timezone=UTC -d opcache.enable_cli=0`
- **php-src commit & PHPT selection:** Pending H2 freeze
- **Rust toolchain & candidate build:** `rustc 1.97.1` / `cargo 1.97.1` (no candidate binary yet — H1)
- **Host platform:** Linux `x86_64`, `LC_ALL=C`, `TZ=UTC`
- **Reference application / DB:** Not yet active (H5–H6)
- **Latest compatibility report:** Pending H0 capture

## Session Exit Criteria

- [ ] Minimal case verified against pinned reference PHP.
- [ ] Negative control and at least one independent variant added.
- [ ] All previously passing tests preserved without regressions.
- [ ] Remaining uncertainties and next exact reproduction command recorded.

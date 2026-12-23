# Contributing to cuaPHP

Thank you for your interest in cuaPHP. Every contribution is guided by a single contract: **keep PHP's observable semantics intact while building a safer, faster runtime in Rust.**

## Core Rules

1. **Official PHP is the behavioral oracle.** Always verify expected behavior against the pinned official PHP CLI (`8.5.14` for the initial profile) before writing code.
2. **One observable difference per unit of work.** Break broad tasks down into minimal, explainable cases (e.g., *"string key `'08'` loses its leading zero on array insert"*).
3. **Never fake compatibility.** Do not suppress warnings, patch `vendor/`, pass `--ignore-platform-reqs`, fake `ext-*` availability, add framework-specific VM hacks, or call Zend/PHP from the runtime.
4. **Safe Rust core.** Core engine crates enforce `#![forbid(unsafe_code)]`. Any unavoidable FFI must live in a dedicated, audited boundary crate with explicit ownership, lifetime, thread-safety, and error contracts.
5. **Evidence-backed performance.** Never claim speedups or memory reductions without controlled, reproducible benchmarks run with alternating engine order and full raw data.
6. **English by default.** All code, comments, documentation, commit messages, PRs, and GitHub Issues are written in English (except maintained translations like `README.es.md`).

## Development Workflow

1. Check open issues and `STATUS.md`. If working on a GitHub Issue, comment to claim it before opening a branch.
2. Create a minimal `.php` reproducer and run it against pinned official PHP CLI.
3. Add three checks for every behavioral change:
   - A **positive test** verifying the rule.
   - A **negative / error test** (diagnostics, syntax errors, edge cases).
   - An **anti-hardcoding variant** proving the implementation handles the general rule.
4. Implement the smallest architecturally sound change.
5. Run all quality gates before committing:
   ```bash
   # Once Cargo workspace is initialized (H1+):
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked
   cargo test --workspace --release --locked

   # Differential test suite:
   python3 -B tools/compat/test_comparator.py
   python3 tools/compat/compare.py --php /path/to/php-8.5.14 --engine target/release/cphp --stage <N>
   ```
6. Update `STATUS.md` (and `COMPATIBILITY.md` / `CHANGELOG.md` when applicable).

## Commit Messages

Use [Conventional Commits](https://www.conventionalcommits.org/) in English:
- `feat(vm): add register multiplication and addition instructions`
- `fix(array): preserve string key "08" without integer coercion`
- `test(compat): add differential regression for foreach reference alias`
- `docs(adr): record ADR-001 core architecture decision`

Reference related issues with `Refs #<N>` or `Fixes #<N>`.

## License

By contributing to cuaPHP, you agree that your contributions will be licensed under the [MIT License](LICENSE).

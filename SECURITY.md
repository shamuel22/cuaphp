# Security Policy

## Project Maturity Notice

PHPX is currently in an **early experimental development stage** and must **not** be used in production until a supported profile is formally validated and released.

## Reporting a Vulnerability

If you discover a security vulnerability, memory safety issue, cross-request data leak, capability bypass, or denial-of-service vector in PHPX:

1. **Do not open a public GitHub Issue** with exploit details.
2. Report it privately using GitHub's **Private Vulnerability Reporting** (Security Advisories) on `shamuel22/phpx`, or contact the maintainer directly.
3. Include:
   - Affected commit SHA or release tag and target platform.
   - Minimal reproduction script and exact runtime flags.
   - Observed impact and expected safe behavior.

We will acknowledge receipt as promptly as possible, coordinate a verified fix with regression tests, and credit reporters if desired upon disclosure.

## Security Architecture Commitments

- **Safe Rust Core:** Core compiler and VM crates enforce `#![forbid(unsafe_code)]`.
- **Audited FFI Boundaries:** Any native C/C++ library integration (TLS, cryptography, CSPRNG, database clients) is isolated outside the core engine with explicit ownership, lifetime, error-handling, and provenance documentation.
- **Cryptography:** Security-sensitive primitives (TLS, password hashing, random number generation) must use established, maintained implementations—never ad-hoc substitutions.
- **Isolation Boundaries:** An in-process VM alone is not a sandbox for hostile untrusted code. Multi-tenant isolation requires OS-level boundaries alongside PHPX's request isolation and resource budgets.
- **Service:** `docs/SERVICE.md` states what the worker processes, budgets, and restricted profile guarantee, and what they do not.

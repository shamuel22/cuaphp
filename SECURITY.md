# Security Policy

## Project Maturity Notice

PHPX is currently in an **early experimental development stage** and must **not** be used in production until a supported profile is formally validated and released.

## Reporting a Vulnerability

If you discover a security vulnerability, memory safety issue, cross-request data leak, capability bypass, or denial-of-service vector in PHPX:

1. **Do not open a public GitHub Issue** with exploit details.
2. Report it privately: on the repository's **Security** tab, choose **Report a vulnerability**. If that button is not there, open an issue that only asks for a private contact, without any details of the problem.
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

## Native Code Audit

`unsafe` code exists only in five small crates, each of which exposes a safe interface. The engine (`src/`) forbids it. Every `unsafe` block states why it is sound, and Clippy rejects one that does not (`undocumented_unsafe_blocks`).

| Crate | Library | What crosses the boundary |
|---|---|---|
| `phpx-openssl` | OpenSSL | One TLS client connection per value. It owns its socket and closes it after OpenSSL has let go of it. TLS 1.2 or later. |
| `phpx-pdo-sqlite` | SQLite | One connection per value. Statements never leave a call. Text and blobs are copied in both directions. |
| `phpx-pcre2` | PCRE2 | One compiled pattern per value. Match data never leaves a call. |
| `phpx-zlib` | zlib | Nothing: each call takes and returns bytes. |
| `phpx-os` | glibc | Numbers, and the memory allocator. No pointers or descriptors. |

Last audited before release `0.1.0-rc.1`. Findings, all fixed:

- `phpx-openssl`: the socket's timeout was ignored inside TLS, so a silent PostgreSQL server could hold a worker until the supervisor killed it. Errors left by an earlier call could be reported for the next one.
- `phpx-zlib`: inputs over 4 GiB were cut off without an error.
- `phpx-pcre2`: after an empty match, the next search could start inside a UTF-8 character and fail.
- `phpx-pdo-sqlite`: the deadline SQLite reads while a statement runs was held in a `Box`, whose aliasing rules do not allow that. It is now shared explicitly.

Known limits:

- A regular expression is limited by `pcre.backtrack_limit` (1,000,000), `pcre.recursion_limit` (100,000), and 64 MiB of match heap, not by the script's time budget. Raising the limits raises the time one call can take.
- Memory that these libraries allocate does not count towards `memory_limit`. In the service, the address-space limit of each worker covers it.

There are no third-party Rust dependencies. [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists the libraries and their licences. Security fixes for them come from the operating system. Restart the service after installing one.

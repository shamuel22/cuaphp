# Security Policy

## Supported Versions

| Version | Security fixes |
|---|---|
| `0.1.x` | Yes (latest `0.1.x` patch release) |
| `0.1.0-rc.1` – `0.1.0-rc.5` | No. Upgrade to `0.1.0`. (`0.1.0-rc.4` preceded the `cuaPHP` rename, `0.1.0-rc.3` has 2 known medium-severity defects, `0.1.0-rc.2` has 43 medium-severity defects, and `0.1.0-rc.1` also four of high severity) |

cuaPHP `0.1.0` (`cphp`, formerly PHPX) is **stable for its declared profile** (Linux x86-64 CLI and `cphp serve`, verified by a 24-hour soak test and second-machine clean build). No person or company outside the project has audited it yet, and low-severity findings remain deferred to `0.2.0`. Evaluate it against your own threat model before exposing it to untrusted traffic. Its supported profile is stated in [README.md](README.md), and how fixes are made in [docs/SERVICE.md](docs/SERVICE.md#maintenance-policy).

## Reporting a Vulnerability

If you discover a security vulnerability, memory safety issue, cross-request data leak, capability bypass, or denial-of-service vector in cuaPHP:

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
- **Isolation Boundaries:** An in-process VM alone is not a sandbox for hostile untrusted code. Multi-tenant isolation requires OS-level boundaries alongside cuaPHP's request isolation and resource budgets.
- **Service:** `docs/SERVICE.md` states what the worker processes, budgets, and restricted profile guarantee, and what they do not.

## Security Audit of the Engine

After `0.1.0-rc.1`, the whole repository was audited with AI models (Claude Opus 5.6, following Cloudflare's [security-audit-skill](https://github.com/cloudflare/security-audit-skill)): unit-by-unit review, independent second-pass verification, and a final runtime cross-component review on `0.1.0-rc.3`. **This does not replace an audit by an outside person or company.** There was no long-running sanitizer fuzzing, and the system C libraries were not audited.

- **Critical:** none found.
- **High:** four, all fixed in `0.1.0-rc.2` with regression tests. The [changelog](CHANGELOG.md) describes them.
- **Medium:** 43 fixed in `0.1.0-rc.3`, plus two found in the cross-component review fixed in `0.1.0-rc.4` (0 open).
- **Low:** the highest-impact items (including worker-aborting memory copies, exception-chain formatting, compiled-regex cache caps, PDO DSN exposure, and NUL-prefixed property access) are fixed in `0.1.0-rc.4`; remaining low-severity findings are deferred to `0.2.0`. Details are published with each fix.

Until those low-severity items are closed and an independent third-party audit is completed, place a reverse proxy with rate/size limits in front of `cphp serve` for untrusted clients, and combine the restricted profile with OS-level isolation when separating mutually untrusted tenants.

## Native Code Audit

`unsafe` code exists only in five small crates, each of which exposes a safe interface. The engine (`src/`) forbids it (`#![forbid(unsafe_code)]`). Every `unsafe` block states why it is sound, and Clippy rejects one that does not (`undocumented_unsafe_blocks`).

| Crate | `unsafe` blocks | Library | What crosses the boundary |
|---|---:|---|---|
| `cuaphp-openssl` | 31 | OpenSSL 3 | One TLS client connection per value. It owns its socket and closes it after OpenSSL has let go of it. TLS 1.2 or later. |
| `cuaphp-pdo-sqlite` | 69 | SQLite 3 | One connection per value. Statements never leave a call. Text and blobs are copied in both directions. `fts3_tokenizer()`, which works with raw pointers, is refused. In the restricted profile, a file system layer of our own passes calls on to that of SQLite. |
| `cuaphp-pcre2` | 13 | PCRE2 | One compiled pattern per value. Match data never leaves a call. While it matches, PCRE2 calls back a function of ours that asks whether the time is up. |
| `cuaphp-zlib` | 9 | zlib | Nothing: each call takes and returns bytes. |
| `cuaphp-os` | 12 | glibc | Numbers, one path that is copied, and the memory allocator. Clocks, limits, and signals. |

The project itself audited these crates before release `0.1.0-rc.1`, apart from the audit above. The file system layer of `cuaphp-pdo-sqlite` is newer and was not part of it. For every block we checked the lifetime and ownership of each pointer, integer conversions of lengths, error paths, use from several threads, and callbacks. Findings, all fixed:

- `cuaphp-openssl`: the socket's timeout was ignored inside TLS, so a silent PostgreSQL server could hold a worker until the supervisor killed it. Errors left by an earlier call could be reported for the next one.
- `cuaphp-zlib`: inputs over 4 GiB were cut off without an error.
- `cuaphp-pcre2`: after an empty match, the next search could start inside a UTF-8 character and fail.
- `cuaphp-pdo-sqlite`: the deadline SQLite reads while a statement runs was held in a `Box`, whose aliasing rules do not allow that. It is now shared explicitly.

Known limits:

- The script's time budget ends a regular expression between two places of the subject at which it tries to match. The time at one place is limited by `pcre.backtrack_limit` (1,000,000), `pcre.recursion_limit` (100,000), and 64 MiB of match heap. Raising the limits raises the time by which a script can exceed its budget.
- If the operating system refuses memory below `memory_limit`, the process ends at once. In the service, that is a lost worker and a `502`. Keep `--worker-memory` well above `memory_limit`.
- Memory that these libraries allocate does not count towards `memory_limit`. In the service, the address-space limit of each worker covers it.

### Dependencies and licences

| | |
|---|---|
| Crates from crates.io | None. `Cargo.lock` lists the six packages of this repository |
| Linked at run time | `libssl`, `libcrypto`, `libsqlite3`, `libpcre2-8`, `libz`, `libgcc_s`, `libm`, `libc`, and whatever OpenSSL loads |
| Embedded data | The IANA Time Zone Database (`tzdata 2026f`, main format, public domain) compressed as `src/date/tzdb.zlib` (reproducible via `tools/tzdb/build_tzdb.py`); cuaPHP does not depend on host `/usr/share/zoneinfo` |
| PHP or Zend code | None, in the source, the binary, or at run time. CI runs the binary without a `PATH` and checks that it does not link `libphp` |
| Build and test tools | Rust 1.97.1, Python 3 (standard library only), and PHP 8.5.14 as a reference. None is part of the release |

All of them can be combined with the MIT licence. There are no third-party Rust dependencies. [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists the libraries and their licences. Security fixes for them come from the operating system. Restart the service after installing one.

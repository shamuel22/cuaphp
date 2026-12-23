# Security Policy

## Supported Versions

| Version | Security fixes |
|---|---|
| `0.1.0-rc.3` and later release candidates | The latest one only |
| `0.1.0-rc.2` and earlier versions | No. `0.1.0-rc.2` has 43 known medium-severity defects, and `0.1.0-rc.1` also four of high severity |

PHPX `0.1.0-rc.3` is a **release candidate**, not a stable release. It has not run for 24 hours under load, has been measured on one machine only, and no person or company outside the project has audited it. Do not entrust it with production data without your own tests. Its supported profile is stated in [README.md](README.md), and how fixes are made in [docs/SERVICE.md](docs/SERVICE.md#maintenance-policy).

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

## Security Audit of the Engine

After `0.1.0-rc.1`, the whole repository was audited with AI models (Claude Opus 5.6, following Cloudflare's [security-audit-skill](https://github.com/cloudflare/security-audit-skill)). One set of agents reviewed the code, and others checked every finding against it. **This does not replace an audit by an outside person or company.** Most findings were confirmed by reading the code, not by running it. There was no fuzzing, the C libraries were not audited, and a last pass over the interactions between components has not been made.

- **Critical:** none found.
- **High:** four, all fixed in `0.1.0-rc.2` with regression tests. The [changelog](CHANGELOG.md) describes them.
- **Medium:** 43, all fixed in `0.1.0-rc.3`.
- **Low:** a few are fixed, and most are open. Most of them let a request or a script exceed a time or memory budget. Others concern what a script of the restricted profile can learn about, or in one case do to, files outside its allowlist. Details are published with each fix.

Until those are closed and PHPX is stable, do not expose it to clients you do not trust without limits in front of it, and do not use the restricted profile to separate parties that do not trust each other.

## Native Code Audit

`unsafe` code exists only in five small crates, each of which exposes a safe interface. The engine (`src/`) forbids it (`#![forbid(unsafe_code)]`). Every `unsafe` block states why it is sound, and Clippy rejects one that does not (`undocumented_unsafe_blocks`).

| Crate | `unsafe` blocks | Library | What crosses the boundary |
|---|---:|---|---|
| `phpx-openssl` | 31 | OpenSSL 3 | One TLS client connection per value. It owns its socket and closes it after OpenSSL has let go of it. TLS 1.2 or later. |
| `phpx-pdo-sqlite` | 69 | SQLite 3 | One connection per value. Statements never leave a call. Text and blobs are copied in both directions. `fts3_tokenizer()`, which works with raw pointers, is refused. In the restricted profile, a file system layer of our own passes calls on to that of SQLite. |
| `phpx-pcre2` | 12 | PCRE2 | One compiled pattern per value. Match data never leaves a call. While it matches, PCRE2 calls back a function of ours that asks whether the time is up. |
| `phpx-zlib` | 9 | zlib | Nothing: each call takes and returns bytes. |
| `phpx-os` | 12 | glibc | Numbers, one path that is copied, and the memory allocator. Clocks, limits, and signals. |

The project itself audited these crates before release `0.1.0-rc.1`, apart from the audit above. The file system layer of `phpx-pdo-sqlite` is newer and was not part of it. For every block we checked the lifetime and ownership of each pointer, integer conversions of lengths, error paths, use from several threads, and callbacks. Findings, all fixed:

- `phpx-openssl`: the socket's timeout was ignored inside TLS, so a silent PostgreSQL server could hold a worker until the supervisor killed it. Errors left by an earlier call could be reported for the next one.
- `phpx-zlib`: inputs over 4 GiB were cut off without an error.
- `phpx-pcre2`: after an empty match, the next search could start inside a UTF-8 character and fail.
- `phpx-pdo-sqlite`: the deadline SQLite reads while a statement runs was held in a `Box`, whose aliasing rules do not allow that. It is now shared explicitly.

Known limits:

- The script's time budget ends a regular expression between two places of the subject at which it tries to match. The time at one place is limited by `pcre.backtrack_limit` (1,000,000), `pcre.recursion_limit` (100,000), and 64 MiB of match heap. Raising the limits raises the time by which a script can exceed its budget.
- If the operating system refuses memory below `memory_limit`, the process ends at once. In the service, that is a lost worker and a `502`. Keep `--worker-memory` well above `memory_limit`.
- Memory that these libraries allocate does not count towards `memory_limit`. In the service, the address-space limit of each worker covers it.

### Dependencies and licences

| | |
|---|---|
| Crates from crates.io | None. `Cargo.lock` lists the six packages of this repository |
| Linked at run time | `libssl`, `libcrypto`, `libsqlite3`, `libpcre2-8`, `libz`, `libgcc_s`, `libm`, `libc`, and whatever OpenSSL loads |
| Embedded data | The IANA Time Zone Database (`tzdata 2026f`, main format, public domain) compressed as `src/date/tzdb.zlib` (reproducible via `tools/tzdb/build_tzdb.py`); PHPX does not depend on host `/usr/share/zoneinfo` |
| PHP or Zend code | None, in the source, the binary, or at run time. CI runs the binary without a `PATH` and checks that it does not link `libphp` |
| Build and test tools | Rust 1.97.1, Python 3 (standard library only), and PHP 8.5.14 as a reference. None is part of the release |

All of them can be combined with the MIT licence. There are no third-party Rust dependencies. [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists the libraries and their licences. Security fixes for them come from the operating system. Restart the service after installing one.

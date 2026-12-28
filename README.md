<p align="center"><img src="assets/logo.png" alt="cuaPHP mascot (Hispaniolan cuckoo)" width="144"></p>

<h1 align="center">cuaPHP</h1>

<h3 align="center">The Next-Generation PHP Runtime</h3>

<p align="center">
  <strong>Keep PHP. Reinvent the way PHP runs.</strong><br>
  An open-source PHP runtime written in Rust,<br>
  designed to preserve the language, improve performance and strengthen security.
</p>

<p align="center">
  <strong>PHP compatibility</strong> · <strong>Rust</strong> · <strong>Open Source</strong>
</p>

<p align="center">
  English · <a href="README.es.md">Español</a>
</p>

<p align="center">
  <a href="#our-vision">Vision</a> ·
  <a href="#what-we-want-to-build">Benefits</a> ·
  <a href="#compatibility">Compatibility</a> ·
  <a href="#proposed-architecture">Architecture</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="#contributing">Contributing</a>
</p>

**cuaPHP `0.1.0` (`cphp`) is a stable release for one declared profile: PHP 8.5 command-line scripts and the supervised HTTP service (`cphp serve`), on Linux x86-64.** Within it, plain PHP applications with sessions and PDO (SQLite, PostgreSQL) run without any PHP installed. Laravel, Symfony, WordPress, and Composer do not run yet, and PHP is faster at running code. Everything else on this page that is not in that profile is a goal.

> [!IMPORTANT]
> **Know the scope before you rely on it.** `0.1.0` passes 209 of 209 workspace tests on two Linux machines (without PHP installed), 6,752 of 14,069 frozen official PHP 8.5.14 PHPT tests, and a [24-hour soak test](reports/v0.1.0-soak-24h.json) (12,016,983 requests, 0 failures, −109 KiB memory growth). It has 0 open critical/high/medium security findings from our AI-assisted audit, remaining low-severity items deferred to `0.2.0`, and no outside human security audit yet. Read [Compatibility](COMPATIBILITY.md), [Security](SECURITY.md), and the [migration guide](docs/MIGRATION.md) first.

## Try it

You need Linux x86-64, Rust 1.97.1, and the development packages of SQLite, PCRE2, zlib, and OpenSSL (`libsqlite3-dev libpcre2-dev zlib1g-dev libssl-dev` on Debian and Ubuntu).

```bash
git clone https://github.com/shamuel22/cuaphp && cd cuaphp
cargo build --release --locked

./target/release/cphp -r 'echo "Hello from PHP ", PHP_VERSION, "\n";'
./target/release/cphp serve --root=examples/phpinfo --port=8000
```

| Document | |
|---|---|
| [Migration guide](docs/MIGRATION.md) | What works, what does not, and how to move traffic safely |
| [Compatibility](COMPATIBILITY.md) | Test counts, exclusions, and known gaps |
| [Running the service](docs/SERVICE.md) | Budgets, deployment, rollback, maintenance policy |
| [Security](SECURITY.md) | Native code audit, dependencies, how to report a problem |
| [Optimizations](docs/OPTIMIZATIONS.md) and [benchmarks](reports/h8-benchmarks.md) | Including where PHP is faster |

## Our vision

> **Keep PHP. Reinvent the way PHP runs.**

For many of us, PHP was where our story as developers began. We wrote our first websites with it, learned to solve problems, and discovered what we could create.

We want to contribute to its future through a runtime independent of Zend Engine, written in Rust and guided by the highest possible compatibility with the existing ecosystem.

Our goal is to let you keep writing PHP, use Composer, build with your favorite frameworks, and benefit from a modern execution architecture. Changing the runtime should be enough to unlock its fundamental improvements, without rewriting application logic.

## What we want to build

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>⚡ Performance</h3>
      <p>An efficient bytecode VM, code caching and measurable optimizations. Explore JIT compilation and profile-guided optimization over time.</p>
      <p><strong>Goal:</strong> lower CPU usage, latency and cost per correct request.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🛡️ Memory safety</h3>
      <p>A core built with safe Rust and explicit, auditable native boundaries. Reduce exposure to memory corruption and segmentation faults.</p>
      <p><strong>Goal:</strong> a runtime more resilient to critical failures.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🧠 Memory efficiency</h3>
      <p>Compact value representations, reusable immutable code, copy-on-write and PHP-compatible cycle collection.</p>
      <p><strong>Goal:</strong> handle more useful work with the same resources.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🧵 Native concurrency</h3>
      <p>Independent workers, multicore parallelism and asynchronous I/O architecture. Preserve observable PHP ordering and effects.</p>
      <p><strong>Goal:</strong> scale connections and requests efficiently.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🚀 Fast startup</h3>
      <p>Preload verified programs and research initial-state snapshots. Reuse startup work without sharing private data across requests.</p>
      <p><strong>Goal:</strong> reduce cold starts for scripts and services.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔒 Isolation</h3>
      <p>Independent execution contexts, resource quotas, controlled cancellation and worker supervision. Use operating-system isolation where required.</p>
      <p><strong>Goal:</strong> contain failures and preserve data integrity.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🌐 WebAssembly</h3>
      <p>Research a portable runtime for WASI and a browser-hosted version with appropriate adapters. Each target will have its own compatibility matrix.</p>
      <p><strong>Goal:</strong> bring PHP to new execution environments.</p>
    </td>
    <td width="50%" valign="top">
      <h3>📦 Standalone binaries</h3>
      <p>Package the runtime, PHP code, dependencies and resources into a single executable where the target platform permits.</p>
      <p><strong>Goal:</strong> simplify distribution and deployment.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🧩 Rust extensions</h3>
      <p>Design a versioned API for native functions, classes and services with explicit ownership, memory and error-handling contracts.</p>
      <p><strong>Goal:</strong> modern, safer and maintainable extensions.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔍 Built-in observability</h3>
      <p>Compatibility diagnostics, CPU and memory metrics, execution profiles and optional tracing that respects application privacy.</p>
      <p><strong>Goal:</strong> understand failures without complicated setup.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>♻️ Development and deployment</h3>
      <p>Explore code reloading, consistent application generations, graceful worker draining and reproducible environments.</p>
      <p><strong>Goal:</strong> simplify operating PHP services.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔌 Embeddable PHP</h3>
      <p>Provide a library with independent runtime instances, so other applications can use PHP as a scripting language.</p>
      <p><strong>Goal:</strong> integrate PHP into more types of software.</p>
    </td>
  </tr>
</table>

## Compatibility

The language, its data and existing applications form the contract guiding our decisions.

<table>
  <tr>
    <td width="33%" align="center"><h3>PHP</h3><p>Syntax, types, errors and observable semantics.</p></td>
    <td width="33%" align="center"><h3>Composer</h3><p>Dependencies, autoload and platform requirements.</p></td>
    <td width="33%" align="center"><h3>Frameworks</h3><p>Laravel, Symfony, WordPress and other applications.</p></td>
  </tr>
</table>

Our primary references will be [the official PHP source code](https://github.com/php/php-src), [its documentation](https://www.php.net/docs.php) and [its PHPT test suite](https://php.github.io/php-src/miscellaneous/writing-tests.html). Each compatibility profile will identify the PHP version, platform, extensions and tests involved.

Binary extensions built for Zend will not automatically work on an independent virtual machine. We will document these differences and progressively support their APIs and equivalents.

### The experience we want

Application code will remain PHP:

```php
<?php

function greet(string $name): string
{
    return "Hello, {$name}!";
}

echo greet('PHP');
```

We aim for both runtimes to execute the same program, from a greeting to a complete Laravel application, with equivalent observable results.

Validation will include errors, side effects, exit codes, data integrity, transactions and request isolation. A seemingly correct response is insufficient if the database ends up in a different state.

## Proposed architecture

<table width="100%">
  <tr>
    <th colspan="6" align="center">
      <h2>PHP Next-Generation Runtime</h2>
      <p>PHP and Composer compatibility</p>
    </th>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <th colspan="6" align="center">
      <h3>Rust Core Engine</h3>
      <p>Parser · Bytecode VM · Optimizer · JIT · Memory Manager</p>
    </th>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Parallel Runtime</h3>
      <p>Multithreading</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Async Runtime</h3>
      <p>Non-blocking I/O</p>
    </td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Isolates</h3>
      <p>Application isolation</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Extension SDK</h3>
      <p>Rust extensions</p>
    </td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>HTTP Server</h3>
      <p>HTTP &amp; WebSockets</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>CLI &amp; Compiler</h3>
      <p>Packaging and execution</p>
    </td>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <td colspan="2" width="33%" align="center">
      <strong>Servers</strong>
    </td>
    <td colspan="2" width="33%" align="center">
      <strong>WebAssembly</strong>
    </td>
    <td colspan="2" width="33%" align="center">
      <strong>Standalone binaries</strong>
    </td>
  </tr>
</table>

Development targets Linux x86-64, with PHP 8.5.14 pinned as the reference for testing. Additional targets will be introduced when they can be verified.

The candidate's execution path will be independent of Zend. Official PHP will remain an essential external reference and validation tool.

## How we will measure success

| Dimension | Required evidence |
| --- | --- |
| Compatibility | Official and differential tests, with visible outcomes, exclusions and pending cases. |
| Performance | Execution time, latency, throughput, and CPU per correct operation. |
| Memory | Peak and retained memory, including all relevant processes. |
| Stability | Sustained workloads, failure recovery and no known regressions within the published profile. |
| Portability | Verified builds and execution for every advertised target. |

Comparisons will include official PHP with representative configuration and relevant optimizations. We will publish favorable and unfavorable results together with the commands, versions and workload used.

Safe Rust provides stronger memory-safety guarantees for code within its safe subset. No language alone guarantees zero crashes, lower consumption or higher performance. These outcomes must be demonstrated.

## Roadmap

Ordered by dependencies. There is no promised release date. A box is checked when the milestone is complete for the declared profile.

- [x] **Foundations.** Official reference, differential testing and minimal architecture.
- [x] **Core.** Lexer, parser, bytecode, VM, CLI and basic types.
- [x] **Language.** Arrays, references, functions, classes, exceptions and modern objects.
- [ ] **Ecosystem.** Standard library, extensions, autoload and Composer dependencies.
- [ ] **Real applications.** Laravel and other reference projects without private patches.
- [x] **Server.** HTTP/1.1, request isolation, workers, quotas and supervision.
- [x] **Startup optimization.** Code cache, preloading and bootstrap snapshots.
- [ ] **Execution speed.** Faster interpreter, profiling and experimental JIT.
- [ ] **Portability.** Embedding, standalone binaries and WebAssembly.
- [ ] **Stability.** Release candidate and documentation are done. The 24-hour load test, a second machine, and the open findings of the security audit are pending.

Every milestone will preserve the tests for earlier features.

## Contributing

We hope to grow with the PHP and Rust communities.

Valuable contributions start with a reproducible incompatibility, a compatibility test, an honest measurement or better documentation.

- Use official PHP as the behavioral reference.
- Record minimal reproductions and preserve regression tests.
- Keep the core safe and native dependencies auditable.
- Document architecture changes and their consequences.
- Validate optimizations before claiming their benefits.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow, compatibility rules, and quality gates.

**License:** Released under the [MIT License](LICENSE).

---

<p align="center">
  <strong>Built with respect for PHP and a commitment to its future.</strong>
</p>

<p align="center">
  Keep PHP. Reinvent the way PHP runs.
</p>

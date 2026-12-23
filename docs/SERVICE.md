# Running cuaPHP as a Service

```bash
cphp serve --root=/srv/app/current/public --port=8000 --workers=4
```

`cphp serve` starts a supervisor and its workers. `cphp -S host:port` is the development server: one process, no crash containment, and errors shown to the client.

To reduce start-up work per request, see [Optimizations](OPTIMIZATIONS.md).

The service speaks plain HTTP/1.1 and closes each connection after one response. Put it behind a reverse proxy that terminates TLS and buffers slow clients. Request headers with `_` in their names are dropped, so that a client cannot replace one that the proxy sets.

On a host with other local users, pass `--session-dir` (or `-d session.save_path=...`) pointing to a private directory owned by the service user; otherwise another local user could pre-create the default `/tmp/cuaphp_sessions_<uid>` directory and prevent the service from starting.

## Behaviour

| Situation | Result |
|---|---|
| All workers busy | The request waits in arrival order: up to `--queue` requests, for up to `--queue-timeout` seconds. Beyond that, `503` with `Retry-After`. |
| Client leaves while waiting | The request never starts. |
| Client leaves during the request | The script ends at its next output, unless `ignore_user_abort` is set. Shutdown functions run. |
| Script exceeds `--request-timeout` or `memory_limit` | Fatal error, shutdown functions, `500`. |
| Worker blocked in a call that cannot be interrupted | Killed three seconds after the deadline, `504`. |
| Worker crashes | `502`, or a truncated response if it had begun. Logged with exit status. The request is **not** retried. |
| Uncaught error | `500` with an empty body. The message goes to the log. `--display-errors` shows it to the client. |

A worker is replaced after `--max-requests` requests, after a memory-limit error, after an internal engine error, or if a request leaves more than 16 MiB behind.

## Signals

- `SIGTERM`, `SIGINT`: stop accepting, finish accepted requests within `--drain-timeout`, exit. The exit code is 0 only if nothing was cut short. A second signal stops waiting.
- `SIGHUP`: switch to the current target of `--root`.

## Deploy and roll back

```bash
ln -sfn /srv/app/releases/42 /srv/app/next && mv -T /srv/app/next /srv/app/current
kill -HUP "$(pidof -s cphp)"      # or the unit's main process
```

Moving the link changes nothing until the signal. A release whose `index.php` (or router) does not compile is rejected, and the running one stays. To roll back, point the link at the previous release and send `SIGHUP` again. Database migrations are not rolled back.

To go back to an earlier version of cuaPHP itself, keep the previous binary. Session files, databases, and code need no conversion between versions, unless the [changelog](../CHANGELOG.md) says so. The code cache of another version is never used.

```bash
install -m 755 cphp-0.1.0-rc.5 /usr/local/lib/cuaphp/       # one file per version
/usr/local/lib/cuaphp/cphp-0.1.0-rc.5 -r 'echo "ok\n";'     # it runs on this machine
ln -sfn cphp-0.1.0-rc.5 /usr/local/lib/cuaphp/current
systemctl restart cuaphp                                    # drains, then starts the new one
```

To roll back, point `current` at the previous file and restart. Test that before you need it. To go back to PHP, see [MIGRATION.md](MIGRATION.md#7-move-traffic-gradually).

## Log

One line per event on standard error. Each request line names its worker and process, so any sequence of requests can be traced to the process that served it. Query strings are not logged. `--worker-header` adds the same identity to responses.

## Resource budgets

Each budget is independent, and PHP code cannot catch the error it raises.

| Budget | Setting | Checked |
|---|---|---|
| Memory allocated by the engine | `memory_limit` (128M) | Every 64 instructions, before or right after large allocations, and while built-in functions build large results |
| CPU time | `max_execution_time` (unlimited in the CLI, as in PHP) | Every 1,024 instructions, and within built-in functions whose work the script can make long, such as sorting, comparing, and regular expressions |
| Elapsed time | `--request-timeout`, or `--max-wall-time` in the CLI | As above, and as the bound of sleeps, SQLite statements and locks, and PostgreSQL I/O |
| Call depth | 100,000 PHP calls; 1,000 nested native callbacks | Every call |
| Open streams | 512 | Every open |
| Request body | `--max-body` (16M) for one, `--max-bodies` (256M) for all that are being read or wait for a worker | While reading. `413` and `503` |
| Process address space | `--worker-memory` (1G) | By the operating system. Also covers C libraries |

Memory used inside SQLite, PCRE2, and OpenSSL does not count towards `memory_limit`.

## Profiles

- **classic** (default): a script can do whatever the operating system user can, as in PHP.
- **restricted** (`--profile=restricted`): files, network, and environment variables are denied unless allowed with `--allow-read`, `--allow-write`, `--allow-net`, and `--allow-env`. The document root is readable, and so are the files named by `--preload`, `--bootstrap`, and `--router`, but not what is next to them: list what they include with `--allow-read`. Workers start without the other environment variables. SQLite databases need write access to their path and SQLite 3.31 or later, reach no other named files, and cannot use `ATTACH` or `VACUUM`.

  A script cannot raise `memory_limit` or `max_execution_time` above their configured values. `max_execution_time` has no limit unless you set one, for example with `-d max_execution_time=30`.

cuaPHP has no function that starts processes in either profile.

**The restricted profile is not a sandbox.** It limits what correct engine code does for a script. It does not contain a script that exploits a defect in the engine or in a C library, and [low-severity defects in its file allowlist are known](../SECURITY.md#security-audit-of-the-engine). Applications that do not trust each other need separate operating system users, containers, or virtual machines.

## Queue workers

A long-running script (`cphp worker.php`) runs in one VM until it ends. Reference cycles are collected automatically. `tests/h7_budgets.rs` runs 6,000 jobs with failures and cycles and requires memory growth below four bytes per job.

## Maintenance policy

- **Versions.** cuaPHP has its own [semantic version](https://semver.org), separate from the version of PHP it follows. Before `1.0`, a minor version may change behaviour. The changelog lists every such change.
- **Release candidates** receive fixes only in the next candidate. Only the latest one is supported.
- **From candidate to stable.** `0.1.0` needs a [24-hour soak](SOAK.md) of the exact binary, the test suite on a second machine, and no open defect that loses data, mixes requests, or corrupts memory.
- **PHP version.** The reference is PHP 8.5.14. A later PHP patch release becomes the reference when the whole corpus has been run against it. This is a commit of its own, with new counts.
- **Compatibility never goes down unnoticed.** A test that passed and fails now blocks a release, unless the changelog explains why.
- **Security.** Defects in the engine are fixed first, with a regression test, and published with the fix ([SECURITY.md](../SECURITY.md)). Fixes for OpenSSL, SQLite, PCRE2, and zlib come with the operating system. Restart the service after installing one. The time zone database is part of cuaPHP and is updated with it.

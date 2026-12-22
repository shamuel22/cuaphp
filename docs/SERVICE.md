# Running PHPX as a Service

```bash
phpx serve --root=/srv/app/current/public --port=8000 --workers=4
```

`phpx serve` starts a supervisor and its workers. `phpx -S host:port` is the development server: one process, no crash containment, and errors shown to the client.

To reduce start-up work per request, see [Optimizations](OPTIMIZATIONS.md).

The service speaks plain HTTP/1.1 and closes each connection after one response. Put it behind a reverse proxy that terminates TLS and buffers slow clients.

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
kill -HUP "$(pidof -s phpx)"      # or the unit's main process
```

Moving the link changes nothing until the signal. A release whose `index.php` (or router) does not compile is rejected, and the running one stays. To roll back, point the link at the previous release and send `SIGHUP` again. Database migrations are not rolled back.

## Log

One line per event on standard error. Each request line names its worker and process, so any sequence of requests can be traced to the process that served it. Query strings are not logged. `--worker-header` adds the same identity to responses.

## Resource budgets

Each budget is independent, and PHP code cannot catch the error it raises.

| Budget | Setting | Checked |
|---|---|---|
| Memory allocated by the engine | `memory_limit` (128M) | Every 64 instructions, and before or right after large allocations |
| CPU time | `max_execution_time` (unlimited in the CLI, as in PHP) | Every 1,024 instructions |
| Elapsed time | `--request-timeout`, or `--max-wall-time` in the CLI | As above, and as the bound of sleeps, SQLite statements and locks, and PostgreSQL I/O |
| Call depth | 100,000 PHP calls; 1,000 nested native callbacks | Every call |
| Open streams | 512 | Every open |
| Process address space | `--worker-memory` (1G) | By the operating system. Also covers C libraries |

Memory used inside SQLite, PCRE2, and OpenSSL does not count towards `memory_limit`.

## Profiles

- **classic** (default): a script can do whatever the operating system user can, as in PHP.
- **restricted** (`--profile=restricted`): files, network, and environment variables are denied unless allowed with `--allow-read`, `--allow-write`, `--allow-net`, and `--allow-env`. The document root is readable. Workers start without the other environment variables. SQLite databases need write access to their path, and `ATTACH` and `VACUUM` are disabled.

PHPX has no function that starts processes in either profile.

**The restricted profile is not a sandbox.** It limits what correct engine code does for a script. It does not contain a script that exploits a defect in the engine or in a C library. Applications that do not trust each other need separate operating system users, containers, or virtual machines.

## Queue workers

A long-running script (`phpx worker.php`) runs in one VM until it ends. Reference cycles are collected automatically. `tests/h7_budgets.rs` runs 6,000 jobs with failures and cycles and requires memory growth below four bytes per job.

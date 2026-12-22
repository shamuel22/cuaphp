# ADR-002: Supervised Worker Processes and Bounded Blocking I/O

- **Status:** Accepted
- **Date:** 2026-12-21
- **Milestone:** H7

## Context

A service needs crash containment, bounded queues and memory, deadlines, drain, reload, and rollback. The VM is single-threaded, links C libraries (SQLite, PCRE2, zlib, OpenSSL), and has not been shown to be re-entrant. A stack overflow, an allocation failure, or a fault in a C library ends the whole process.

## Decision

1. **Workers are processes.** A supervisor owns the listening socket and all clients. It never runs PHP. Workers are the same executable, connected by a Unix socket pair and a framed protocol (`src/ipc.rs`) that the supervisor validates.
2. **One request at a time per worker**, each in a new VM. A worker process is reused, but nothing of a request's PHP state is. Two requests never share a VM, so re-entrancy is not needed.
3. **Bounded blocking I/O instead of an async reactor.** One thread per accepted connection (at most 256, 256 KiB of stack each) parses the request, waits its turn, and relays the response. We considered Tokio and rejected it for this profile:
   - Concurrency is limited by the number of workers, not by sockets. An idle connection costs one parked thread, and there are no keep-alive connections.
   - PHP code observes blocking calls in order. A reactor below it would add a scheduler, a dependency tree, and cancellation points without changing what one VM can do.
   - Every wait has an explicit bound here: socket timeouts, a queue deadline, and the wall deadline. That is easy to review.

   The conditions for revisiting this are keep-alive or WebSocket support, or a VM proven re-entrant.
4. **A request is sent to a worker once.** Workers act only on complete frames. If writing the request frame fails, the request cannot have started and may go to another worker. After that it is never repeated, because it may already have had effects. The client gets `502` (crash) or `504` (blocked), or a visibly truncated response if it had begun.
5. **Two layers of deadline.** The VM ends a script at `--request-timeout`, runs its shutdown functions, and keeps the worker. If the worker does not answer within three more seconds (a native call it cannot interrupt), the supervisor kills it.
6. **Releases are pinned.** The document root is resolved once per generation. `SIGHUP` resolves it again, compiles the entry script in a separate process, and only then switches. Running requests finish on their release. Rolling back is pointing the link back and sending `SIGHUP`.

## Consequences

- A crash costs one request. Lost workers are logged with their exit status and replaced. More than five losses in ten seconds delay further starts, up to ten seconds.
- Passing requests through a socket costs tens of microseconds each.
- Memory is per process. Caches must be shared through files (H8) rather than through a common heap.
- The number of slow clients is bounded by the connection limit, so the service belongs behind a reverse proxy that buffers, as PHP-FPM does.

## Verification

`tests/h7_service.rs` and `tests/h7_budgets.rs`; the same HTTP parity suite against PHP 8.5.14 runs with `phpx serve` in CI.

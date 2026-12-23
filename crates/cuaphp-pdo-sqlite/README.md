# `cuaphp-pdo-sqlite`

Audited minimal FFI boundary crate linking system `libsqlite3` (`-lsqlite3`) on behalf of the cuaPHP PDO subsystem.

## Isolation Contract

- Core `cphp` crate strictly maintains `#![forbid(unsafe_code)]`.
- All `unsafe` C FFI calls to `libsqlite3` are isolated inside this single crate (`src/lib.rs`, and `src/confined.rs` for the file system layer).
- Every raw `sqlite3*` connection pointer is owned by `SqliteConnection`, closed cleanly in `Drop` via `sqlite3_close_v2` (which defers final deallocation safely if any prepared statement is pending).
- Prepared statements (`sqlite3_stmt*`) are finalized immediately inside `execute()`/`query()` before returning owned Rust values (`SqliteValue`), eliminating lifetime aliasing across the VM boundary.
- Bindings use `SQLITE_TRANSIENT` (`-1isize`) so SQLite copies string/blob buffers immediately and never retains pointers into Rust memory.
- `SqliteConnection::open_confined` gives a connection a file system layer (VFS) of its own, which accepts one database and its side files, by name, in a directory held open. The layer is unregistered and freed after the connection is closed.
- All errors return structured `SqliteError { sqlstate, code, message }` mapped to standard SQLSTATE codes (`23000` for constraint violations, `HY000` for general errors).

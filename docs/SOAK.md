# Soak Test

`tools/soak/soak.py` runs `cphp serve` under mixed traffic for as long as you ask and checks every result. A profile may be called *stable* only after 24 hours of it. A few minutes show that the test works, not that the service is stable.

## Run it

Requirements: Linux, Python 3.10 or later, and a release build. No PHP.

```bash
cargo build --release --locked
sha256sum target/release/cphp
python3 tools/soak/soak.py --engine target/release/cphp --minutes 5 --json soak-5min.json
```

For 24 hours, use a machine that does nothing else and does not sleep. Set `SOAK_DIR` to a directory on a real disk, because `/tmp` is often in memory:

```bash
mkdir -p "$HOME/cuaphp-soak"
SOAK_DIR="$HOME/cuaphp-soak" systemd-run --user --scope -p MemoryMax=2G \
  systemd-inhibit --what=sleep:idle \
  python3 tools/soak/soak.py --engine target/release/cphp --minutes 1440 \
    --sample-seconds 10 --json soak-24h.json
```

The exit status is 0 if the run passed. The report holds the engine's SHA-256, the command, the counts, the limits, and the memory samples.

## What it does

| Share of requests | Kind |
|---:|---|
| 44% | Page |
| 20% | Write in a transaction |
| 12% | Read from the database |
| 8% | Session counter |
| 4% | Write that fails after the insert and must be rolled back |
| 6% | `exit` in the middle, uncaught exception |
| 2% | Slow page |
| 2% | Write whose client leaves without waiting for the response |
| 2% | Memory limit exceeded, endless loop |

Every 20 seconds, in turn: a worker is killed with `SIGKILL`, a second release is deployed, and the first one is restored. Workers also retire after 400 requests. At the end the service gets `SIGTERM`.

## Limits

These are constants in the program, set before the first run. Changing one needs a commit that says why.

| Check | Limit |
|---|---|
| Wrong responses, including wrong status codes, session counts, and releases | 0 |
| Acknowledged writes that are missing; refused writes that are present; any write present twice | 0 |
| Responses lost | At most two per killed worker |
| Growth of the service's memory (PSS of all processes) from the second to the last quarter of the run | 8 MiB |
| Growth of the supervisor's memory, measured the same way | 1 MiB |
| Exit status after `SIGTERM` | 0 |

`token` has no unique key in the database, so a request that ran twice shows up as two rows.

## If it fails

Keep the report and the log printed at the end. A sustained rise in memory is a defect even below the limit: plot `memory_samples_s_supervisor_tree_workers` and compare the first and second half. Open an issue with the report, unless the failure is one of those in [SECURITY.md](../SECURITY.md).

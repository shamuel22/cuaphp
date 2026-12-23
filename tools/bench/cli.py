#!/usr/bin/env python3
"""Time complete CLI processes of cuaPHP and the reference PHP.

Outputs must be byte-identical before anything is timed, and every timed run is checked again.
Engines take turns in a rotating order, so that drift of the machine affects all of them alike.

usage: cli.py --php <php> --engine <cphp> [--runs 30] --json reports/<file>.json
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import app  # noqa: E402
import machine  # noqa: E402


def run(cmd, out_path):
    """Wall seconds, CPU seconds, and output of one process."""
    out = os.open(out_path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
    start = time.perf_counter()
    pid = os.posix_spawn(cmd[0], cmd, os.environ, file_actions=[(os.POSIX_SPAWN_DUP2, out, 1)])
    _, status, usage = os.wait4(pid, 0)
    wall = time.perf_counter() - start
    os.close(out)
    if status != 0:
        sys.exit(f"exit status {status}: {cmd}")
    return wall, usage.ru_utime + usage.ru_stime, Path(out_path).read_bytes()


def peak_rss(cmd):
    """Peak RSS in KiB. Measured under a small parent: Linux lets a process inherit the peak of
    the one that started it, and Python's is larger than some of the results."""
    done = subprocess.run(["/usr/bin/time", "-f", "%M", *cmd], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    return int(done.stderr.split()[-1])


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--php", required=True, type=os.path.abspath)
    parser.add_argument("--engine", required=True, type=os.path.abspath)
    parser.add_argument("--runs", type=int, default=30)
    parser.add_argument("--json", required=True)
    args = parser.parse_args()
    results = []
    with tempfile.TemporaryDirectory(prefix="cuaphp-bench-") as work:
        app.build(Path(work, "app"))
        cache = Path(work, "cache")
        cache.mkdir(mode=0o700)
        engines = {
            "php": [args.php, "-n"],
            "php-opcache-jit": [args.php, "-n", "-d", "opcache.enable_cli=1", "-d", "opcache.jit=tracing", "-d", "opcache.jit_buffer_size=64M"],
            "cphp": [args.engine],
            "cuaphp-code-cache": [args.engine, f"--code-cache={cache}"],
        }
        scripts = {p.stem: str(p) for p in sorted((HERE / "cli").glob("*.php"))}
        scripts["app"] = str(Path(work, "app/public/app.php"))
        out = str(Path(work, "out"))
        for name, script in scripts.items():
            expected = run([*engines["php"], script], out)[2]
            for engine, cmd in engines.items():
                # Also fills the file cache of the system and the code cache.
                if run([*cmd, script], out)[2] != expected:
                    sys.exit(f"{name}: {engine} differs from the reference")
            samples = {e: [] for e in engines}
            order = list(engines)
            for i in range(args.runs):
                turn = order[i % len(order):] + order[: i % len(order)]
                for engine in turn if i % 2 else reversed(turn):
                    wall, cpu, output = run([*engines[engine], script], out)
                    if output != expected:
                        sys.exit(f"{name}: {engine} differs from the reference in run {i}")
                    samples[engine].append((wall, cpu))
            for engine, rows in samples.items():
                walls = sorted(r[0] * 1000 for r in rows)
                quarter = statistics.quantiles(walls, n=4)
                row = {
                    "script": name,
                    "engine": engine,
                    "runs": len(rows),
                    "wall_ms_median": round(statistics.median(walls), 2),
                    "wall_ms_q1": round(quarter[0], 2),
                    "wall_ms_q3": round(quarter[2], 2),
                    "wall_ms_min": round(walls[0], 2),
                    "wall_ms_max": round(walls[-1], 2),
                    "cpu_ms_median": round(statistics.median(r[1] for r in rows) * 1000, 2),
                    "peak_rss_kib_median": int(statistics.median(peak_rss([*engines[engine], script]) for _ in range(5))),
                    "wall_ms": [round(r[0] * 1000, 2) for r in rows],
                }
                results.append(row)
                print(f"{name:8} {engine:16} {row['wall_ms_median']:9.2f} ms "
                      f"[{row['wall_ms_q1']:.2f}, {row['wall_ms_q3']:.2f}]  {row['peak_rss_kib_median']} KiB", flush=True)
        commands = {e: " ".join(c).replace(work, "$WORK") for e, c in engines.items()}
    report = {"command": " ".join(sys.argv), "machine": machine.describe(args.php, args.engine), "engines": commands, "results": results}
    Path(args.json).write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()

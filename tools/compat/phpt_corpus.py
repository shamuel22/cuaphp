#!/usr/bin/env python3
"""Run the frozen php-src PHPT corpus with the official run-tests.php and report exact counts.

The corpus is every .phpt file below DIRS in a php-src checkout of the pinned release. Test
directories are independent of each other and are spread over a few workers. Every engine process
runs under hard limits on address space, CPU time and output, so a runaway test cannot take the
machine down.

usage: phpt_corpus.py --php .local/php-8.5.14/bin/php --engine target/release/cphp \\
           --src <php-src> [--baseline tools/compat/phpt-passing.txt] [--update-baseline]
"""

import argparse
import hashlib
import os
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

DIRS = ["Zend/tests", "tests"] + [
    f"ext/{e}"
    for e in (
        "bcmath ctype date filter hash json mbstring pcre pdo pdo_sqlite reflection session spl "
        "standard tokenizer"
    ).split()
]
CHUNK = 150
WRAPPER = """#!/bin/bash
ulimit -v {kib}
ulimit -t {cpu}
"{engine}" "$@" | head -c 16777216
exit "${{PIPESTATUS[0]}}"
"""


def corpus(src):
    files = [p for d in DIRS for p in (src / d).rglob("*.phpt")]
    return sorted(str(p.relative_to(src)) for p in files)


def chunks(tests):
    by_dir = defaultdict(list)
    for t in tests:
        by_dir[os.path.dirname(t)].append(t)
    for group in by_dir.values():
        for i in range(0, len(group), CHUNK):
            yield group[i : i + CHUNK]


def run_chunk(args, wrapper, work, n, tests):
    listing, result = work / f"{n}.list", work / f"{n}.result"
    listing.write_text("\n".join(tests) + "\n")
    env = os.environ | {
        "TEST_PHP_EXECUTABLE": str(wrapper),
        "NO_INTERACTION": "1",
        "SKIP_ONLINE_TESTS": "1",
        "SKIP_SLOW_TESTS": "1",
        "REPORT_EXIT_STATUS": "0",
    }
    cmd = [args.php, "-d", "memory_limit=512M", "run-tests.php", "-q", "-j1"]
    cmd += ["-W", str(result), "--set-timeout", "10", "-r", str(listing)]
    with open(work / f"{n}.log", "wb") as log:
        subprocess.run(cmd, cwd=args.src, env=env, stdout=log, stderr=log, check=False)
    return result.read_text().splitlines() if result.exists() else []


def area(test):
    parts = test.split("/")
    return "/".join(parts[:2]) if parts[0] == "ext" else parts[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--php", required=True, type=os.path.abspath, help="runs the harness")
    parser.add_argument("--engine", required=True, type=os.path.abspath)
    parser.add_argument("--src", required=True, type=Path)
    parser.add_argument("--baseline", type=Path, default=Path(__file__).with_name("phpt-passing.txt"))
    parser.add_argument("--update-baseline", action="store_true")
    parser.add_argument("--expect-loss", action="append", default=[], metavar="TEST",
                        help="baseline test that cannot pass with this engine command (repeatable)")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--memory-kib", type=int, default=524288)
    parser.add_argument("--cpu-seconds", type=int, default=20)
    args = parser.parse_args()
    args.src = args.src.resolve()
    tests = corpus(args.src)
    digest = hashlib.sha256()
    for t in tests:
        digest.update(hashlib.sha256((args.src / t).read_bytes()).digest() + t.encode() + b"\n")
    known, outcome = set(tests), {}
    with tempfile.TemporaryDirectory(prefix="phpt-") as tmp:
        work = Path(tmp)
        wrapper = work / "engine.sh"
        wrapper.write_text(
            WRAPPER.format(kib=args.memory_kib, cpu=args.cpu_seconds, engine=args.engine)
        )
        wrapper.chmod(0o755)
        with ThreadPoolExecutor(args.jobs) as pool:
            jobs = [
                pool.submit(run_chunk, args, wrapper, work, n, c)
                for n, c in enumerate(chunks(tests))
            ]
            for job in jobs:
                for line in job.result():
                    state, name = line.split("\t", 1)
                    # A test with several redirected variants keeps its worst outcome.
                    if name in known and outcome.get(name, "PASSED") == "PASSED":
                        outcome[name] = state
    table = defaultdict(Counter)
    for t in tests:
        table[area(t)][outcome.get(t, "NOT RUN")] += 1
    states = ["PASSED", "FAILED", "SKIPPED", "BORKED", "XFAILED", "NOT RUN"]
    print(f"corpus: {len(tests)} tests, sha256 {digest.hexdigest()}")
    print("| Area | " + " | ".join(states) + " |\n|---|" + "---:|" * len(states))
    total = Counter()
    for name, counts in sorted(table.items()):
        total.update(counts)
        print(f"| `{name}` | " + " | ".join(str(counts[s]) for s in states) + " |")
    print("| **Total** | " + " | ".join(f"**{total[s]}**" for s in states) + " |")
    other = set(total) - set(states)
    if other:
        print("other outcomes:", {s: total[s] for s in other})
    passing = {t for t, s in outcome.items() if s == "PASSED"}
    if args.update_baseline:
        args.baseline.write_text("\n".join(sorted(passing)) + "\n")
        return 0
    lost = sorted(set(args.baseline.read_text().split()) - passing)
    unexpected = [t for t in lost if t not in args.expect_loss]
    for t in lost:
        label = "REGRESSION" if t in unexpected else "EXPECTED LOSS"
        print(label, outcome.get(t, "NOT RUN"), t)
    return 1 if unexpected else 0


if __name__ == "__main__":
    sys.exit(main())

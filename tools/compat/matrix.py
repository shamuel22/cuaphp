#!/usr/bin/env python3
"""Run the compatibility suites once per optimization mode: off, each option alone, and all.

Every mode must reach the result of the engine without options: all differential cases, all HTTP
checks, and (with --phpt) every test of the frozen PHPT baseline. Modes that share nothing run
side by side.

usage: matrix.py --php .local/php-8.5.14/bin/php --engine target/release/cphp [--phpt <php-src>]
"""

import argparse
import os
import shlex
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
STARTUP = HERE / "startup.php"
# These print the list of included files, which starts with the bootstrap file when there is one
# (PHP lists a file given by auto_prepend_file as well).
LISTS_BOOTSTRAP = [
    "Zend/tests/get_included_files_basic.phpt",
    "Zend/tests/get_required_files.phpt",
    "ext/standard/tests/general_functions/get_included_files.phpt",
]


def modes(work):
    boot, preload = f"--bootstrap={STARTUP}", f"--preload={STARTUP}"
    return {
        "off": [],
        "code-cache-cold": [f"--code-cache={work}/cache-one"],
        "code-cache-warm": [f"--code-cache={work}/cache-one"],
        "preload": [preload],
        "bootstrap": [boot],
        "snapshot": [boot, "--snapshot"],
        "all": [boot, "--snapshot", preload, f"--code-cache={work}/cache-all"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--php", required=True, type=os.path.abspath)
    parser.add_argument("--engine", required=True, type=os.path.abspath)
    parser.add_argument("--phpt", type=os.path.abspath, help="php-src checkout: run the corpus too")
    parser.add_argument("--only", action="append", help="mode to run (repeatable)")
    parser.add_argument("--jobs", type=int, default=3)
    args = parser.parse_args()
    failed = []
    with tempfile.TemporaryDirectory(prefix="cuaphp-matrix-") as work:
        chosen = {n: o for n, o in modes(work).items() if not args.only or n in args.only}
        for name, options in chosen.items():
            wrapper = Path(work, name)
            wrapper.write_text(f'#!/bin/sh\nexec {shlex.join([args.engine, *options])} "$@"\n')
            wrapper.chmod(0o755)

        def suite(name, tool, *extra):
            cmd = [sys.executable, "-B", str(HERE / tool), "--php", args.php]
            cmd += ["--engine", str(Path(work, name)), *extra]
            run = subprocess.run(cmd, cwd=HERE.parents[1], capture_output=True, text=True)
            lines = (run.stdout + run.stderr).strip().splitlines()
            keep = [l for l in lines if l.startswith(("REGRESSION", "EXPECTED", "FAIL", "DIFF", "| **Total"))]
            keep = keep or lines[-1:]
            print(f"{'ok  ' if run.returncode == 0 else 'FAIL'} {name:16} {tool:18} {keep[-1]}")
            if run.returncode or len(keep) > 1:
                if run.returncode:
                    failed.append(name)
                print("\n".join(lines[-40:] if len(keep) < 2 else keep))
            sys.stdout.flush()

        def differential(name):
            suite(name, "compare.py", "--stage", "4")
            suite(name, "verify_h6_parity.py", "--serve", "--json", f"{work}/{name}.json")

        # The warm run needs the entries the cold one leaves.
        with ThreadPoolExecutor(args.jobs) as pool:
            list(pool.map(differential, [n for n in chosen if n != "code-cache-warm"]))
        if "code-cache-warm" in chosen:
            differential("code-cache-warm")
        if args.phpt:
            for name, options in chosen.items():
                boots = any(o.startswith("--bootstrap") for o in options)
                losses = [f"--expect-loss={t}" for t in LISTS_BOOTSTRAP if boots]
                suite(name, "phpt_corpus.py", "--src", args.phpt, *losses)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

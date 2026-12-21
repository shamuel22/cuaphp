#!/usr/bin/env python3
"""Minimal differential test harness for staged local PHP cases. Linux, Python 3.10+."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import resource
import shutil
import signal
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent
PIN = "8.5.14"
MAX_OUT = 1024 * 1024
OPTIONS = [
    "-n",
    "-d", "display_errors=stderr",
    "-d", "log_errors=0",
    "-d", "error_reporting=-1",
    "-d", "html_errors=0",
    "-d", "date.timezone=UTC",
    "-d", "opcache.enable_cli=0",
]
ENV = {"PATH": os.defpath, "LC_ALL": "C", "TZ": "UTC", "PHP_INI_SCAN_DIR": ""}


def executable(name):
    path = shutil.which(name)
    if not path:
        raise ValueError(f"Executable not found: {name}")
    return str(Path(path).resolve())


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def limits():
    resource.setrlimit(resource.RLIMIT_FSIZE, (MAX_OUT, MAX_OUT))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def run(argv, seconds=5):
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        p = subprocess.Popen(
            argv,
            cwd=ROOT,
            env=ENV,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
            preexec_fn=limits,
        )
        try:
            p.wait(timeout=seconds)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait()
            return {"error": "timeout"}
        if p.returncode < 0:
            return {"error": f"signal {-p.returncode}"}
        result = {"exit": p.returncode}
        for name, stream in (("out", out), ("err", err)):
            stream.seek(0)
            data = stream.read(MAX_OUT)
            if len(data) >= MAX_OUT:
                return {"error": "output-limit"}
            result[name] = base64.b64encode(data).decode("ascii")
        return result


def check_reference(name, ref):
    if "error" in ref:
        return False
    expected = 255 if "syntax_error" in name else (7 if "exit" in name else 0)
    diag = "syntax_error" in name or "warning" in name
    return (
        ref["exit"] == expected
        and bool(ref["err"]) == diag
        and bool(ref["out"]) == ("syntax_error" not in name)
    )


def compare(ref, got):
    if "error" in got:
        return "ERROR " + got["error"]
    changes = [k for k in ("exit", "out", "err") if ref[k] != got[k]]
    return "DIFF " + ",".join(changes) if changes else "PASS"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--php", default="php", help="path to official PHP CLI")
    parser.add_argument("--engine", help="path to candidate executable receiving the script path")
    parser.add_argument("--stage", type=int, choices=range(1, 5), default=1)
    parser.add_argument(
        "--other-patch",
        action="store_true",
        help="explore another 8.5.x patch without certifying",
    )
    parser.add_argument("--json", type=Path, help="new JSON report path (must not overwrite)")
    args = parser.parse_args()
    php = executable(args.php)
    engine = executable(args.engine) if args.engine else None
    if engine and (os.path.samefile(php, engine) or digest(php) == digest(engine)):
        raise ValueError("Candidate and reference binaries are identical.")
    identity = run([php, *OPTIONS, "-r", 'echo PHP_VERSION, "|", PHP_INT_SIZE, "|", PHP_SAPI;'])
    if identity.get("exit") != 0 or identity.get("err"):
        raise ValueError(f"Unverifiable reference: {identity}")
    version, size, sapi = base64.b64decode(identity["out"]).decode().split("|")
    if (size, sapi) != ("8", "cli") or not version.startswith("8.5."):
        raise ValueError("Requires 64-bit PHP CLI 8.5.x.")
    if version != PIN and not args.other_patch:
        raise ValueError(f"PHP {version}. Pinned to {PIN}. Use --other-patch for exploratory runs.")
    cases = sorted(f for f in (ROOT / "cases").glob("[1-4]_*.php") if int(f.name[0]) <= args.stage)
    if len(cases) != [0, 3, 9, 16, 20][args.stage]:
        raise ValueError("Case count differs from initial kit. Check inventory.")
    report = {
        "php_version": version,
        "php_sha256": digest(php),
        "flags_reference": OPTIONS,
        "candidate_sha256": digest(engine) if engine else None,
        "stage": args.stage,
        "exploratory": version != PIN,
        "cases": [],
    }
    print(
        f"PHP {version} | {'exploratory' if version != PIN else 'pinned patch'} | "
        + ("comparison" if engine else "reference only")
    )
    errors = 0
    for f in cases:
        path = str(f.relative_to(ROOT))
        ref = run([php, *OPTIONS, path])
        record = {"case": path, "sha256": digest(f), "reference": ref}
        if not check_reference(path, ref):
            status = "ERROR reference"
        elif engine:
            got = run([engine, path])
            record["candidate"] = got
            status = compare(ref, got)
        else:
            status = "REF"
        record["status"] = status
        report["cases"].append(record)
        errors += int(status not in ("PASS", "REF"))
        print(f"{status:20} {path}")
    if args.json:
        with args.json.open("x", encoding="utf-8") as dest:
            json.dump(report, dest, indent=2, ensure_ascii=False)
            dest.write("\n")
    print(f"{len(cases)} cases, {errors} issues. REF is a PHP reference capture only.")
    return int(errors != 0)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        sys.exit(2)

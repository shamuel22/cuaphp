#!/usr/bin/env python3
"""Strict partial PHPT runner (TEST / FILE / EXPECT only) for early milestones (H2–H4).

Per project compatibility policy:
- Explicitly identifies itself as a partial adapter supporting ONLY `--TEST--`, `--FILE--`,
  and `--EXPECT--` sections.
- Strictly rejects any PHPT file containing unknown/unsupported sections rather than silently
  ignoring directives like INI, SKIPIF, EXPECTF, or EXTENSIONS.
- Cross-validates every PHPT file against pinned official PHP CLI before comparing the candidate.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import subprocess
import sys
import tempfile

PIN = "8.5.14"
PHP_SRC_COMMIT = "190cfe4561e2cb241c255bb77e81eb51312faf2b"
ALLOWED_SECTIONS = {"TEST", "FILE", "EXPECT"}
MAX_OUT = 1024 * 1024
PHP_OPTIONS = [
    "-n",
    "-d", "display_errors=stderr",
    "-d", "log_errors=0",
    "-d", "error_reporting=-1",
    "-d", "html_errors=0",
    "-d", "date.timezone=UTC",
    "-d", "opcache.enable_cli=0",
]
ENV = {"PATH": os.defpath, "LC_ALL": "C", "TZ": "UTC", "PHP_INI_SCAN_DIR": ""}
SECTION_RE = re.compile(rb"^--([A-Z0-9_]+)--\r?$", re.MULTILINE)


def parse_phpt(raw: bytes) -> dict[str, bytes]:
    matches = list(SECTION_RE.finditer(raw))
    if not matches:
        raise ValueError("No PHPT sections found")
    sections: dict[str, bytes] = {}
    for i, m in enumerate(matches):
        name = m.group(1).decode("ascii")
        if name not in ALLOWED_SECTIONS:
            raise ValueError(f"Unsupported PHPT section: --{name}--")
        if name in sections:
            raise ValueError(f"Duplicate PHPT section: --{name}--")
        start = m.end()
        if raw[start : start + 2] == b"\r\n":
            start += 2
        elif raw[start : start + 1] == b"\n":
            start += 1
        end = matches[i + 1].start() if i + 1 < len(matches) else len(raw)
        body = raw[start:end]
        if body.endswith(b"\r\n"):
            body = body[:-2]
        elif body.endswith(b"\n"):
            body = body[:-1]
        sections[name] = body
    missing = ALLOWED_SECTIONS - set(sections)
    if missing:
        raise ValueError(f"Missing required PHPT section(s): {sorted(missing)}")
    return sections


def normalize_phpt_output(data: bytes) -> bytes:
    """Match official run-tests.php --EXPECT-- normalization (CRLF -> LF, trim outer whitespace)."""
    return data.replace(b"\r\n", b"\n").strip()


def limits():
    resource.setrlimit(resource.RLIMIT_FSIZE, (MAX_OUT, MAX_OUT))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def run_cmd(argv, cwd, seconds=5):
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        p = subprocess.Popen(
            argv,
            cwd=cwd,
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
        for key, stream in (("out", out), ("err", err)):
            stream.seek(0)
            data = stream.read(MAX_OUT)
            if len(data) >= MAX_OUT:
                return {"error": "output-limit"}
            result[key] = data
        return result


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def run_phpt_file(phpt_path: Path, php: str, engine: str | None) -> dict:
    raw = phpt_path.read_bytes()
    try:
        sections = parse_phpt(raw)
    except ValueError as exc:
        return {"file": str(phpt_path), "status": "REJECTED", "reason": str(exc)}

    title = sections["TEST"].decode("utf-8", "replace").strip()
    expected = normalize_phpt_output(sections["EXPECT"])

    with tempfile.TemporaryDirectory(prefix="cuaphp_phpt_") as tmpdir:
        script = Path(tmpdir) / (phpt_path.stem + ".php")
        script.write_bytes(sections["FILE"])

        ref = run_cmd([php, *PHP_OPTIONS, str(script)], cwd=tmpdir)
        if "error" in ref:
            return {"file": str(phpt_path), "title": title, "status": "ERROR_REF", "reason": ref["error"]}
        ref_combined = normalize_phpt_output(ref["out"] + ref["err"])
        if ref_combined != expected:
            return {
                "file": str(phpt_path),
                "title": title,
                "status": "ERROR_REF",
                "reason": "Reference PHP output did not match --EXPECT--",
            }

        if engine is None:
            return {"file": str(phpt_path), "title": title, "status": "REF", "sha256": sha256_file(phpt_path)}

        got = run_cmd([engine, str(script)], cwd=tmpdir)
        if "error" in got:
            kind = "TIMEOUT" if got["error"] == "timeout" else "CRASH"
            return {"file": str(phpt_path), "title": title, "status": kind, "reason": got["error"]}

        got_norm = normalize_phpt_output(got["out"])
        if got["exit"] == ref["exit"] and got_norm == expected and got["err"] == ref["err"]:
            return {"file": str(phpt_path), "title": title, "status": "PASS", "sha256": sha256_file(phpt_path)}
        return {
            "file": str(phpt_path),
            "title": title,
            "status": "DIFF",
            "expected_b64": base64.b64encode(expected).decode("ascii"),
            "got_out_b64": base64.b64encode(got["out"]).decode("ascii"),
            "got_err_b64": base64.b64encode(got["err"]).decode("ascii"),
            "got_exit": got["exit"],
            "ref_exit": ref["exit"],
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--php", required=True, help="path to pinned official PHP CLI")
    parser.add_argument("--engine", help="path to candidate binary")
    parser.add_argument("--root", type=Path, required=True, help="php-src root containing tests/")
    parser.add_argument("--manifest", type=Path, required=True, help="newline-separated PHPT list")
    parser.add_argument("--json", type=Path, help="output report JSON path (must not overwrite)")
    args = parser.parse_args()

    php = shutil.which(args.php)
    if not php:
        raise ValueError(f"PHP binary not found: {args.php}")
    php = str(Path(php).resolve())
    engine = str(Path(shutil.which(args.engine)).resolve()) if args.engine else None

    ident = run_cmd([php, *PHP_OPTIONS, "-r", 'echo PHP_VERSION, "|", PHP_INT_SIZE, "|", PHP_SAPI;'], cwd=".")
    if ident.get("exit") != 0 or ident.get("err"):
        raise ValueError(f"Unverifiable PHP reference: {ident}")
    version, size, sapi = ident["out"].decode().split("|")
    if (version, size, sapi) != (PIN, "8", "cli"):
        raise ValueError(f"Expected 64-bit CLI PHP {PIN}, got {version} ({size}, {sapi})")

    entries = [
        line.strip()
        for line in args.manifest.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.strip().startswith("#")
    ]
    results = []
    issues = 0
    for rel in entries:
        res = run_phpt_file(args.root / rel, php, engine)
        res["relative"] = rel
        results.append(res)
        if res["status"] not in ("PASS", "REF"):
            issues += 1
        print(f"{res['status']:12} {rel}")

    report = {
        "adapter": "partial-phpt (TEST/FILE/EXPECT only)",
        "php_version": version,
        "php_sha256": sha256_file(Path(php)),
        "php_src_commit": PHP_SRC_COMMIT,
        "candidate_sha256": sha256_file(Path(engine)) if engine else None,
        "total": len(results),
        "passed": sum(1 for r in results if r["status"] == "PASS"),
        "ref_only": sum(1 for r in results if r["status"] == "REF"),
        "issues": issues,
        "cases": results,
    }
    if args.json:
        with args.json.open("x", encoding="utf-8") as dest:
            json.dump(report, dest, indent=2, ensure_ascii=False)
            dest.write("\n")

    print(f"Partial PHPT summary: {report['passed']}/{report['total']} PASS, {issues} issues")
    return int(issues != 0)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        sys.exit(2)

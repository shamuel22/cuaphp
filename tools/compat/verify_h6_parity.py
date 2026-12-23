#!/usr/bin/env python3
"""Differential HTTP & PDO parity verifier for the H6 Invoice Reference Application.

Runs the EXACT SAME unmodified `examples/invoice-app/public/index.php` against both:
  1. Pinned official PHP 8.5.14 (`php -S`)
  2. cuaPHP (`cphp -S`, or the supervised `cphp serve` with --serve)
and asserts identical HTTP statuses, JSON responses, multi-Set-Cookie preservation,
redirects, HTML escaping, 404/422 handling, and SQLite database state across Scenarios 1, 2, 3.
"""

import argparse
import http.client
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def seed_sqlite(db_path: str) -> None:
    conn = sqlite3.connect(db_path)
    cur = conn.cursor()
    cur.execute(
        "CREATE TABLE products (id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL, "
        "sku TEXT NOT NULL, unit_price_cents INTEGER NOT NULL, stock_qty INTEGER NOT NULL)"
    )
    cur.execute(
        "CREATE TABLE invoices (id INTEGER PRIMARY KEY AUTOINCREMENT, company_id INTEGER NOT NULL, "
        "idempotency_key TEXT NOT NULL, total_cents INTEGER NOT NULL, qty INTEGER NOT NULL, "
        "UNIQUE(company_id, idempotency_key))"
    )
    cur.execute(
        "CREATE TABLE invoice_lines (id INTEGER PRIMARY KEY AUTOINCREMENT, invoice_id INTEGER NOT NULL, "
        "product_id INTEGER NOT NULL, qty INTEGER NOT NULL, unit_price_cents INTEGER NOT NULL, "
        "line_total_cents INTEGER NOT NULL)"
    )
    cur.execute(
        "INSERT INTO products (id, company_id, sku, unit_price_cents, stock_qty) "
        "VALUES (1, 1, 'WIDGET-A', 12500, 10)"
    )
    conn.commit()
    conn.close()


def wait_port(port: int) -> None:
    for _ in range(80):
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"Server on port {port} did not start in time")


def req(port: int, method: str, path: str, body: str = "", headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    hdrs = dict(headers or {})
    if body:
        hdrs.setdefault("Content-Type", "application/json")
    conn.request(method, path, body=body.encode("utf-8") if body else None, headers=hdrs)
    resp = conn.getresponse()
    raw = resp.read().decode("utf-8", errors="replace")
    set_cookies = [v for (k, v) in resp.getheaders() if k.lower() == "set-cookie"]
    location = resp.getheader("Location")
    conn.close()
    return {
        "status": resp.status,
        "body": raw,
        "set_cookie_count": len(set_cookies),
        "location": location,
    }


def run_suite_against(binary: str, app_file: str, serve: bool = False) -> dict:
    tmpdir = tempfile.mkdtemp(prefix="cuaphp_h6_diff_")
    db_path = os.path.join(tmpdir, "invoices.sqlite")
    seed_sqlite(db_path)
    port = free_port()
    env = os.environ.copy()
    env["INVOICE_DB_DSN"] = f"sqlite:{db_path}"
    root = os.path.dirname(app_file)
    if serve:
        command = [binary, "serve", f"--port={port}", f"--root={root}", f"--router={app_file}"]
        command += ["--workers=2", f"--session-dir={tmpdir}/sessions"]
    else:
        command = [binary, "-S", f"127.0.0.1:{port}", "-t", root, app_file]
    proc = subprocess.Popen(
        command,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        wait_port(port)
        results = {}
        results["html_and_cookies"] = req(port, "GET", "/?company=%3Cb%3EA%26B%3C%2Fb%3E")
        results["redirect"] = req(port, "GET", "/redirect")
        results["not_found"] = req(port, "GET", "/nope")
        results["validation_422"] = req(
            port, "POST", "/invoices", json.dumps({"company_id": 1, "product_id": 1, "qty": 0, "idempotency_key": ""})
        )
        # Scenario 3: rollback on exception after deduction
        results["scenario3_rollback"] = req(
            port,
            "POST",
            "/invoices",
            json.dumps({"company_id": 1, "product_id": 1, "qty": 2, "idempotency_key": "k-fail", "fail_before_commit": True}),
        )
        results["inventory_after_s3"] = req(port, "GET", "/inventory?product_id=1")
        # Scenario 1: invoice 2 units @ 12500 cents
        results["scenario1_create"] = req(
            port,
            "POST",
            "/invoices",
            json.dumps({"company_id": 1, "product_id": 1, "qty": 2, "idempotency_key": "k-1"}),
        )
        results["inventory_after_s1"] = req(port, "GET", "/inventory?product_id=1")
        # Scenario 2: idempotent retry
        results["scenario2_idempotent"] = req(
            port,
            "POST",
            "/invoices",
            json.dumps({"company_id": 1, "product_id": 1, "qty": 2, "idempotency_key": "k-1"}),
        )
        results["inventory_after_s2"] = req(port, "GET", "/inventory?product_id=1")
        return results
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
        shutil.rmtree(tmpdir, ignore_errors=True)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--php", required=True)
    ap.add_argument("--engine", required=True)
    ap.add_argument("--serve", action="store_true", help="run cuaPHP as the supervised service")
    ap.add_argument("--app", default="examples/invoice-app/public/index.php")
    ap.add_argument("--json", required=True)
    args = ap.parse_args()

    ref = run_suite_against(args.php, os.path.abspath(args.app))
    cand = run_suite_against(args.engine, os.path.abspath(args.app), args.serve)

    diffs = []
    for name in sorted(ref.keys()):
        if ref[name] != cand[name]:
            diffs.append({"check": name, "ref": ref[name], "engine": cand[name]})
            print(f"DIFF {name}\n  ref:    {ref[name]}\n  engine: {cand[name]}")
        else:
            print(f"PASS {name} (status={cand[name]['status']})")

    report = {
        "ref_binary": args.php,
        "engine_binary": args.engine,
        "app": args.app,
        "total_checks": len(ref),
        "passed": len(ref) - len(diffs),
        "failed": len(diffs),
        "diffs": diffs,
    }
    with open(args.json, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
    print(f"Invoice HTTP/PDO differential parity: {report['passed']}/{report['total_checks']} PASS")
    return 0 if not diffs else 1


if __name__ == "__main__":
    sys.exit(main())

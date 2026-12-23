#!/usr/bin/env python3
"""Soak test of `cphp serve`: mixed traffic, errors, crashes, deployments, and a clean shutdown.

The limits below are part of the program, so they are fixed before a run starts. A run passes if

- every response is the one its request asks for, including the expected errors;
- every acknowledged write is in the database exactly once, every refused one is absent, and no
  write is there twice, whatever happened to its connection;
- memory stays within MEMORY_GROWTH_KIB of its level after warm-up;
- after a deployment and after going back, the right release answers;
- the service ends by itself with exit status 0 on SIGTERM.

usage: soak.py --engine target/release/cphp --minutes 5 --json report.json
               [--clients 6] [--workers 3] [--max-requests 400]
"""

import argparse
import hashlib
import http.client
import json
import os
import random
import shutil
import signal
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent

# Share of each kind of request, in percent.
MIX = {
    "page": 44, "write": 20, "read": 12, "session": 8, "refuse": 4, "exit": 3, "throw": 3,
    "slow": 2, "leave": 2, "memory": 1.5, "loop": 0.5,
}
# Resident memory of the supervisor and all workers, last quarter against second quarter.
MEMORY_GROWTH_KIB = 8192
SUPERVISOR_GROWTH_KIB = 1024
# Share of requests that may be lost to workers killed on purpose.
REQUEST_TIMEOUT = 2
EVENT_SECONDS = 20


def descendants(pid):
    found = [pid]
    for p in found:
        for task in Path(f"/proc/{p}/task").glob("*/children"):
            try:
                found += map(int, task.read_text().split())
            except OSError:
                pass
    return found


def pss(pid):
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1])
    except OSError:
        pass
    return 0


class Soak:
    def __init__(self, args, work):
        self.args, self.work = args, Path(work)
        self.db = self.work / "soak.db"
        self.current = self.work / "current"
        for name in ("one", "two"):
            shutil.copytree(HERE / "app", self.work / name)
            (self.work / name / "release.php").write_text(f"<?php return '{name}';\n")
        self.link("one")
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        self.log = open(self.work / "service.log", "wb")
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.sent, self.failures = Counter(), []
        self.acknowledged, self.refused, self.uncertain = set(), set(), set()
        self.lost = 0
        self.samples, self.events, self.releases = [], Counter(), {"one"}
        sessions = self.work / "sessions"
        sessions.mkdir()
        env = os.environ | {"SOAK_DB": str(self.db), "TMPDIR": str(sessions)}
        self.command = [
            args.engine, "-d", "memory_limit=32M", "serve", f"--root={self.current}",
            f"--port={self.port}", f"--workers={args.workers}",
            f"--max-requests={args.max_requests}", f"--request-timeout={REQUEST_TIMEOUT}",
            "--no-access-log",
        ]
        self.service = subprocess.Popen(self.command, env=env, stdout=self.log, stderr=self.log)

    def link(self, name):
        new = self.work / "next"
        new.symlink_to(self.work / name)
        os.replace(new, self.current)

    def fail(self, what):
        with self.lock:
            self.failures.append(what)

    def request(self, method, path, body=None, cookie=None, timeout=30):
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        headers = {"Cookie": cookie} if cookie else {}
        if body is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded"
        try:
            c.request(method, path, body, headers)
            r = c.getresponse()
            return r.status, r.read(), r.getheader("Set-Cookie")
        finally:
            c.close()

    def client(self, seed):
        rng = random.Random(seed)
        kinds, weights = list(MIX), list(MIX.values())
        cookie, visits, n = None, 0, 0
        while not self.stop.is_set():
            n += 1
            kind = rng.choices(kinds, weights)[0]
            token = f"{seed}-{n}"
            with self.lock:
                self.sent[kind] += 1
            try:
                if kind in ("write", "refuse"):
                    if kind == "write":
                        with self.lock:
                            self.uncertain.add(token)
                    body = f"token={token}&amount={n}"
                    status, text, _ = self.request("POST", f"/index.php?do={kind}", body)
                    if kind == "refuse":
                        with self.lock:
                            self.refused.add(token)
                        self.expect(kind, status, 500, text, None)
                    elif status == 200 and json.loads(text)["token"] == token:
                        with self.lock:
                            self.uncertain.discard(token)
                            self.acknowledged.add(token)
                    else:
                        self.expect(kind, status, 200, text, token)
                elif kind == "leave":
                    # Go away in the middle of a write: it may or may not take effect, but once.
                    with self.lock:
                        self.uncertain.add(token)
                    body = f"token={token}&amount=1".encode()
                    with socket.create_connection(("127.0.0.1", self.port), timeout=10) as s:
                        s.sendall(b"POST /index.php?do=write HTTP/1.1\r\nHost: x\r\nContent-Type: "
                                  b"application/x-www-form-urlencoded\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
                elif kind == "session":
                    status, text, new = self.request("GET", f"/index.php?do=session&token={token}", cookie=cookie)
                    if self.expect(kind, status, 200, text, token):
                        count = json.loads(text)["count"]
                        cookie = new.split(";")[0] if new else cookie
                        visits += 1
                        if count != visits:
                            self.fail(f"session count {count}, expected {visits}")
                            visits = count
                    else:
                        cookie, visits = None, 0
                else:
                    status, text, _ = self.request("GET", f"/index.php?do={kind}&token={token}")
                    wanted = 500 if kind in ("throw", "memory", "loop") else 200
                    ok = self.expect(kind, status, wanted, text, token if wanted == 200 else None)
                    if ok and kind == "page" and json.loads(text)["release"] not in self.releases:
                        self.fail(f"release {json.loads(text)['release']} is not deployed")
            except (OSError, http.client.HTTPException) as e:
                if kind == "session":
                    cookie, visits = None, 0
                self.interrupted(kind, repr(e))

    def expect(self, kind, status, wanted, text, token):
        if status == 502 or (status == 200 and not text):
            self.interrupted(kind, f"status {status}")
            return False
        if status != wanted or (token and json.loads(text).get("token") != token):
            self.fail(f"{kind}: status {status}, body {text[:200]!r}")
            return False
        return True

    def interrupted(self, kind, why):
        """A request lost with a worker that was killed on purpose. No other loss is allowed."""
        with self.lock:
            self.lost += 1
            if self.lost > self.events["kill"] * 2:
                self.failures.append(f"{kind} lost without a crash to explain it: {why}")

    def disturb(self):
        """Every EVENT_SECONDS: kill a worker, deploy, or go back to the first release."""
        for turn in range(1 << 30):
            if self.stop.wait(self.args.event_seconds):
                return
            what = ("kill", "deploy", "rollback")[turn % 3]
            if what == "kill":
                workers = descendants(self.service.pid)[1:]
                if workers:
                    try:
                        os.kill(random.choice(workers), signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    else:
                        self.events["kill"] += 1
                continue
            name = "two" if what == "deploy" else "one"
            self.releases = {"one", "two"}
            self.link(name)
            self.service.send_signal(signal.SIGHUP)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                try:
                    status, text, _ = self.request("GET", "/index.php?do=page&token=d")
                    if status == 200 and json.loads(text)["release"] == name:
                        break
                except (OSError, http.client.HTTPException, ValueError):
                    pass
                time.sleep(0.1)
            else:
                self.fail(f"release {name} did not go live")
            # Requests accepted before the switch have ended by now.
            time.sleep(REQUEST_TIMEOUT + 4)
            self.releases = {name}
            self.events[what] += 1

    def watch(self):
        start = time.monotonic()
        while not self.stop.wait(self.args.sample_seconds):
            pids = descendants(self.service.pid)
            sizes = [pss(p) for p in pids]
            self.samples.append((round(time.monotonic() - start, 1), sizes[0], sum(sizes), len(pids) - 1))

    def growth(self, column):
        """Median of the last quarter of the run less that of the second quarter."""
        values = [s[column] for s in self.samples]
        q = len(values) // 4
        if q == 0:
            return None
        return round(statistics.median(values[-q:]) - statistics.median(values[q:2 * q]))

    def check_writes(self):
        with sqlite3.connect(self.db) as db:
            rows = Counter(t for (t,) in db.execute("SELECT token FROM entries"))
            healthy = db.execute("PRAGMA integrity_check").fetchone()[0]
        twice = [t for t, n in rows.items() if n > 1]
        missing = self.acknowledged - set(rows)
        unwanted = set(rows) & self.refused
        unknown = set(rows) - self.acknowledged - self.uncertain
        for name, bad in (("written twice", twice), ("acknowledged but missing", missing),
                          ("refused but written", unwanted), ("never sent", unknown)):
            if bad:
                self.fail(f"{len(bad)} entries {name}: {sorted(bad)[:5]}")
        if healthy != "ok":
            self.fail(f"database: {healthy}")
        return {"rows": sum(rows.values()), "acknowledged": len(self.acknowledged),
                "refused": len(self.refused), "uncertain": len(self.uncertain)}

    def run(self):
        for _ in range(100):
            try:
                self.request("GET", "/index.php?do=page&token=start")
                break
            except OSError:
                time.sleep(0.1)
        threads = [threading.Thread(target=self.client, args=(i,)) for i in range(self.args.clients)]
        threads += [threading.Thread(target=self.disturb), threading.Thread(target=self.watch)]
        for t in threads:
            t.start()
        deadline = time.monotonic() + self.args.minutes * 60
        while time.monotonic() < deadline and self.service.poll() is None and len(self.failures) < 100:
            time.sleep(0.5)
        if self.service.poll() is not None:
            self.fail(f"the service ended with status {self.service.returncode}")
        self.stop.set()
        for t in threads:
            t.join()
        # The last action before the shutdown must survive it.
        self.service.send_signal(signal.SIGTERM)
        try:
            status = self.service.wait(60)
        except subprocess.TimeoutExpired:
            self.service.kill()
            status = "killed after 60 s"
        if status != 0:
            self.fail(f"exit status {status} after SIGTERM")
        writes = self.check_writes()
        growth = {"tree_kib": self.growth(2), "supervisor_kib": self.growth(1)}
        if (growth["tree_kib"] or 0) > MEMORY_GROWTH_KIB:
            self.fail(f"memory grew by {growth['tree_kib']} KiB")
        if (growth["supervisor_kib"] or 0) > SUPERVISOR_GROWTH_KIB:
            self.fail(f"the supervisor grew by {growth['supervisor_kib']} KiB")
        step = max(1, len(self.samples) // 200)
        return {
            "passed": not self.failures,
            "failures": self.failures[:100],
            "minutes": self.args.minutes,
            "command": " ".join(map(str, self.command)).replace(str(self.work), "$WORK"),
            "engine_sha256": hashlib.sha256(Path(self.args.engine).read_bytes()).hexdigest(),
            "engine_version": subprocess.run([self.args.engine, "--version"], capture_output=True, text=True).stdout.strip().splitlines()[0],
            "kernel": os.uname().release,
            "limits": {"tree_growth_kib": MEMORY_GROWTH_KIB, "supervisor_growth_kib": SUPERVISOR_GROWTH_KIB},
            "growth": growth,
            "requests": dict(self.sent) | {"total": self.sent.total()},
            "lost_with_killed_workers": self.lost,
            "events": dict(self.events),
            "writes": writes,
            "memory_samples_s_supervisor_tree_workers": self.samples[::step],
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--engine", required=True, type=os.path.abspath)
    parser.add_argument("--minutes", type=float, default=5)
    parser.add_argument("--json", required=True)
    parser.add_argument("--clients", type=int, default=6)
    parser.add_argument("--workers", type=int, default=3)
    parser.add_argument("--max-requests", type=int, default=400)
    parser.add_argument("--event-seconds", type=float, default=EVENT_SECONDS)
    parser.add_argument("--sample-seconds", type=float, default=1)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="cuaphp-soak-", dir=os.environ.get("SOAK_DIR")) as work:
        soak = Soak(args, work)
        try:
            report = soak.run()
        finally:
            soak.stop.set()
            if soak.service.poll() is None:
                soak.service.kill()
        if not report["passed"]:
            print((Path(work) / "service.log").read_text(errors="replace")[-4000:], file=sys.stderr)
    Path(args.json).write_text(json.dumps(report, indent=1) + "\n")
    brief = {k: v for k, v in report.items() if not k.startswith("memory_samples")}
    print(json.dumps(brief, indent=1))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())

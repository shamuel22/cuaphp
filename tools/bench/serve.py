#!/usr/bin/env python3
"""Compare `cphp serve` with PHP-FPM and OPcache, both behind the same nginx.

Every response body is compared with the one PHP-FPM gave before the measurement. Engines take
turns within every round. All engines run the same number of worker processes, and those that are
not being measured are idle.

usage: serve.py --fpm <php-fpm> --php <php> --engine <cphp> --loadgen <loadgen> --json <file>
               [--rounds 5] [--seconds 3] [--warmup 5] [--workers 4]
"""

import argparse
import json
import os
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import app  # noqa: E402
import machine  # noqa: E402


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def tree(pid):
    """A process and all its descendants."""
    found = [pid]
    for p in found:
        for task in Path(f"/proc/{p}/task").glob("*/children"):
            found += map(int, task.read_text().split())
    return found


def memory(pid):
    """Resident and proportional size of a process tree, in KiB."""
    total = {"Rss": 0, "Pss": 0}
    for p in tree(pid):
        for line in Path(f"/proc/{p}/smaps_rollup").read_text().splitlines():
            key = line.split(":")[0]
            if key in total:
                total[key] += int(line.split()[1])
    return total


def cpu_seconds(pid):
    ticks = 0
    for p in tree(pid):
        fields = Path(f"/proc/{p}/stat").read_text().rsplit(")", 1)[1].split()
        ticks += sum(map(int, fields[11:15]))
    return ticks / os.sysconf("SC_CLK_TCK")


def fetch(port, path):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=30) as r:
        return r.read()


def wait_for(port, path):
    for _ in range(100):
        try:
            return fetch(port, path)
        except OSError:
            time.sleep(0.1)
    sys.exit(f"nothing answers on port {port}")


NGINX = """worker_processes 2; daemon off; pid {work}/nginx.pid; error_log {work}/nginx.log warn;
events {{ worker_connections 1024; }}
http {{
  access_log off;
  client_body_temp_path {work}/t1; proxy_temp_path {work}/t2; fastcgi_temp_path {work}/t3;
  uwsgi_temp_path {work}/t4; scgi_temp_path {work}/t5;
  keepalive_requests 1000000;
  {servers}
}}
"""
FPM = """[global]
error_log = {work}/{name}.log
daemonize = no
[www]
listen = {work}/{name}.sock
listen.backlog = 511
pm = static
pm.max_children = {workers}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    for name in ("--fpm", "--php", "--engine", "--loadgen"):
        parser.add_argument(name, required=True, type=os.path.abspath)
    parser.add_argument("--json", required=True)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seconds", type=float, default=3)
    parser.add_argument("--warmup", type=float, default=5)
    parser.add_argument("--workers", type=int, default=4)
    args = parser.parse_args()
    servers, masters, results = [], {}, []
    with tempfile.TemporaryDirectory(prefix="cuaphp-bench-") as work:
        root = Path(work, "app")
        app.build(root)
        cache = Path(work, "cache")
        cache.mkdir(mode=0o700)
        boot, preload = root / "bootstrap.php", root / "preload.php"
        fpm = {"php-fpm-opcache": [], "php-fpm-preload": ["-d", f"opcache.preload={preload}"]}
        cphp = {
            "cphp": [],
            "cuaphp-code-cache": [f"--code-cache={cache}"],
            "cuaphp-preload": [f"--code-cache={cache}", f"--preload={preload}"],
            "cuaphp-snapshot": [f"--code-cache={cache}", f"--bootstrap={boot}", "--snapshot"],
        }
        ports, commands = {}, {}
        log = open(Path(work, "servers.log"), "w")

        def start(name, cmd):
            commands[name] = " ".join(map(str, cmd)).replace(work, "$WORK")
            masters[name] = subprocess.Popen(cmd, stdout=log, stderr=log, cwd=work)

        try:
            for name, extra in fpm.items():
                Path(work, f"{name}.conf").write_text(FPM.format(work=work, name=name, workers=args.workers))
                ini = ["-d", "opcache.enable=1", "-d", "opcache.memory_consumption=128", *extra]
                start(name, [args.fpm, "-n", *ini, "-y", f"{work}/{name}.conf"])
                ports[name] = free_port()
                servers.append(
                    f"server {{ listen 127.0.0.1:{ports[name]}; root {root}/public; location / {{"
                    f" fastcgi_pass unix:{work}/{name}.sock;"
                    f" fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;"
                    f" fastcgi_param REQUEST_METHOD $request_method; fastcgi_param REQUEST_URI $request_uri;"
                    f" fastcgi_param SCRIPT_NAME $fastcgi_script_name; fastcgi_param SERVER_PROTOCOL $server_protocol; }} }}"
                )
            for name, extra in cphp.items():
                back, ports[name] = free_port(), free_port()
                service = [f"--root={root}/public", f"--port={back}", f"--workers={args.workers}"]
                service += ["--max-requests=100000000", "--no-access-log", "--queue=512"]
                start(name, [args.engine, *extra, "serve", *service])
                up = name.replace("-", "_")
                servers.append(
                    f"upstream {up} {{ server 127.0.0.1:{back}; keepalive 64; }}"
                    f" server {{ listen 127.0.0.1:{ports[name]}; location / {{"
                    f" proxy_pass http://{up}; proxy_http_version 1.1;"
                    f' proxy_set_header Connection ""; }} }}'
                )
            Path(work, "nginx.conf").write_text(NGINX.format(work=work, servers="\n  ".join(servers)))
            start("nginx", ["nginx", "-p", work, "-e", f"{work}/nginx.log", "-c", f"{work}/nginx.conf"])
            engines = list(ports)
            plan = {
                "app": engines,
                "json": ["php-fpm-opcache", "cphp", "cuaphp-snapshot"],
                "db": ["php-fpm-opcache", "cphp", "cuaphp-snapshot"],
            }

            def load(engine, path, connections, seconds, rate=None):
                cmd = [args.loadgen, f"127.0.0.1:{ports[engine]}", f"/{path}.php", str(connections)]
                cmd += [str(seconds), f"{work}/{path}.expected", *([str(rate)] if rate else [])]
                before = cpu_seconds(masters[engine].pid)
                row = json.loads(subprocess.run(cmd, check=True, capture_output=True, text=True).stdout)
                row["server_cpu_s"] = round(cpu_seconds(masters[engine].pid) - before, 3)
                if row["wrong"] or (row["failed"] and not rate):
                    sys.exit(f"{engine} {path}: {row}")
                return row

            def measure(path, names, connections, rate=None):
                rows = {e: [] for e in names}
                for i in range(args.rounds):
                    turn = names[i % len(names):] + names[: i % len(names)]
                    for engine in turn if i % 2 else reversed(turn):
                        rows[engine].append(load(engine, path, connections, args.seconds, rate))
                for engine, got in rows.items():
                    rps = [r["rps"] for r in got]
                    row = {"path": path, "engine": engine, "connections": connections, "rate": rate}
                    row |= {"rps_median": statistics.median(rps), "rps_min": min(rps), "rps_max": max(rps)}
                    for q in ("p50_us", "p95_us", "p99_us"):
                        row[q + "_median"] = statistics.median(r[q] for r in got)
                    row["requests"] = sum(r["ok"] for r in got)
                    row["failed"] = sum(r["failed"] for r in got)
                    row["server_cpu_ms_per_request"] = round(1000 * sum(r["server_cpu_s"] for r in got) / max(row["requests"], 1), 3)
                    row["memory_after_kib"] = memory(masters[engine].pid)
                    row["rounds"] = got
                    results.append(row)
                    kind = f"rate {rate}" if rate else f"c={connections}"
                    print(f"{path:5} {kind:10} {engine:16} {row['rps_median']:8.0f}/s [{row['rps_min']:.0f}, {row['rps_max']:.0f}]"
                          f"  p50 {row['p50_us_median'] / 1000:.2f} p99 {row['p99_us_median'] / 1000:.2f} ms"
                          f"  cpu {row['server_cpu_ms_per_request']} ms  pss {row['memory_after_kib']['Pss']} KiB  failed {row['failed']}", flush=True)
                return rows

            for path, names in plan.items():
                expected = wait_for(ports[engines[0]], f"/{path}.php")
                Path(work, f"{path}.expected").write_bytes(expected)
                for engine in names:
                    if wait_for(ports[engine], f"/{path}.php") != expected:
                        sys.exit(f"{engine}: /{path}.php differs from PHP-FPM")
                for engine in names:
                    load(engine, path, args.workers, args.warmup)
                for connections in (1, 8, 32):
                    measure(path, names, connections)
                # The same arrivals for everybody: 60% of what the slowest engine can take, then
                # 80% of what the fastest can.
                top = [r["rps_median"] for r in results if r["path"] == path and r["connections"] == 8]
                for rate in (round(min(top) * 0.6), round(max(top) * 0.8)):
                    measure(path, names, 64, rate)
        except BaseException:
            log.flush()
            print(Path(work, "servers.log").read_text()[-3000:], file=sys.stderr)
            raise
        finally:
            for p in reversed(masters.values()):
                p.send_signal(signal.SIGTERM)
            for p in masters.values():
                p.wait()
    info = machine.describe(args.php, args.engine)
    settings = {k: getattr(args, k) for k in ("rounds", "seconds", "warmup", "workers")}
    report = {"command": " ".join(sys.argv), "settings": settings, "machine": info, "servers": commands, "results": results}
    Path(args.json).write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()

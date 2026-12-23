"""What the numbers were measured on."""

import hashlib
import os
import subprocess
from pathlib import Path


def first(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return "unknown"


def output(*cmd):
    done = subprocess.run(cmd, capture_output=True, text=True)
    return (done.stdout + done.stderr).strip().splitlines()[0]


def describe(php, engine):
    cpu = next(l.split(":")[1].strip() for l in first("/proc/cpuinfo").splitlines() if l.startswith("model name"))
    return {
        "cpu": cpu,
        "threads": os.cpu_count(),
        "governor": first("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "memory": first("/proc/meminfo").splitlines()[0].split(":")[1].strip(),
        "kernel": os.uname().release,
        "load_average_at_end": os.getloadavg(),
        "php": output(php, "-n", "-v"),
        "cuaphp": output(engine, "--version"),
        "cuaphp_sha256": hashlib.sha256(Path(engine).read_bytes()).hexdigest(),
        "commit": output("git", "rev-parse", "HEAD"),
        "tree_modified": bool(subprocess.run(["git", "status", "--porcelain", "-uno"], capture_output=True).stdout),
    }

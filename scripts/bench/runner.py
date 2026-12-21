#!/usr/bin/env python3
"""Runs one command under /usr/bin/time -v and records it (called by run.sh).

    runner.py RUN_DIR [--perf] [--perf-delay S] [--perf-window S] [--perf-freq HZ] -- COMMAND...

Writes into RUN_DIR:

- log.txt      stdout and stderr of the command, each line prefixed with the Unix time (also echoed)
- time.txt     the report of /usr/bin/time -v
- samples.csv  once a second: CPU, memory and I/O of the command's process tree and of the system
- stages.csv   when each stage started, from the log lines of planetore and Planetiler
- perf/        with --perf: `perf record` of each stage, from DELAY seconds into it until it ends
               (at most WINDOW seconds)
- runner.json  start and end time, exit status, cgroup memory peak

Linux only (reads /proc).
"""

import argparse
import csv
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

TICK = os.sysconf("SC_CLK_TCK")
NCPU = os.cpu_count() or 1

# First match of each stage name marks where it starts. planetore lines look like
# "[2026-12-20T11:30:43.811Z INFO  planetore_core::pipeline] reading source 'osm'",
# Planetiler lines like "0:01:23 [osm_pass1] Starting...".
STAGE_RULES = [
    (re.compile(r"\] reading source '([^']+)'"), "read {0}"),
    (re.compile(r"\] \[([^\]]+)\] pass 1\b"), "{0} pass 1"),
    (re.compile(r"\] \[([^\]]+)\] pass 2\b"), "{0} pass 2"),
    (re.compile(r"\] \[([^\]]+)\] stored \d+ member ways"), "{0} multipolygons"),
    # Plugins' work after reading a source (logged from b65a263 on; before, part of the stage before)
    (re.compile(r"\] source '([^']+)': finishing plugins"), "{0} plugins"),
    (re.compile(r"\] finishing plugins after reading all sources"), "plugins"),
    (re.compile(r"\] featurized \d+ source features"), "sort"),
    (re.compile(r"\] sorted \d+ records"), "encode"),
    (re.compile(r"\] wrote \d+ tiles"), "finish"),
    (re.compile(r"^\s*\d+:\d\d:\d\d (?:[A-Z]{3} )?\[([a-z0-9_]+)(?::[^\]]*)?\]"), "{0}"),
]

SAMPLE_FIELDS = [
    "t", "elapsed", "stage",
    # the command's process tree
    "cpu_cores", "rss", "rss_anon", "rss_file", "rss_shmem", "swap", "threads",
    "read_mbs", "write_mbs", "majflt_s",
    # the whole system
    "sys_busy_cores", "sys_iowait_cores", "mem_available", "cached", "dirty",
    "disk_read_mbs", "disk_write_mbs",
    # the command's cgroup (its own scope when run.sh used systemd-run), page cache included
    "cg_mem",
]


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return None


def kv_kib(text, keys):
    """Fields like "VmRSS:   1234 kB" as bytes."""
    out = dict.fromkeys(keys, 0)
    for line in (text or "").splitlines():
        k, _, v = line.partition(":")
        if k in out:
            out[k] = int(v.split()[0]) * (1024 if v.strip().endswith("kB") else 1)
    return out


def parent_map():
    m = {}
    for d in os.listdir("/proc"):
        if not d.isdigit():
            continue
        s = read(f"/proc/{d}/stat")
        if s is None:
            continue
        ppid = int(s[s.rfind(")") + 2:].split()[1])
        m.setdefault(ppid, []).append(int(d))
    return m


def process_tree(root):
    kids = parent_map()
    out, stack = [], [root]
    while stack:
        p = stack.pop()
        out.append(p)
        stack.extend(kids.get(p, []))
    return out


def physical_disks():
    skip = ("loop", "ram", "zram", "dm-", "md", "sr", "nbd")
    try:
        return {d for d in os.listdir("/sys/block") if not d.startswith(skip)}
    except OSError:
        return set()


class Sampler:
    """Cumulative counters of the process tree and the system, turned into rates per sample."""

    def __init__(self, root_pid, disks):
        self.root = root_pid
        self.disks = disks
        self.prev = None
        self.cgroup = None

    def counters(self):
        c = {"cpu": 0, "read": 0, "write": 0, "majflt": 0, "rss": 0, "rss_anon": 0,
             "rss_file": 0, "rss_shmem": 0, "swap": 0, "threads": 0}
        for pid in process_tree(self.root):
            s = read(f"/proc/{pid}/stat")
            if s is None:
                continue
            f = s[s.rfind(")") + 2:].split()
            # utime, stime, cutime, cstime: CPU of reaped children moves to the parent
            c["cpu"] += sum(int(x) for x in f[11:15]) / TICK
            c["majflt"] += int(f[9]) + int(f[10])
            c["threads"] += int(f[17])
            st = kv_kib(read(f"/proc/{pid}/status"),
                        ["VmRSS", "RssAnon", "RssFile", "RssShmem", "VmSwap"])
            c["rss"] += st["VmRSS"]
            c["rss_anon"] += st["RssAnon"]
            c["rss_file"] += st["RssFile"]
            c["rss_shmem"] += st["RssShmem"]
            c["swap"] += st["VmSwap"]
            io = {}
            for line in (read(f"/proc/{pid}/io") or "").splitlines():
                k, _, v = line.partition(":")
                io[k] = int(v)
            c["read"] += io.get("read_bytes", 0)
            c["write"] += io.get("write_bytes", 0)
        cpu = (read("/proc/stat") or "cpu 0 0 0 0 0").splitlines()[0].split()[1:]
        cpu = [int(x) for x in cpu[:8]] + [0] * max(0, 8 - len(cpu))
        c["sys_total"] = sum(cpu) / TICK
        c["sys_idle"] = cpu[3] / TICK
        c["sys_iowait"] = cpu[4] / TICK
        dr = dw = 0
        for line in (read("/proc/diskstats") or "").splitlines():
            f = line.split()
            if len(f) > 9 and f[2] in self.disks:
                dr += int(f[5]) * 512
                dw += int(f[9]) * 512
        c["disk_read"], c["disk_write"] = dr, dw
        mi = kv_kib(read("/proc/meminfo"), ["MemAvailable", "Cached", "Dirty"])
        c["mem_available"], c["cached"], c["dirty"] = (
            mi["MemAvailable"], mi["Cached"], mi["Dirty"])
        c["cg_mem"] = ""
        if self.cgroup:
            v = read(f"/sys/fs/cgroup{self.cgroup}/memory.current")
            if v:
                c["cg_mem"] = int(v)
        return c

    def sample(self, t):
        c = self.counters()
        c["t"] = t
        row = None
        p = self.prev
        if p is not None:
            dt = max(t - p["t"], 1e-6)

            def rate(k, scale=1.0):
                return max(0.0, (c[k] - p[k]) / dt / scale)

            sys_dt = max(c["sys_total"] - p["sys_total"], 1e-9)
            busy = (sys_dt - (c["sys_idle"] - p["sys_idle"]) - (c["sys_iowait"] - p["sys_iowait"]))
            row = {
                "cpu_cores": round(rate("cpu"), 2),
                "rss": c["rss"], "rss_anon": c["rss_anon"], "rss_file": c["rss_file"],
                "rss_shmem": c["rss_shmem"], "swap": c["swap"], "threads": c["threads"],
                "read_mbs": round(rate("read", 1e6), 1),
                "write_mbs": round(rate("write", 1e6), 1),
                "majflt_s": round(rate("majflt"), 1),
                "sys_busy_cores": round(busy / sys_dt * NCPU, 2),
                "sys_iowait_cores": round((c["sys_iowait"] - p["sys_iowait"]) / sys_dt * NCPU, 2),
                "mem_available": c["mem_available"], "cached": c["cached"], "dirty": c["dirty"],
                "disk_read_mbs": round(rate("disk_read", 1e6), 1),
                "disk_write_mbs": round(rate("disk_write", 1e6), 1),
                "cg_mem": c["cg_mem"],
            }
        self.prev = c
        return row


class Perf:
    """`perf record` of each stage, from `delay` seconds into it until it ends, at most `window`
    seconds: a recording never runs into the next stage, so each one shows one stage."""

    def __init__(self, run_dir, delay, window, freq):
        self.dir = run_dir / "perf"
        self.dir.mkdir(exist_ok=True)
        self.delay, self.window, self.freq = delay, window, freq
        self.pid = None
        self.stage = -1
        self.lock = threading.Lock()
        # The perf process recording the current stage, and the threads waiting for each one
        self.running = None
        self.waiters = []
        self.index = open(self.dir / "index.csv", "w", newline="")
        self.index_csv = csv.writer(self.index)
        self.index_csv.writerow(["start", "end", "stage", "file"])

    def on_stage(self, n, name):
        with self.lock:
            self.stage = n
            self._stop()
        timer = threading.Timer(self.delay, self._start, (n, name))
        timer.daemon = True
        timer.start()

    def _start(self, n, name):
        with self.lock:
            if n != self.stage or self.pid is None or not os.path.exists(f"/proc/{self.pid}"):
                return
            slug = re.sub(r"[^A-Za-z0-9]+", "_", name).strip("_")
            out = self.dir / f"{n:02d}_{slug}.data"
            log = open(self.dir / "perf.log", "a")
            start = time.time()
            # Without a command, perf records until SIGINT (or until the target exits)
            p = subprocess.Popen(
                ["perf", "record", "-e", "cpu-clock", "-F", str(self.freq), "-g",
                 "-p", str(self.pid), "-o", str(out)],
                stdout=log, stderr=log)
            self.running = p
            limit = threading.Timer(self.window, self._stop_if_running, (p,))
            limit.daemon = True
            limit.start()
            waiter = threading.Thread(target=self._wait, args=(p, log, start, name, out),
                                      daemon=True)
            waiter.start()
            self.waiters.append(waiter)

    def _stop(self):
        """Ends the recording in progress (perf writes its file on SIGINT); call with the lock."""
        if self.running is not None and self.running.poll() is None:
            self.running.send_signal(signal.SIGINT)
        self.running = None

    def _stop_if_running(self, p):
        with self.lock:
            if self.running is p:
                self._stop()

    def _wait(self, p, log, start, name, out):
        p.wait()
        end = time.time()
        log.close()
        with self.lock:
            if not self.index.closed:
                self.index_csv.writerow([f"{start:.3f}", f"{end:.3f}", name, out.name])
                self.index.flush()

    def close(self):
        """Ends the recording in progress and waits until perf has written every file."""
        with self.lock:
            self.stage = -1
            self._stop()
        for w in self.waiters:
            w.join(timeout=300)
        with self.lock:
            self.index.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("run_dir", type=Path)
    ap.add_argument("--perf", action="store_true")
    ap.add_argument("--perf-delay", type=float, default=20)
    ap.add_argument("--perf-window", type=float, default=180)
    ap.add_argument("--perf-freq", type=int, default=99)
    ap.add_argument("--interval", type=float, default=1.0)
    argv = sys.argv[1:]
    if "--" not in argv:
        ap.error("put the command after --")
    cut = argv.index("--")
    a = ap.parse_args(argv[:cut])
    cmd = argv[cut + 1:]
    if not cmd:
        ap.error("no command")
    run = a.run_dir

    perf = Perf(run, a.perf_delay, a.perf_window, a.perf_freq) if a.perf else None
    t0 = time.time()
    proc = subprocess.Popen(["/usr/bin/time", "-v", "-o", str(run / "time.txt"), *cmd],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    # Ctrl-C reaches the command (same process group); keep recording until it exits
    signal.signal(signal.SIGINT, signal.SIG_IGN)

    stages = [(t0, "start")]
    stages_file = open(run / "stages.csv", "w", newline="")
    stages_csv = csv.writer(stages_file)
    stages_csv.writerow(["t", "elapsed", "stage"])
    stages_csv.writerow([f"{t0:.3f}", "0.0", "start"])
    stages_file.flush()
    seen = {"start"}

    def read_log():
        with open(run / "log.txt", "w", encoding="utf-8", errors="replace") as log:
            for raw in proc.stdout:
                t = time.time()
                line = raw.decode("utf-8", errors="replace").rstrip("\r\n")
                log.write(f"{t:.3f} {line}\n")
                log.flush()
                print(line, flush=True)
                for pattern, template in STAGE_RULES:
                    m = pattern.search(line)
                    if m:
                        name = template.format(*m.groups())
                        if name not in seen:
                            seen.add(name)
                            stages.append((t, name))
                            stages_csv.writerow([f"{t:.3f}", f"{t - t0:.1f}", name])
                            stages_file.flush()
                            if perf:
                                perf.on_stage(len(stages) - 1, name)
                        break

    reader = threading.Thread(target=read_log, daemon=True)
    reader.start()

    # The command is the child of /usr/bin/time (systemd-run --scope execs into it)
    target = None
    while target is None and proc.poll() is None:
        kids = parent_map().get(proc.pid, [])
        target = kids[0] if kids else None
        if target is None:
            time.sleep(0.05)
    sampler = Sampler(proc.pid, physical_disks())
    cg_peak = 0
    if target is not None and perf:
        perf.pid = target

    def find_cgroup():
        # systemd-run moves itself into its scope before it execs the command, which can be
        # after the child is first seen: look again on every sample until it has moved
        cg = (read(f"/proc/{target}/cgroup") or "").strip().splitlines()
        path = cg[-1].split(":", 2)[2] if cg else ""
        if "/bench-" in path:
            sampler.cgroup = path

    with open(run / "samples.csv", "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=SAMPLE_FIELDS)
        w.writeheader()
        next_t = time.time()
        def watch_cgroup():
            nonlocal cg_peak
            if target is not None and sampler.cgroup is None and t0 + 60 > time.time():
                find_cgroup()
            if sampler.cgroup:
                peak = read(f"/sys/fs/cgroup{sampler.cgroup}/memory.peak")
                if peak:
                    cg_peak = max(cg_peak, int(peak))

        while True:
            watch_cgroup()
            t = time.time()
            row = sampler.sample(t)
            if row:
                if isinstance(row["cg_mem"], int):
                    cg_peak = max(cg_peak, row["cg_mem"])
                row.update(t=f"{t:.3f}", elapsed=f"{t - t0:.1f}", stage=stages[-1][1])
                w.writerow(row)
                f.flush()
            if proc.poll() is not None:
                break
            next_t += a.interval
            # Between samples, keep reading the cgroup's peak: the scope goes away with the
            # command, so a short command would otherwise end before its peak is read
            while proc.poll() is None and time.time() < next_t - 0.1:
                watch_cgroup()
                time.sleep(0.1)
            time.sleep(max(0.0, next_t - time.time()))

    rc = proc.wait()
    reader.join(timeout=10)
    t1 = time.time()
    stages_file.close()
    if perf:
        perf.close()
    json.dump({
        "start": t0, "end": t1, "seconds": t1 - t0, "exit_code": rc,
        "pid": target, "cgroup": sampler.cgroup, "cg_mem_peak": cg_peak or None,
        "stages": [{"t": t, "elapsed": t - t0, "stage": s} for t, s in stages],
    }, open(run / "runner.json", "w"), indent=2)
    return rc


if __name__ == "__main__":
    sys.exit(main())

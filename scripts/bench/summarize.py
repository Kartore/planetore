#!/usr/bin/env python3
"""Summarizes benchmark runs made by run.sh.

    summarize.py RUN_DIR_OR_RUNS_DIR... [--html report.html]

Prints a Markdown table of the runs and, per run, of its stages. With --html, also writes a report
with the same tables and timelines (CPU, memory and disk over time, stages shaded), comparing the
runs when there are several. A directory that holds run directories stands for all of them.
Needs only the Python standard library, so it runs on the instance or on a laptop after
`aws s3 sync`.
"""

import argparse
import csv
import html
import json
import math
import re
import sys
from pathlib import Path

GIB = 1024 ** 3


# --- loading -----------------------------------------------------------------------------------

def load_json(path):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return None


def parse_time_v(path):
    """The report of GNU time -v as {name: value}."""
    out = {}
    try:
        text = path.read_text(errors="replace")
    except OSError:
        return out
    for line in text.splitlines():
        m = re.match(r"\s*(.+?): (.*)$", line)
        if m:
            out[m.group(1)] = m.group(2).strip()
    return out


def wall_seconds(s):
    """"1:02:03" or "2:03.45" as seconds."""
    if not s:
        return None
    parts = [float(p) for p in s.split(":")]
    secs = 0.0
    for p in parts:
        secs = secs * 60 + p
    return secs


def num(v):
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def load_samples(path):
    try:
        with open(path, newline="") as f:
            return list(csv.DictReader(f))
    except OSError:
        return []


PT_FINISHED = re.compile(r"(?:\[([a-z0-9_]+)\] )?Finished in (\S+) cpu:(\S+)(?: gc:(\S+))? avg:(\S+)")


def planetiler_stages(log_path):
    """Planetiler's stages as (stage, time, cpu, gc, avg cores), in the order of its table at the
    end, then the total. Values come from the "[stage] Finished in ... cpu:... gc:... avg:..."
    lines, as the table's columns run together when the CPU time is long (1m15s1h1m27s); stages
    that print no such line (ne_lakes, agg_stop) are taken from the table."""
    try:
        lines = log_path.read_text(errors="replace").splitlines()
    except OSError:
        return []
    finished, table, total, inside = {}, [], None, False
    for line in lines:
        text = line.split(" ", 1)[1] if " " in line else line
        m = PT_FINISHED.search(text)
        if m:
            stage, t, cpu, gc, avg = m.groups()
            if stage:
                finished.setdefault(stage, (stage, t, cpu, gc or "-", avg))
            else:
                total = ("total", t, cpu, gc or "-", avg)
            continue
        if re.match(r"\s*stage\s+time\s+cpu", text):
            inside = True
            continue
        if inside:
            m = re.match(r"\t(\S+)\s+(.+?)\s*$", text)
            if not m:
                inside = False
                continue
            cols = m.group(2).split()
            table.append((m.group(1), cols if len(cols) == 3 else None))
    rows = []
    for stage, cols in table:
        if stage in finished:
            rows.append(finished.pop(stage))
        elif cols:
            rows.append((stage, cols[0], cols[1], "-", cols[2]))
    rows += finished.values()  # a run that stopped before printing its table
    if total:
        rows.append(total)
    return rows


class Run:
    def __init__(self, d):
        self.dir = d
        self.meta = load_json(d / "meta.json") or {}
        self.runner = load_json(d / "runner.json") or {}
        self.stats = load_json(d / "stats.json")
        self.time = parse_time_v(d / "time.txt")
        self.samples = load_samples(d / "samples.csv")
        self.name = self.meta.get("id") or d.name
        self.tool = self.meta.get("tool", "?")
        self.pt_stages = planetiler_stages(d / "log.txt") if self.tool == "planetiler" else []
        start = self.runner.get("start") or self.meta.get("start")
        end = self.runner.get("end") or self.meta.get("end")
        if start is None and self.samples:
            start = num(self.samples[0]["t"]) - num(self.samples[0]["elapsed"])
        if end is None and self.samples:
            end = num(self.samples[-1]["t"])
        self.start, self.end = start, end
        self.stages = []
        stages = self.runner.get("stages")
        if stages is None:
            try:
                with open(d / "stages.csv", newline="") as f:
                    stages = [{"t": float(r["t"]), "stage": r["stage"]} for r in csv.DictReader(f)]
            except OSError:
                stages = []
        for i, s in enumerate(stages):
            t1 = stages[i + 1]["t"] if i + 1 < len(stages) else end
            if start is not None and t1 is not None:
                self.stages.append((s["stage"], s["t"] - start, t1 - start))

    def wall(self):
        return wall_seconds(self.time.get("Elapsed (wall clock) time (h:mm:ss or m:ss)")) or (
            self.end - self.start if self.start is not None and self.end is not None else None)

    def cpu(self):
        u = num(self.time.get("User time (seconds)"))
        s = num(self.time.get("System time (seconds)"))
        return u + s if u is not None and s is not None else None

    def col(self, name):
        return [num(r.get(name)) for r in self.samples]

    def peak(self, name):
        vals = [v for v in self.col(name) if v is not None]
        return max(vals) if vals else None

    def total_mb(self, name):
        """Integral of a MB/s column over the run, in MB."""
        total, prev = 0.0, None
        for r in self.samples:
            t, v = num(r["t"]), num(r.get(name))
            if prev is not None and t is not None and v is not None:
                total += v * (t - prev)
            prev = t
        return total

    def stage_rows(self):
        out = []
        for stage, t0, t1 in self.stages:
            rows = [r for r in self.samples if r.get("stage") == stage]

            def avg(k):
                vals = [num(r.get(k)) for r in rows]
                vals = [v for v in vals if v is not None]
                return sum(vals) / len(vals) if vals else None

            def mx(k):
                vals = [num(r.get(k)) for r in rows]
                vals = [v for v in vals if v is not None]
                return max(vals) if vals else None

            out.append({
                "stage": stage, "start": t0, "seconds": t1 - t0,
                "cores": avg("cpu_cores"), "iowait": avg("sys_iowait_cores"),
                "anon": mx("rss_anon"), "file": mx("rss_file"), "cg": mx("cg_mem"),
                "read": avg("disk_read_mbs"), "write": avg("disk_write_mbs"),
            })
        return out


def find_runs(paths):
    runs = []
    for p in map(Path, paths):
        if (p / "runner.json").exists() or (p / "samples.csv").exists():
            runs.append(Run(p))
        elif p.is_dir():
            for d in sorted(p.iterdir()):
                if d.is_dir() and not d.is_symlink() and (
                        (d / "runner.json").exists() or (d / "samples.csv").exists()):
                    runs.append(Run(d))
    return runs


# --- formatting --------------------------------------------------------------------------------

def dur(s):
    if s is None:
        return "-"
    s = float(s)
    if s < 60:
        return f"{s:.1f}s"
    m, s = divmod(int(round(s)), 60)
    h, m = divmod(m, 60)
    return f"{h}h{m:02d}m{s:02d}s" if h else f"{m}m{s:02d}s"


def gib(b):
    return "-" if b is None else f"{b / GIB:.1f}"


def f1(v):
    return "-" if v is None else f"{v:.1f}"


def f0(v):
    return "-" if v is None else f"{v:,.0f}"


def run_table(runs):
    head = ["run", "tool", "version", "exit", "wall", "CPU time", "avg cores", "max RSS GiB",
            "peak anon GiB", "peak file GiB", "cgroup peak GiB", "disk read GB", "disk write GB",
            "output GiB"]
    rows = []
    for r in runs:
        wall, cpu = r.wall(), r.cpu()
        maxrss = num(r.time.get("Maximum resident set size (kbytes)"))
        rows.append([
            r.name, r.tool, r.meta.get("version") or "-",
            str(r.meta.get("exit_code", r.runner.get("exit_code", "-"))),
            dur(wall), dur(cpu), f1(cpu / wall if cpu and wall else None),
            gib(maxrss * 1024 if maxrss else None), gib(r.peak("rss_anon")),
            gib(r.peak("rss_file")),
            gib(r.meta.get("cgroup_mem_peak_bytes") or r.peak("cg_mem")),
            f1(r.total_mb("disk_read_mbs") / 1000), f1(r.total_mb("disk_write_mbs") / 1000),
            gib(r.meta.get("output_bytes")),
        ])
    return head, rows


STAGE_HEAD = ["stage", "start", "duration", "avg cores", "avg iowait cores", "peak anon GiB",
              "peak file GiB", "peak cgroup GiB", "disk read MB/s", "disk write MB/s"]


def stage_table(r):
    return STAGE_HEAD, [[
        s["stage"], dur(s["start"]), dur(s["seconds"]), f1(s["cores"]), f1(s["iowait"]),
        gib(s["anon"]), gib(s["file"]), gib(s["cg"]), f0(s["read"]), f0(s["write"]),
    ] for s in r.stage_rows()]


def slowest_batch(batches):
    if not batches:
        return "-"
    b = batches[0]
    return (f"{b['seconds']:.1f}s at {b['first_tile']} ({b['tiles']} tiles, "
            f"from {b['start_seconds']:.0f}s into encoding)")


def tool_table(r):
    """The tool's own stage breakdown."""
    if r.stats:
        s = r.stats
        loop = s.get("encode_loop_seconds") or {}
        busy = None
        if loop.get("wall") and loop.get("threads"):
            busy = loop.get("cpu", 0) / (loop["wall"] * loop["threads"]) * 100
        return ["planetore --stats-json", "value"], [
            ["setup", dur(s.get("setup_seconds"))],
            ["read + featurize", dur(s.get("read_seconds"))],
            ["sort", dur(s.get("sort_seconds"))],
            ["encode + write", dur(s.get("write_seconds"))],
            ["total", dur(s.get("total_seconds"))],
            ["peak RSS GiB", gib(s.get("peak_rss_bytes"))],
            ["sort on disk GiB", gib(s.get("sort_disk_bytes"))],
            ["encode threads busy", f"{busy:.0f}%" if busy is not None else "-"],
            # Waits (recorded after planetore v0.1.1); "-" for older builds.
            ["sort senders waited (all threads)", dur(s.get("sort_send_wait_seconds"))],
            ["sorter waited for chunks to be stored", dur(s.get("sort_writer_wait_seconds"))],
            ["encode readers waited for room", dur(loop.get("waiting_for_room"))],
            ["slowest batch", slowest_batch(s.get("slowest_batches"))],
            ["tiles", f0(s.get("tiles"))],
        ]
    if r.pt_stages:
        return ["Planetiler stage", "time", "cpu", "gc", "avg cores"], [list(x) for x in r.pt_stages]
    return None


def failure_table(runs):
    """Runs that failed, with the reason run.sh found (meta.json "failure")."""
    rows = []
    for r in runs:
        code = r.meta.get("exit_code", r.runner.get("exit_code"))
        if code in (0, None):
            continue
        f = r.meta.get("failure") or {}
        rows.append([r.name, code, f.get("reason") or "-"])
    return (["failed run", "exit", "reason"], rows) if rows else None


def markdown(head, rows):
    out = ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    out += ["| " + " | ".join(str(c) for c in row) + " |" for row in rows]
    return "\n".join(out)


# --- charts ------------------------------------------------------------------------------------

def nice_step(span, n=4):
    raw = span / n if span > 0 else 1
    mag = 10 ** math.floor(math.log10(raw))
    for m in (1, 2, 2.5, 5, 10):
        if raw <= m * mag:
            return m * mag
    return 10 * mag


def tick_label(v, top):
    if top >= 10000:
        return f"{v / 1000:g}K"
    if top < 10 and v != int(v):
        return f"{v:.1f}"
    return f"{v:,.0f}"


def downsample(xs, ys, agg, n=900):
    if len(xs) <= n:
        return xs, ys
    size = len(xs) / n
    ox, oy = [], []
    for i in range(n):
        a, b = int(i * size), int((i + 1) * size)
        vals = [y for y in ys[a:b] if y is not None]
        if not vals:
            continue
        ox.append(xs[(a + b - 1) // 2])
        oy.append(max(vals) if agg == "max" else sum(vals) / len(vals))
    return ox, oy


CHART_W, CHART_H = 960, 230
PAD_L, PAD_R, PAD_T, PAD_B = 56, 16, 22, 30
_chart_seq = [0]


def line_chart(title, unit, series, bands=(), x_max=None):
    """series: [(name, slot, xs in minutes, ys, agg)]; bands: [(name, x0, x1)] in minutes."""
    _chart_seq[0] += 1
    cid = f"c{_chart_seq[0]}"
    data = []
    for name, slot, xs, ys, agg in series:
        pts = [(x, y) for x, y in zip(xs, ys) if x is not None and y is not None]
        if not pts:
            continue
        dx, dy = downsample([p[0] for p in pts], [p[1] for p in pts], agg)
        data.append({"name": name, "slot": slot, "x": [round(v, 3) for v in dx],
                     "y": [round(v, 3) for v in dy]})
    if not data:
        return ""
    xm = x_max or max(max(s["x"]) for s in data) or 1
    ymax_raw = max(max(s["y"]) for s in data)
    ystep = nice_step(ymax_raw or 1)
    ym = ystep * max(1, math.ceil((ymax_raw or 1) / ystep))
    pw, ph = CHART_W - PAD_L - PAD_R, CHART_H - PAD_T - PAD_B

    def sx(x):
        return PAD_L + x / xm * pw

    def sy(y):
        return PAD_T + ph - y / ym * ph

    svg = [f'<svg viewBox="0 0 {CHART_W} {CHART_H}" role="img" aria-label="{html.escape(title)}">']
    for i, (name, x0, x1) in enumerate(bands):
        a, b = sx(max(0, x0)), sx(min(xm, x1))
        if b - a <= 0:
            continue
        if i % 2:
            svg.append(f'<rect class="band" x="{a:.1f}" y="{PAD_T}" width="{b - a:.1f}" height="{ph}"/>')
        svg.append(f'<line class="bandedge" x1="{a:.1f}" x2="{a:.1f}" y1="{PAD_T}" y2="{PAD_T + ph}"/>')
        if b - a > len(name) * 6.2 + 8:
            svg.append(f'<text class="bandlabel" x="{a + 4:.1f}" y="{PAD_T - 6}">{html.escape(name)}</text>')
    y = 0.0
    while y <= ym + 1e-9:
        cls = "axis" if y == 0 else "grid"
        svg.append(f'<line class="{cls}" x1="{PAD_L}" x2="{PAD_L + pw}" y1="{sy(y):.1f}" y2="{sy(y):.1f}"/>')
        svg.append(f'<text class="tick" x="{PAD_L - 8}" y="{sy(y) + 4:.1f}" text-anchor="end">'
                   f'{tick_label(y, ym)}</text>')
        y += ystep
    xstep = nice_step(xm, 8)
    x = 0.0
    while x <= xm + 1e-9:
        svg.append(f'<text class="tick" x="{sx(x):.1f}" y="{PAD_T + ph + 18}" text-anchor="middle">'
                   f'{tick_label(x, xm)}</text>')
        x += xstep
    for s in data:
        pts = " ".join(f"{sx(a):.1f},{sy(b):.1f}" for a, b in zip(s["x"], s["y"]))
        svg.append(f'<polyline class="line" style="stroke:var(--s{s["slot"]})" points="{pts}"/>')
    svg.append(f'<line class="cross" x1="0" x2="0" y1="{PAD_T}" y2="{PAD_T + ph}" visibility="hidden"/>')
    svg.append(f'<rect class="hit" x="{PAD_L}" y="{PAD_T}" width="{pw}" height="{ph}"/>')
    svg.append("</svg>")
    legend = "".join(
        f'<span class="key"><i style="background:var(--s{s["slot"]})"></i>{html.escape(s["name"])}</span>'
        for s in data) if len(data) > 1 else ""
    payload = json.dumps({"series": data, "bands": [list(b) for b in bands], "unit": unit,
                          "xm": xm, "ym": ym, "W": CHART_W, "l": PAD_L, "pw": pw})
    payload = payload.replace("</", "<\\/")
    return (f'<figure class="chart" id="{cid}"><figcaption>{html.escape(title)} '
            f'<span class="unit">({html.escape(unit)}; x: minutes from start)</span></figcaption>'
            f'<div class="legend">{legend}</div>{"".join(svg)}'
            f'<div class="tip" hidden></div>'
            f'<script type="application/json">{payload}</script></figure>')


def minutes(r):
    return [(num(s["t"]) - r.start) / 60 if r.start is not None else num(s["elapsed"]) / 60
            for s in r.samples]


def gib_col(r, k):
    return [v / GIB if v is not None else None for v in r.col(k)]


def run_charts(r):
    xs = minutes(r)
    bands = [(name, a / 60, b / 60) for name, a, b in r.stages if name != "start" or b - a > 1]
    mem = [("anon (heap)", 1, xs, gib_col(r, "rss_anon"), "max"),
           ("file (mmap)", 2, xs, gib_col(r, "rss_file"), "max")]
    if any(v is not None for v in r.col("cg_mem")):
        mem.append(("cgroup (incl. page cache)", 3, xs, gib_col(r, "cg_mem"), "max"))
    return "".join([
        line_chart("CPU", "cores", [
            ("process", 1, xs, r.col("cpu_cores"), "mean"),
            ("system I/O wait", 2, xs, r.col("sys_iowait_cores"), "mean")], bands),
        line_chart("Memory", "GiB", mem, bands),
        line_chart("Disk", "MB/s", [
            ("read", 1, xs, r.col("disk_read_mbs"), "mean"),
            ("write", 2, xs, r.col("disk_write_mbs"), "mean")], bands),
    ])


def compare_charts(runs):
    runs = runs[:8]
    out = []
    for title, unit, col, scale, agg in [
        ("CPU of the process", "cores", "cpu_cores", 1, "mean"),
        ("Anonymous memory (heap)", "GiB", "rss_anon", GIB, "max"),
        ("File-backed memory (mmap)", "GiB", "rss_file", GIB, "max"),
        ("Disk read", "MB/s", "disk_read_mbs", 1, "mean"),
        ("Disk write", "MB/s", "disk_write_mbs", 1, "mean"),
    ]:
        series = [(r.name, i + 1, minutes(r),
                   [v / scale if v is not None else None for v in r.col(col)], agg)
                  for i, r in enumerate(runs)]
        out.append(line_chart(title, unit, series))
    return "".join(out)


def html_table(head, rows):
    th = "".join(f"<th>{html.escape(h)}</th>" for h in head)
    trs = "".join("<tr>" + "".join(f"<td>{html.escape(str(c))}</td>" for c in row) + "</tr>"
                  for row in rows)
    return f'<div class="tablewrap"><table><thead><tr>{th}</tr></thead><tbody>{trs}</tbody></table></div>'


CSS = """
.viz-root{color-scheme:light;--surface:#fff;--plane:#f9f9f9;--ink:#191919;--ink2:#666;
--grid:#e7e7e7;--axis:#c2c2c2;--band:rgba(11,11,11,.035);--border:rgba(11,11,11,.10);
--s1:#257de0;--s2:#f47230;--s3:#00b894;--s4:#f2a600;--s5:#ee7fac;--s6:#008a17;--s7:#6a4ce2;--s8:#ec4647}
@media (prefers-color-scheme:dark){:root:where(:not([data-theme="light"])) .viz-root{color-scheme:dark;
--surface:#191919;--plane:#0b0b0b;--ink:#efefef;--ink2:#9c9c9c;--grid:#303030;--axis:#474747;
--band:rgba(255,255,255,.045);--border:rgba(255,255,255,.10);
--s1:#338ced;--s2:#e76624;--s3:#00a888;--s4:#d28e05;--s5:#e24d8b;--s6:#0aac23;--s7:#9887ef;--s8:#eb6263}}
body{margin:0;background:var(--plane)}
.viz-root{font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif;color:var(--ink);
background:var(--plane);padding:24px 32px;max-width:1080px;margin:0 auto}
h1{font-size:22px;margin:0 0 4px}h2{font-size:18px;margin:32px 0 8px}h3{font-size:15px;margin:20px 0 6px}
p.sub{color:var(--ink2);margin:0 0 16px}
.tablewrap{overflow-x:auto;background:var(--surface);border:1px solid var(--border);border-radius:8px;margin:8px 0 16px}
table{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums}
th,td{padding:5px 10px;text-align:right;white-space:nowrap;border-bottom:1px solid var(--grid)}
th{color:var(--ink2);font-weight:600}th:first-child,td:first-child{text-align:left}
tr:last-child td{border-bottom:0}
.chart{position:relative;margin:12px 0 20px;padding:12px 12px 4px;background:var(--surface);
border:1px solid var(--border);border-radius:8px}
figcaption{font-weight:600}.unit{color:var(--ink2);font-weight:400}
.legend{color:var(--ink2);font-size:12px;min-height:18px;margin:2px 0}
.key{margin-right:14px;white-space:nowrap}.key i{display:inline-block;width:14px;height:2px;
border-radius:1px;vertical-align:middle;margin-right:6px}
svg{display:block;width:100%;height:auto;overflow:visible}
.grid{stroke:var(--grid);stroke-width:1}.axis{stroke:var(--axis);stroke-width:1}
.band{fill:var(--band)}.bandedge{stroke:var(--axis);stroke-width:1}
.bandlabel{fill:var(--ink2);font-size:11px}.tick{fill:var(--ink2);font-size:11px;font-variant-numeric:tabular-nums}
.line{fill:none;stroke-width:2;stroke-linejoin:round;stroke-linecap:round}
.cross{stroke:var(--ink2);stroke-width:1}.hit{fill:transparent;cursor:crosshair}
.tip{position:absolute;pointer-events:none;background:var(--surface);border:1px solid var(--border);
border-radius:6px;padding:6px 10px;font-size:12px;box-shadow:0 2px 8px rgba(0,0,0,.12);white-space:nowrap;z-index:2}
.tip .h{color:var(--ink2);margin-bottom:2px}.tip .r{display:flex;align-items:center;gap:6px}
.tip .r b{font-variant-numeric:tabular-nums}.tip .r i{display:inline-block;width:12px;height:2px;border-radius:1px}
.tip .r span{color:var(--ink2)}
"""

JS = r"""
for (const fig of document.querySelectorAll('figure.chart')) {
  const d = JSON.parse(fig.querySelector('script').textContent);
  const svg = fig.querySelector('svg'), hit = fig.querySelector('.hit');
  const cross = fig.querySelector('.cross'), tip = fig.querySelector('.tip');
  const fmt = v => Math.abs(v) >= 100 ? v.toLocaleString(undefined, {maximumFractionDigits: 0})
                                      : v.toLocaleString(undefined, {maximumFractionDigits: 1});
  const nearest = (xs, x) => { let lo = 0, hi = xs.length - 1;
    while (lo < hi) { const m = (lo + hi) >> 1; if (xs[m] < x) lo = m + 1; else hi = m; }
    if (lo > 0 && Math.abs(xs[lo - 1] - x) < Math.abs(xs[lo] - x)) lo--; return lo; };
  const show = ev => {
    const r = svg.getBoundingClientRect(), k = d.W / r.width;
    const px = (ev.clientX - r.left) * k, x = Math.max(0, Math.min(d.xm, (px - d.l) / d.pw * d.xm));
    const sx = d.l + x / d.xm * d.pw;
    cross.setAttribute('x1', sx); cross.setAttribute('x2', sx); cross.setAttribute('visibility', 'visible');
    tip.replaceChildren();
    const h = document.createElement('div'); h.className = 'h';
    const band = d.bands.find(b => x >= b[1] && x < b[2]);
    h.textContent = `${x.toFixed(1)} min` + (band ? ` · ${band[0]}` : '');
    tip.appendChild(h);
    for (const s of d.series) {
      const i = nearest(s.x, x);
      if (Math.abs(s.x[i] - x) > d.xm / 50) continue;
      const row = document.createElement('div'); row.className = 'r';
      const key = document.createElement('i'); key.style.background = `var(--s${s.slot})`;
      const val = document.createElement('b'); val.textContent = `${fmt(s.y[i])} ${d.unit}`;
      const name = document.createElement('span'); name.textContent = s.name;
      row.append(key, val, name); tip.appendChild(row);
    }
    tip.hidden = false;
    const fr = fig.getBoundingClientRect(), left = ev.clientX - fr.left + 14;
    tip.style.left = Math.min(left, fr.width - tip.offsetWidth - 8) + 'px';
    tip.style.top = (ev.clientY - fr.top + 12) + 'px';
  };
  hit.addEventListener('pointermove', show);
  hit.addEventListener('pointerleave', () => { tip.hidden = true; cross.setAttribute('visibility', 'hidden'); });
}
"""


def report_html(runs):
    parts = ['<!DOCTYPE html><html><head><meta charset="utf-8">'
             '<meta name="viewport" content="width=device-width,initial-scale=1">'
             '<title>Planet benchmark report</title>'
             f'<style>{CSS}</style></head><body><div class="viz-root">'
             '<h1>Planet benchmark report</h1>']
    inst = sorted({r.meta.get("instance_type") or "?" for r in runs})
    parts.append(f'<p class="sub">{len(runs)} run(s) on {html.escape(", ".join(inst))}. '
                 'Memory: anon is the heap, file is mmap-ed files (node stores, temporary data), '
                 'cgroup adds the page cache charged to the run. Disk: all physical disks.</p>')
    parts.append("<h2>Runs</h2>" + html_table(*run_table(runs)))
    ft = failure_table(runs)
    if ft:
        parts.append("<h2>Failures</h2>" + html_table(*ft)
                     + '<p class="sub">Details in each run\'s failure.txt.</p>')
    if len(runs) > 1:
        parts.append("<h2>Compared over time</h2>")
        if len(runs) > 8:
            parts.append('<p class="sub">Only the first 8 runs are drawn.</p>')
        parts.append(compare_charts(runs))
    for r in runs:
        parts.append(f"<h2>{html.escape(r.name)}</h2>")
        parts.append(f'<p class="sub"><code>{html.escape(r.meta.get("command", ""))}</code></p>')
        parts.append(html_table(*stage_table(r)))
        t = tool_table(r)
        if t:
            parts.append(html_table(*t))
        parts.append(run_charts(r))
    parts.append(f"<script>{JS}</script></div></body></html>")
    return "".join(parts)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("dirs", nargs="+")
    ap.add_argument("--html", type=Path, help="also write an HTML report with timelines")
    a = ap.parse_args()
    runs = find_runs(a.dirs)
    if not runs:
        sys.exit("no runs found")
    print(markdown(*run_table(runs)))
    ft = failure_table(runs)
    if ft:
        print()
        print(markdown(*ft))
    for r in runs:
        print(f"\n### {r.name}\n")
        print(markdown(*stage_table(r)))
        t = tool_table(r)
        if t:
            print()
            print(markdown(*t))
    if a.html:
        a.html.write_text(report_html(runs))
        print(f"\nreport: {a.html}")


if __name__ == "__main__":
    main()

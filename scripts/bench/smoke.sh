#!/usr/bin/env bash
# A few minutes' check of the whole setup on a small input, after setup.sh, build.sh and
# `fetch.sh --pbf ...` (ec2-user-data.sh does all of it in smoke mode):
#
#   smoke.sh [REF]          (default main)
#
# Runs a series (series.sh) of: both tools on BOUNDS (default: the Sapporo fixture's area), planetore
# under a cgroup memory limit, run.sh --perf on a busy loop, and two steps that must fail (a ref that
# does not exist, and a run over its memory limit). Then checks what was recorded: runs, samples,
# cgroup memory, the memory limit, perf flame graphs, failure reasons (OOM kill included), the
# instance details and the instance store. Writes BENCH_ROOT/smoke/result.json and result.md (copied
# to BENCH_S3) and exits 0 when every check passed.
set -euo pipefail
. "$(dirname "$0")/common.sh"

ref=${1:-main}
bounds=${BOUNDS:-141.30,43.03,141.40,43.09}
out=$BENCH_ROOT/smoke
mkdir -p "$out" "$BENCH_TMP"

cat >"$BENCH_TMP/smoke-busy.py" <<'EOF'
# Two "stages" of busy work, for run.sh --perf
import time
print("[smoke INFO  x] reading source 'osm'", flush=True)
end = time.time() + 6
while time.time() < end:
    sum(i * i for i in range(10000))
print("[smoke INFO  x] sorted 1 records", flush=True)
end = time.time() + 6
while time.time() < end:
    sum(i * i for i in range(10000))
EOF
cat >"$BENCH_TMP/smoke-alloc.py" <<'EOF'
# Touches 1 GiB, over the 256M limit of its run
x = bytearray(1 << 30)
for i in range(0, len(x), 4096):
    x[i] = 1
EOF

steps=(
    "BOUNDS=$bounds STORAGE=mmap NODEMAP_TYPE=sparsearray NODEMAP_STORAGE=mmap XMX=4g planetiler.sh smoke"
    "BOUNDS=$bounds planetore.sh $ref smoke"
    "BOUNDS=$bounds planetore.sh $ref smoke-memlimit --mem-limit 2G"
    "PERF_DELAY=1 PERF_WINDOW=3 run.sh -n smoke-perf --perf -- python3 -u $BENCH_TMP/smoke-busy.py"
    "planetore.sh no-such-ref-for-smoke smoke-fail"
    "run.sh -n smoke-oom --mem-limit 256M -- python3 $BENCH_TMP/smoke-alloc.py"
)
set +e
"$BENCH_DIR/series.sh" smoke -- "${steps[@]}"
set -e
series=
for d in "$BENCH_ROOT"/series/*_smoke; do
    series=$d # the newest: names start with the UTC time
done
[ -d "$series" ] || die "series.sh left no record"

set +e
python3 - "$series" "$BENCH_RUNS" "$out" "$BENCH_ROOT" <<'EOF'
import json, subprocess, sys
from pathlib import Path

series, runs_dir, out, root = map(Path, sys.argv[1:5])
steps = json.loads((series / "status.json").read_text())["steps"]
checks = []


def check(name, ok, detail=""):
    checks.append({"check": name, "ok": bool(ok), "detail": str(detail)[:400]})


def meta(run):
    try:
        return json.loads((runs_dir / run / "meta.json").read_text())
    except (OSError, ValueError):
        return {}


def step(i):
    return steps[i - 1]


for i, label in ((1, "planetiler"), (2, "planetore"), (3, "planetore under --mem-limit 2G"),
                 (4, "run.sh --perf")):
    s = step(i)
    check(f"step {i} ({label}) succeeds", s["result"] == "ok", s.get("reason") or s["result"])
    for run in s.get("runs") or []:
        d, m = runs_dir / run, meta(run)
        samples = (d / "samples.csv").read_text().splitlines() if (d / "samples.csv").exists() else []
        check(f"{run}: meta.json, samples and report", m and len(samples) > 1 and (d / "report.html").exists(),
              f"{len(samples) - 1} samples")
        check(f"{run}: cgroup memory recorded", m.get("cgroup_mem_peak_bytes"),
              m.get("cgroup_mem_peak_bytes"))
        check(f"{run}: instance recorded", m.get("instance_type") and m.get("instance_id"),
              f"{m.get('instance_type')} {m.get('instance_id')}")
        if i in (1, 2, 3):
            check(f"{run}: output written", (m.get("output_bytes") or 0) > 0, m.get("output_bytes"))
        if i == 1:
            check(f"{run}: Planetiler version found", m.get("version"), m.get("version"))
        if i == 2:
            check(f"{run}: stats.json written", (d / "stats.json").exists())
        if i == 3:
            check(f"{run}: memory limit applied", m.get("mem_limit") == "2G", m.get("mem_limit"))
        if i == 4:
            svgs = sorted(p.name for p in (d / "perf").glob("*.svg"))
            tops = [p for p in (d / "perf").glob("*.top.txt") if p.stat().st_size > 0]
            check(f"{run}: perf flame graphs", len(svgs) >= 2 and tops, ", ".join(svgs))
    if not s.get("runs"):
        check(f"step {i} ({label}) made a run", False, "no run directory in its output")

s = step(5)
check("step 5 (unknown ref) fails with its reason",
      s["result"] == "failed" and "no such ref" in (s.get("reason") or ""), s.get("reason"))
s = step(6)
m = meta((s.get("runs") or [""])[-1])
f = m.get("failure") or {}
check("step 6 (over its memory limit) fails as an OOM kill",
      s["result"] == "failed" and f.get("oom_kill"), s.get("reason"))

src = subprocess.run(["findmnt", "-no", "SOURCE", str(root)], capture_output=True, text=True).stdout.strip()
model = subprocess.run(["lsblk", "-sno", "MODEL", src], capture_output=True, text=True).stdout if src else ""
check(f"{root} is on the instance store", "Instance Storage" in model, f"{src}: {' '.join(model.split())}")

ok = all(c["ok"] for c in checks)
result = {"ok": ok, "series": series.name, "checks": checks}
(out / "result.json").write_text(json.dumps(result, indent=2))
lines = [f"# Smoke test: {'PASS' if ok else 'FAIL'}", "", f"series {series.name}", "",
         "| check | ok | detail |", "|---|---|---|"]
lines += [f"| {c['check']} | {'yes' if c['ok'] else '**NO**'} | {c['detail'].replace('|', '/')} |" for c in checks]
(out / "result.md").write_text("\n".join(lines) + "\n")
print("\n".join(lines))
sys.exit(0 if ok else 1)
EOF
rc=$?
set -e
if [ -n "$BENCH_S3" ]; then
    aws s3 cp --only-show-errors "$out/result.json" "${BENCH_S3%/}/result.json" || true
    aws s3 cp --only-show-errors "$out/result.md" "${BENCH_S3%/}/result.md" || true
fi
exit $rc

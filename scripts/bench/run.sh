#!/usr/bin/env bash
# One measured run. Everything about it goes into BENCH_RUNS/<UTC time>_<NAME>/:
#
#   run.sh -n NAME [options] -- COMMAND [ARGS...]
#
#   -n, --name NAME    name of the run (letters, digits, . _ -)
#   --output FILE      the file the command writes: its size and `planetore inspect` summary are kept
#   --mem-limit SIZE   cap the memory of the command (cgroup MemoryMax, e.g. 64G; page cache counts,
#                      swap off). Needs root and systemd
#   --perf             `perf record` 60 s of each stage (root; a build.sh --fp binary gives call stacks)
#   --keep-caches      do not drop the page cache before the run (dropped by default, as root)
#
# `{run}` in the command is replaced by the run directory (e.g. --stats-json {run}/stats.json).
# As root with systemd, the command runs in its own scope (systemd-run --scope), so that the
# memory of its cgroup (page cache included) is recorded too.
#
# Files: cmd.txt, env.txt, meta.json, log.txt, time.txt, samples.csv, stages.csv, runner.json,
# sar.bin and sar_*.csv, perf/ (with --perf), inspect.json (with --output), and what the command
# writes into {run}. Copied to BENCH_S3/runs/ when BENCH_S3 is set.
set -euo pipefail
. "$(dirname "$0")/common.sh"

name=
output=
mem_limit=
perf=0
drop=1
while [ $# -gt 0 ]; do
    case $1 in
    -n | --name) name=$2; shift 2 ;;
    --output) output=$2; shift 2 ;;
    --mem-limit) mem_limit=$2; shift 2 ;;
    --perf) perf=1; shift ;;
    --keep-caches) drop=0; shift ;;
    --) shift; break ;;
    -h | --help) sed -n '2,22p' "$0"; exit 0 ;;
    *) die "unknown option: $1 (put the command after --)" ;;
    esac
done
[ $# -gt 0 ] || die "no command (run.sh -n NAME -- COMMAND ...)"
[[ $name =~ ^[A-Za-z0-9._-]+$ ]] || die "-n NAME is required (letters, digits, . _ -)"
if [ $perf = 1 ]; then
    is_root || die "--perf needs root"
    command -v perf >/dev/null || die "--perf needs perf (setup.sh installs it)"
fi

id=$(date -u +%Y%m%dT%H%M%SZ)_$name
run=$BENCH_RUNS/$id
mkdir -p "$run"
cmd=()
for a in "$@"; do
    cmd+=("${a//\{run\}/$run}")
done
printf '%q ' "${cmd[@]}" | sed 's/ $//' >"$run/cmd.txt"
echo >>"$run/cmd.txt"

imds_token=$(curl -s -m 2 -X PUT http://169.254.169.254/latest/api/token \
    -H 'X-aws-ec2-metadata-token-ttl-seconds: 300' 2>/dev/null || true)
imds() {
    [ -n "$imds_token" ] || return 0
    curl -s -m 2 -H "X-aws-ec2-metadata-token: $imds_token" \
        "http://169.254.169.254/latest/meta-data/$1" 2>/dev/null || true
}
export INSTANCE_TYPE INSTANCE_ID AZ
INSTANCE_TYPE=$(imds instance-type)
INSTANCE_ID=$(imds instance-id)
AZ=$(imds placement/availability-zone)

section() {
    echo
    echo "== $1"
    shift
    "$@" 2>&1 || true
}
{
    section date date -u
    section instance echo "type=$INSTANCE_TYPE id=$INSTANCE_ID az=$AZ ami=$(imds ami-id)"
    section uname uname -a
    section os cat /etc/os-release
    section lscpu lscpu
    section memory free -g
    section disks lsblk -o NAME,MODEL,SIZE,TYPE,FSTYPE,MOUNTPOINTS
    section df df -h "$BENCH_ROOT" "$BENCH_TMP" "$BENCH_OUT"
    section "transparent hugepages" cat /sys/kernel/mm/transparent_hugepage/enabled \
        /sys/kernel/mm/transparent_hugepage/defrag
    section sysctl sysctl vm.swappiness vm.dirty_ratio vm.dirty_background_ratio \
        vm.overcommit_memory vm.max_map_count kernel.perf_event_paranoid
    section swap swapon --show
    section ulimit bash -c 'ulimit -a'
    section rust rustc -V
    section java java -version
    # The scripts' version (they may come from a tarball, without git)
    section scripts sha256sum "$BENCH_DIR"/*.sh "$BENCH_DIR"/*.py
    if [[ $(basename "${cmd[0]}") == planetore* ]]; then
        section planetore "${cmd[0]}" --version
        section "planetore build" cat "${cmd[0]}.info"
    fi
    section command cat "$run/cmd.txt"
    section cwd pwd
} >"$run/env.txt"

if is_root && [ -d /run/systemd/system ] && command -v systemd-run >/dev/null; then
    scope=(systemd-run --scope --quiet --collect "--unit=bench-$id")
    if [ -n "$mem_limit" ]; then
        scope+=(-p "MemoryMax=$mem_limit" -p MemorySwapMax=0)
    fi
    cmd=("${scope[@]}" -- "${cmd[@]}")
elif [ -n "$mem_limit" ]; then
    die "--mem-limit needs root and systemd"
fi

dropped=0
if [ $drop = 1 ]; then
    sync
    if is_root && { echo 3 >/proc/sys/vm/drop_caches; } 2>/dev/null; then
        dropped=1
        say "dropped the page cache"
    else
        say "could not drop the page cache (needs root)"
    fi
fi

sar_pid=
if command -v sar >/dev/null; then
    sar -o "$run/sar.bin" 1 >/dev/null 2>&1 &
    sar_pid=$!
fi

runner_args=()
[ $perf = 1 ] && runner_args+=(--perf --perf-delay "${PERF_DELAY:-20}" --perf-window "${PERF_WINDOW:-60}")
say "run $id"
set +e
python3 "$BENCH_DIR/runner.py" "$run" "${runner_args[@]}" -- "${cmd[@]}"
rc=$?
set -e
if [ -n "$sar_pid" ]; then
    kill "$sar_pid" 2>/dev/null || true
    wait "$sar_pid" 2>/dev/null || true
fi
say "finished with exit status $rc"

if [ -s "$run/sar.bin" ] && command -v sadf >/dev/null; then
    sadf -d "$run/sar.bin" -- -u ALL >"$run/sar_cpu.csv" 2>/dev/null || true
    sadf -d "$run/sar.bin" -- -r ALL >"$run/sar_mem.csv" 2>/dev/null || true
    sadf -d "$run/sar.bin" -- -B >"$run/sar_paging.csv" 2>/dev/null || true
    sadf -d "$run/sar.bin" -- -d -p >"$run/sar_disk.csv" 2>/dev/null || true
fi

if [ -n "$output" ] && [ -f "$output" ]; then
    inspector=$(newest_binary)
    if [ -x "$inspector" ]; then
        "$inspector" inspect "$output" --json >"$run/inspect.json" 2>"$run/inspect.err" || true
    fi
fi

if [ $perf = 1 ]; then
    for data in "$run"/perf/*.data; do
        [ -f "$data" ] || continue
        base=${data%.data}
        say "perf report of $(basename "$data")"
        perf report -i "$data" --stdio --no-children --sort symbol --percent-limit 0.3 \
            >"$base.top.txt" 2>/dev/null || true
        if command -v inferno-collapse-perf >/dev/null; then
            perf script -i "$data" 2>/dev/null | inferno-collapse-perf >"$base.folded" || true
            inferno-flamegraph --title "$id $(basename "$base")" <"$base.folded" >"$base.svg" 2>/dev/null ||
                true
        fi
    done
fi

OUTPUT=$output MEM_LIMIT=$mem_limit DROPPED=$dropped PERF=$perf NAME=$name RUN_ID=$id \
    python3 - "$run" <<'EOF' || say "could not write meta.json"
import json, os, re, sys
from pathlib import Path

run = Path(sys.argv[1])
r = json.load(open(run / "runner.json"))
cmd = (run / "cmd.txt").read_text().strip()
log_head = ""
with open(run / "log.txt", errors="replace") as f:
    for _ in range(50):
        log_head += f.readline()
tool = "other"
version = None
if re.search(r"(^|/)planetore[^ /]* ", cmd):
    tool = "planetore"
    m = re.search(r"== planetore\n(.*)", (run / "env.txt").read_text())
    version = m.group(1).strip() if m else None
elif "planetiler" in cmd:
    tool = "planetiler"
    m = re.search(r"Planetiler (\S+?),? ", log_head)
    version = m.group(1) if m else None
output = os.environ["OUTPUT"] or None
meta = {
    "id": os.environ["RUN_ID"],
    "name": os.environ["NAME"],
    "tool": tool,
    "version": version,
    "command": cmd,
    "cwd": os.getcwd(),
    "exit_code": r["exit_code"],
    "start": r["start"],
    "end": r["end"],
    "seconds": r["seconds"],
    "instance_type": os.environ.get("INSTANCE_TYPE") or None,
    "instance_id": os.environ.get("INSTANCE_ID") or None,
    "availability_zone": os.environ.get("AZ") or None,
    "cpus": os.cpu_count(),
    "mem_total_bytes": int(re.search(r"MemTotal:\s+(\d+)", open("/proc/meminfo").read()).group(1)) * 1024,
    "kernel": os.uname().release,
    "dropped_page_cache": os.environ["DROPPED"] == "1",
    "mem_limit": os.environ["MEM_LIMIT"] or None,
    "perf": os.environ["PERF"] == "1",
    "cgroup_mem_peak_bytes": r.get("cg_mem_peak"),
    "output": output,
    "output_bytes": os.path.getsize(output) if output and os.path.exists(output) else None,
}
json.dump(meta, open(run / "meta.json", "w"), indent=2)
EOF

ln -sfn "$id" "$BENCH_RUNS/latest"
echo
python3 "$BENCH_DIR/summarize.py" "$run" --html "$run/report.html" || true
if [ -n "$BENCH_S3" ]; then
    say "copying to ${BENCH_S3%/}/runs/$id/"
    # cp, not sync: a new prefix needs no listing, so s3:PutObject is the only permission it uses
    aws s3 cp --recursive --only-show-errors "$run" "${BENCH_S3%/}/runs/$id/" || say "copy to S3 failed"
fi
echo "run directory: $run"
exit "$rc"

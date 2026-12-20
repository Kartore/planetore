#!/usr/bin/env bash
# Runs steps one after another and records each one, including why it failed, so that a chain of
# runs left alone leaves a record even when a step dies before run.sh measures anything:
#
#   series.sh NAME [--stop-on-failure] [--poweroff] -- 'STEP' ['STEP'...]
#   series.sh NAME [options] -f STEPS_FILE          (one step per line; # starts a comment)
#
#   series.sh night -- 'planetiler.sh base1' 'planetore.sh main base1' \
#                      'planetore.sh main base2' 'planetiler.sh base2'
#
# A step is a shell command line, run by bash with this directory first on PATH (so the scripts here
# need no path) and variables can be set in front of it ('BOUNDS=... planetore.sh main x'). A failed
# step does not stop the series unless --stop-on-failure. Ctrl-C stops the running step (it is still
# recorded and copied) and skips the rest. When BENCH_STOP_FILE names a file that has a line, a step
# stopped that way is recorded with that line as the reason (ec2-user-data.sh writes why it stopped
# the series there: a Spot interruption or the time limit).
#
#   --stop-on-failure  skip the remaining steps after a failure
#   --poweroff         power the machine off at the end, after the record is copied (an instance
#                      launched with --instance-initiated-shutdown-behavior terminate goes away)
#
# Record, in BENCH_ROOT/series/<UTC time>_<NAME>/ and copied to BENCH_S3/series/ after every step:
#   steps.txt    the steps
#   NN.log       everything step NN printed
#   status.json  per step: command, result (ok, failed, interrupted, skipped, pending), exit
#   status.md    status, start, seconds, its run directories (BENCH_RUNS) and, on failure, the reason
#   report.html  summarize.py of the series' runs (at the end)
set -euo pipefail
. "$(dirname "$0")/common.sh"

usage="usage: series.sh NAME [--stop-on-failure] [--poweroff] (-- 'STEP'... | -f STEPS_FILE)"
[ $# -ge 1 ] || die "$usage"
name=$1
shift
[[ $name =~ ^[A-Za-z0-9._-]+$ ]] || die "NAME: letters, digits, . _ - ($usage)"
stop_on_failure=0
poweroff=0
steps=()
while [ $# -gt 0 ]; do
    case $1 in
    --stop-on-failure) stop_on_failure=1; shift ;;
    --poweroff) poweroff=1; shift ;;
    -f)
        [ -f "${2:-}" ] || die "no steps file: ${2:-}"
        while IFS= read -r line || [ -n "$line" ]; do
            line=${line%%#*}
            [[ $line =~ [^[:space:]] ]] && steps+=("$line")
        done <"$2"
        shift 2
        ;;
    --) shift; steps+=("$@"); break ;;
    -h | --help) sed -n '2,27p' "$0"; exit 0 ;;
    *) die "unknown option: $1 ($usage)" ;;
    esac
done
[ ${#steps[@]} -gt 0 ] || die "no steps ($usage)"
for s in "${steps[@]}"; do
    [[ $s != *$'\n'* ]] || die "a step must be one line: $s"
done
if [ $poweroff = 1 ]; then
    need_root
fi

id=$(date -u +%Y%m%dT%H%M%SZ)_$name
dir=$BENCH_ROOT/series/$id
mkdir -p "$dir"
printf '%s\n' "${steps[@]}" >"$dir/steps.txt"
: >"$dir/status.tsv"
total=${#steps[@]}

# status.tsv: n, result, exit, start (epoch), seconds, run directories, reason
record() {
    local reason=${7//$'\t'/ }
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "$6" "${reason//$'\n'/ }" \
        >>"$dir/status.tsv"
}

helper() {
    python3 - "$@" <<'EOF'
import datetime, json, os, re, sys
from pathlib import Path

mode, d = sys.argv[1], Path(sys.argv[2])
if mode == "reason":
    # Why a step failed: the reason run.sh gave for its run, else our scripts' "error:" lines,
    # else other error-looking lines, else the last line it printed
    log, rc, runs_dir = Path(sys.argv[3]), int(sys.argv[4]), Path(sys.argv[5])
    runs = sys.argv[6].split(",") if len(sys.argv) > 6 and sys.argv[6] else []
    for run in reversed(runs):
        try:
            f = json.loads((runs_dir / run / "meta.json").read_text()).get("failure")
        except (OSError, ValueError):
            f = None
        if f and f.get("reason"):
            print(f"{run}: {f['reason']}")
            sys.exit()
    lines = [l.rstrip() for l in log.read_text(errors="replace").splitlines() if l.strip()]
    pick = [l for l in lines if l.startswith("error: ")] or [
        l for l in lines if re.search(r"\berror\b|fatal|panicked|exception|no space left", l, re.I)]
    if rc == 130:
        try:
            stop = Path(os.environ.get("BENCH_STOP_FILE") or "/nonexistent").read_text().strip()
        except OSError:
            stop = ""
        print((f"stopped: {stop}" if stop else "interrupted (Ctrl-C)") + (f"; {pick[-1][:300]}" if pick else ""))
    elif pick:
        print(pick[-1][:300])
    else:
        print(f"exit status {rc}" + (f": {lines[-1][:300]}" if lines else ""))
    sys.exit()

# render: status.json and status.md from steps.txt and status.tsv
steps = (d / "steps.txt").read_text().splitlines()
done = {}
for line in (d / "status.tsv").read_text().splitlines():
    n, result, rc, start, secs, runs, reason = (line.split("\t") + [""] * 7)[:7]
    done[int(n)] = dict(result=result, exit_code=int(rc) if rc else None,
                        start=float(start) if start else None,
                        seconds=float(secs) if secs else None,
                        runs=[r for r in runs.split(",") if r], reason=reason or None)
out = []
for i, cmd in enumerate(steps, 1):
    s = {"step": i, "command": cmd}
    s.update(done.get(i, {"result": "pending"}))
    out.append(s)
json.dump({"series": d.name, "steps": out}, open(d / "status.json", "w"), indent=2)


def hms(x):
    x = int(round(x))
    return f"{x // 3600}h{x % 3600 // 60:02d}m{x % 60:02d}s" if x >= 3600 else f"{x // 60}m{x % 60:02d}s"


rows = ["| step | command | result | exit | start (UTC) | time | runs | reason |",
        "|---|---|---|---|---|---|---|---|"]
for s in out:
    start = s.get("start")
    rows.append("| {} | `{}` | {} | {} | {} | {} | {} | {} |".format(
        s["step"], s["command"].replace("|", "\\|"), s["result"],
        "" if s.get("exit_code") is None else s["exit_code"],
        datetime.datetime.fromtimestamp(start, datetime.timezone.utc).strftime("%H:%M:%S") if start else "",
        hms(s["seconds"]) if s.get("seconds") is not None else "",
        "<br>".join(s.get("runs") or []), (s.get("reason") or "").replace("|", "\\|")))
(d / "status.md").write_text(f"# Series {d.name}\n\n" + "\n".join(rows) + "\n")
print("\n".join(rows))
EOF
}

upload() {
    [ -n "$BENCH_S3" ] || return 0
    aws s3 cp --recursive --only-show-errors "$dir" "${BENCH_S3%/}/series/$id/" ||
        say "copy of the series record to S3 failed"
}

interrupted=0
trap 'interrupted=1' INT
helper render "$dir" >/dev/null
upload
say "series $id: $total steps, recorded in $dir${BENCH_S3:+ and ${BENCH_S3%/}/series/$id/}"

failed=0
all_runs=()
for i in "${!steps[@]}"; do
    n=$((i + 1))
    nn=$(printf '%02d' "$n")
    step=${steps[$i]}
    if [ $interrupted = 1 ] || { [ $failed = 1 ] && [ $stop_on_failure = 1 ]; }; then
        if [ $interrupted = 0 ]; then
            why="an earlier step failed"
        elif [ -n "${BENCH_STOP_FILE:-}" ] && [ -s "$BENCH_STOP_FILE" ]; then
            why="series stopped: $(head -1 "$BENCH_STOP_FILE")"
        else
            why="series interrupted"
        fi
        record "$n" skipped "" "" "" "" "$why"
        continue
    fi
    say "step $n/$total: $step"
    start=$(date +%s.%N)
    set +e
    # tee -i: Ctrl-C must not kill the tee, or run.sh would die of SIGPIPE before copying its run
    (cd "$BENCH_DIR" && PATH=$BENCH_DIR:$PATH exec bash -c "$step") 2>&1 | tee -i "$dir/$nn.log"
    rc=${PIPESTATUS[0]}
    set -e
    secs=$(awk -v a="$start" -v b="$(date +%s.%N)" 'BEGIN {printf "%.1f", b - a}')
    runs=$(sed -n 's|^run directory: .*/||p' "$dir/$nn.log" | paste -sd, -)
    [ -n "$runs" ] && IFS=, read -r -a step_runs <<<"$runs" && all_runs+=("${step_runs[@]}")
    if [ "$rc" = 0 ]; then
        record "$n" ok 0 "$start" "$secs" "$runs" ""
        say "step $n/$total: ok ($secs s)"
    else
        reason=$(helper reason "$dir" "$dir/$nn.log" "$rc" "$BENCH_RUNS" "$runs" 2>/dev/null ||
            echo "exit status $rc")
        result=failed
        { [ "$rc" = 130 ] || [ $interrupted = 1 ]; } && result=interrupted && interrupted=1
        record "$n" "$result" "$rc" "$start" "$secs" "$runs" "$reason"
        failed=1
        say "step $n/$total: $result ($secs s): $reason"
    fi
    helper render "$dir" >/dev/null
    upload
done

if [ ${#all_runs[@]} -gt 0 ]; then
    dirs=()
    for r in "${all_runs[@]}"; do
        dirs+=("$BENCH_RUNS/$r")
    done
    python3 "$BENCH_DIR/summarize.py" "${dirs[@]}" --html "$dir/report.html" >"$dir/summary.md" 2>&1 || true
fi
echo
helper render "$dir"
upload
say "series $id done: $dir${BENCH_S3:+ (copied to ${BENCH_S3%/}/series/$id/)}"
if [ $poweroff = 1 ]; then
    say "powering off"
    systemctl poweroff || shutdown -h now
fi
[ $interrupted = 1 ] && exit 130
[ $failed = 1 ] && exit 1
exit 0

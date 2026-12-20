#!/bin/bash
# Runs a command (usually a planetore build) while recording, from the outside, where its time
# and memory go. Nothing in planetore itself is needed beyond its usual log.
#
#   scripts/profile-run.sh OUTDIR COMMAND [ARGS...]
#
# Writes to OUTDIR:
#   log              the command's stdout and stderr (its timestamps mark the phases)
#   time.txt         /usr/bin/time -v: wall and CPU time, peak RSS
#   pidstat.txt      CPU (user, system, waiting to run), memory, page faults and disk I/O of each
#                    thread; threads are named pbf-read, node-store, sorter, sort-N, and the rayon
#                    workers carry the process name
#   vmstat.txt       free memory, page cache, swap, run queue of the machine
#   iostat.txt       utilisation, throughput and latency of each disk
#   perf-N.folded.gz CPU samples of window N, as "count thread;outer;...;inner" stacks
#   perf-times.txt   start time of each window
#
# Environment:
#   INTERVAL   seconds between pidstat, vmstat and iostat samples (default 5)
#   PERF_SECS  length of each CPU profile window, back to back over the whole run (default 30;
#              0 records no profile)
#   PERF_FREQ  CPU samples per second per thread (default 49)
#
# Needs sysstat (pidstat, iostat), procps (vmstat) and perf on Linux, and for perf
# kernel.perf_event_paranoid <= 1 (or root). Call stacks need a frame-pointer build:
#   RUSTFLAGS="-C force-frame-pointers=yes" cargo build --release --target-dir target-prof
set -u
if [ $# -lt 2 ]; then
  sed -n '2,/^set -u/p' "$0" | sed '$d; s/^# \{0,1\}//'
  exit 2
fi
out=$1
shift
mkdir -p "$out"
INTERVAL=${INTERVAL:-5} PERF_SECS=${PERF_SECS:-30} PERF_FREQ=${PERF_FREQ:-49}

for tool in pidstat vmstat iostat; do
  command -v "$tool" > /dev/null || echo "warning: $tool not found, not recorded" >&2
done
if [ "$PERF_SECS" -gt 0 ] && ! command -v perf > /dev/null; then
  echo "warning: perf not found, no CPU profile" >&2
  PERF_SECS=0
fi

mon=()
command -v vmstat > /dev/null && { vmstat -t -w "$INTERVAL" > "$out/vmstat.txt" & mon+=($!); }
command -v iostat > /dev/null && { iostat -x -t -m "$INTERVAL" > "$out/iostat.txt" & mon+=($!); }

if [ -x /usr/bin/time ]; then
  /usr/bin/time -v -o "$out/time.txt" "$@" > "$out/log" 2>&1 &
  waitpid=$!
  pid=""
  for _ in $(seq 100); do
    pid=$(pgrep -P "$waitpid" | head -1)
    [ -n "$pid" ] && break
    sleep 0.1
  done
else
  echo "warning: /usr/bin/time not found, no time.txt" >&2
  "$@" > "$out/log" 2>&1 &
  waitpid=$!
  pid=$waitpid
fi
{
  echo "pid $pid, started $(date -Is)"
  echo "$*"
} > "$out/info.txt"

command -v pidstat > /dev/null &&
  { pidstat -t -u -r -d -h -p "$pid" "$INTERVAL" > "$out/pidstat.txt" & mon+=($!); }

# Folds perf samples into "count thread;outer;...;inner" lines.
fold() {
  perf script -i "$1" -F comm,ip,sym 2> /dev/null | awk '
    function emit(  s, i) {
      if (comm == "") return
      s = comm
      for (i = n; i >= 1; i--) s = s ";" f[i]
      c[s]++
      comm = ""; n = 0
    }
    /^\t/ { sym = $2; for (i = 3; i <= NF; i++) sym = sym " " $i; f[++n] = sym; next }
    /^$/ { emit(); next }
    { emit(); comm = $1 }
    END { emit(); for (s in c) print c[s], s }' | sort -rn | gzip > "$2"
}

# CPU profile windows back to back until the process ends; each window is folded at low
# priority while the next one records, so the raw data never piles up.
if [ "$PERF_SECS" -gt 0 ]; then
  (
    n=0
    while kill -0 "$pid" 2> /dev/null; do
      start=$(date -Is)
      if ! perf record -q -F "$PERF_FREQ" -g -p "$pid" -o "$out/perf-$n.data" \
        -- sleep "$PERF_SECS" > "$out/perf-record.err" 2>&1 && kill -0 "$pid" 2> /dev/null; then
        echo "warning: perf record failed, see $out/perf-record.err" >&3
        break
      fi
      [ -s "$out/perf-$n.data" ] || break
      echo "$n $start" >> "$out/perf-times.txt"
      (nice -n 19 bash -c "$(declare -f fold); fold '$out/perf-$n.data' '$out/perf-$n.folded.gz'" &&
        rm -f "$out/perf-$n.data") &
      n=$((n + 1))
    done
    wait
  ) 3>&2 2> /dev/null &
  perfloop=$!
fi

wait "$waitpid"
status=$?
echo "exit $status, finished $(date -Is)" >> "$out/info.txt"
[ ${#mon[@]} -gt 0 ] && { kill "${mon[@]}"; wait "${mon[@]}"; } 2> /dev/null
[ -n "${perfloop:-}" ] && wait "$perfloop"
wait 2> /dev/null
[ -s "$out/perf-record.err" ] || rm -f "$out/perf-record.err"
exit $status

#!/bin/bash
# EC2 user data for a planet benchmark instance. ec2-bench.sh launches with it (adding the steps in
# front); it can also be given as is to aws ec2 run-instances --user-data file://...
# At first boot, as root: gets the scripts, runs setup.sh, builds planetore and fetches the inputs,
# then, by mode, waits for a login, or runs the benchmark or the smoke test and powers off.
# Everything goes to /var/log/planet-bench-init.log; its "planet-bench: ..." lines and the steps
# of the series also go to /var/log/planet-bench-progress.log. Both are copied to S3 after each
# phase and when it fails (with the command that failed); progress.log also every 30 s.
#
# Settings are instance tags (read from the instance metadata, so launch with
# --metadata-options HttpTokens=required,InstanceMetadataTags=enabled):
#   planet-bench-mode         prepare (default): get ready for planet runs and wait for a login;
#                             the log ends with "planet-bench: ready".
#                             bench: prepare, run the steps with series.sh, copy everything and
#                             power off (launch with --instance-initiated-shutdown-behavior
#                             terminate, as ec2-bench.sh does, and the instance goes away).
#                             smoke: prepare with a small PBF, run smoke.sh and power off.
#   planet-bench-s3           where results are copied (s3://bucket/prefix); none: not copied
#   planet-bench-dest         bench and smoke: where this instance's results go (ec2-bench.sh
#                             sets it); default <s3>/<mode>/<instance id>
#   planet-bench-ref          planetore ref built first (default main), given to the steps as
#                             $PLANETORE_COMMIT (its 12-digit commit)
#   planet-bench-scripts      branch or commit to take these scripts from (default
#                             bench/planet-scripts)
#   planet-bench-name         bench: the series name (default bench)
#   planet-bench-planet-date  the planet to fetch, e.g. 261214 (default the newest)
#   planet-bench-pbf          a PBF URL instead of the planet (smoke: default the repository's
#                             Sapporo fixture)
#   planet-bench-max-minutes  power off after this many minutes, whatever happens (default: bench
#                             480, smoke 60, prepare none)
# In bench mode, the steps (series.sh steps, one per line) are PB_STEPS_B64, base64, set by a line
# that ec2-bench.sh adds in front of this script.
set -euo pipefail
log=/var/log/planet-bench-init.log
progress=/var/log/planet-bench-progress.log
exec >>"$log" 2>&1
export HOME=/root

token=$(curl -fsS -X PUT http://169.254.169.254/latest/api/token \
    -H 'X-aws-ec2-metadata-token-ttl-seconds: 21600')
imds() {
    curl -fsS -H "X-aws-ec2-metadata-token: $token" "http://169.254.169.254/latest/meta-data/$1" \
        2>/dev/null || true
}
tag() {
    imds "tags/instance/$1"
}
mode=$(tag planet-bench-mode)
s3=$(tag planet-bench-s3)
dest=$(tag planet-bench-dest)
ref=$(tag planet-bench-ref)
scripts=$(tag planet-bench-scripts)
name=$(tag planet-bench-name)
planet_date=$(tag planet-bench-planet-date)
pbf=$(tag planet-bench-pbf)
max=$(tag planet-bench-max-minutes)
iid=$(imds instance-id)
mode=${mode:-prepare}
ref=${ref:-main}
scripts=${scripts:-bench/planet-scripts}
case $mode in
prepare) dest=$s3 ;;
bench) max=${max:-480} ;;
smoke) max=${max:-60} ;;
*) echo "planet-bench: unknown mode '$mode'"; exit 1 ;;
esac
if [ "$mode" != prepare ] && [ -z "$dest" ] && [ -n "$s3" ]; then
    dest=${s3%/}/$mode/$iid
fi
if [ -n "$max" ]; then
    # A timer of systemd itself (systemctl list-timers shows it)
    systemd-run --quiet --unit=planet-bench-time-limit --on-active="${max}min" /usr/bin/systemctl poweroff ||
        shutdown -h "+$max" "planet-bench: $max minutes are up"
fi

upload_log() {
    if [ -n "$dest" ]; then
        aws s3 cp --only-show-errors "$log" "${dest%/}/init.log" || true
        aws s3 cp --only-show-errors "$progress" "${dest%/}/progress.log" || true
    fi
}
note() {
    local line
    line="planet-bench: $* ($(date -u +%H:%M:%S) UTC)"
    echo "$line"
    echo "$line" >>"$progress"
}
phase() {
    note "$@"
    upload_log
}
# While the steps run, copy progress.log when it changes (and init.log every 5 minutes)
watcher=
watch_progress() {
    [ -n "$dest" ] || return 0
    (
        last=
        i=0
        while sleep 30; do
            i=$((i + 1))
            size=$(stat -c %s "$progress" 2>/dev/null || echo 0)
            if [ "$size" != "$last" ]; then
                aws s3 cp --only-show-errors "$progress" "${dest%/}/progress.log" || true
                last=$size
            fi
            if [ $((i % 10)) = 0 ]; then
                aws s3 cp --only-show-errors "$log" "${dest%/}/init.log" || true
            fi
        done
    ) &
    watcher=$!
}
# The series' "step i/n" lines, for progress.log
progress_lines() {
    grep --line-buffered -E '^\[[0-9:]+\] (step [0-9]+/[0-9]+: |series )' >>"$progress" || true
}

failed_cmd=
trap 'failed_cmd="line $LINENO: $BASH_COMMAND"' ERR
finish() {
    local rc=$?
    if [ -n "$watcher" ]; then
        kill "$watcher" 2>/dev/null || true
    fi
    if [ $rc != 0 ]; then
        note "failed (exit $rc) at ${failed_cmd:-?}"
    fi
    if [ "$mode" != prepare ]; then
        note "powering off"
        upload_log
        shutdown -h now || true
    else
        upload_log
    fi
}
trap finish EXIT
# Stopped by the time limit (the shutdown stops this service): say so and copy the logs
trap 'failed_cmd="stopped by SIGTERM (the time limit, or a shutdown)"; exit 143' TERM

phase "starting ($mode, instance $iid, scripts $scripts, ref $ref${max:+, power off after $max min})"
B=/opt/planet-bench
mkdir -p "$B"
if [[ $scripts =~ ^[0-9a-f]{40}$ ]]; then
    tarball=https://github.com/Kartore/planetore/archive/$scripts.tar.gz
else
    tarball=https://github.com/Kartore/planetore/archive/refs/heads/$scripts.tar.gz
fi
curl -fsSL "$tarball" | tar -xz -C "$B" --strip-components=3 --wildcards '*/scripts/bench/*'

steps_file=
if [ "$mode" = bench ]; then
    [ -n "${PB_STEPS_B64:-}" ] || { note "bench mode needs the steps (PB_STEPS_B64)"; exit 1; }
    steps_file=/opt/planet-bench-steps.txt
    base64 -d <<<"$PB_STEPS_B64" >"$steps_file"
fi
# A service gets a soft limit of 1024 open files; a login shell more
ulimit -n "$(ulimit -Hn)"

phase "setup"
"$B/setup.sh" ${dest:+--s3 "$dest"}
phase "building $ref"
bin=$("$B/build.sh" "$ref")
commit=$(basename "$bin" | sed -E 's/^planetore-([0-9a-f]{12}).*/\1/')
export PLANETORE_COMMIT=$commit
if [ -n "$planet_date" ]; then
    export PLANET_DATE=$planet_date
fi
if [ "$mode" = smoke ] && [ -z "$pbf" ]; then
    pbf=/mnt/bench/src/$commit/tests/fixtures/sapporo.osm.pbf
fi
if [ -n "$pbf" ]; then
    phase "fetching the inputs (PBF: $pbf)"
    "$B/fetch.sh" --pbf "$pbf" "$bin"
else
    phase "fetching the inputs (planet${planet_date:+ $planet_date})"
    "$B/fetch.sh" "$bin"
fi

case $mode in
prepare)
    phase "ready"
    ;;
smoke)
    phase "smoke test"
    watch_progress
    "$B/smoke.sh" "$ref" 2>&1 | tee >(progress_lines)
    phase "smoke test passed"
    ;;
bench)
    # Recorded with the commit in place of the variable
    sed -i -e "s/\${PLANETORE_COMMIT}/$commit/g" -e "s/\$PLANETORE_COMMIT\b/$commit/g" "$steps_file"
    phase "benchmark: $(grep -cvE '^[[:space:]]*(#|$)' "$steps_file") steps, planetore $commit"
    watch_progress
    set +e
    "$B/series.sh" "${name:-bench}" -f "$steps_file" 2>&1 | tee >(progress_lines)
    rc=${PIPESTATUS[0]}
    set -e
    sleep 1
    if [ "$rc" = 0 ]; then
        phase "benchmark done: every step succeeded"
    else
        phase "benchmark done: some steps failed (series.sh exit $rc, see its status.md)"
    fi
    ;;
esac

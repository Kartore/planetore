#!/bin/bash
# EC2 user data for a planet benchmark instance (aws ec2 run-instances --user-data file://...).
# At first boot, as root: gets the scripts, runs setup.sh, builds planetore and fetches the inputs,
# so that only the runs are left after logging in. Progress and errors go to
# /var/log/planet-bench-init.log (copied to S3 after each phase, and when it fails, with the
# command that failed), which ends with "planet-bench: ready" when everything is there.
#
# Settings are instance tags (read from the instance metadata, so launch with
# --metadata-options HttpTokens=required,InstanceMetadataTags=enabled):
#   planet-bench-s3           where results are copied (s3://bucket/prefix); none: not copied
#   planet-bench-ref          planetore ref built first (default main)
#   planet-bench-scripts      branch to take these scripts from (default bench/planet-scripts)
#   planet-bench-mode         prepare (default): get ready for planet runs and wait for a login.
#                             smoke: prepare with a small PBF instead of the planet, run smoke.sh,
#                             copy everything to <s3>/smoke/<instance id>/ and power off (launch it
#                             with --instance-initiated-shutdown-behavior terminate; ec2-smoke.sh does)
#   planet-bench-pbf          smoke: the PBF, a URL or a file (default the repository's Sapporo fixture)
#   planet-bench-max-minutes  power off after this many minutes, whatever happens (smoke: default 60)
set -euo pipefail
log=/var/log/planet-bench-init.log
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
s3=$(tag planet-bench-s3)
ref=$(tag planet-bench-ref)
branch=$(tag planet-bench-scripts)
mode=$(tag planet-bench-mode)
pbf=$(tag planet-bench-pbf)
max=$(tag planet-bench-max-minutes)
iid=$(imds instance-id)
mode=${mode:-prepare}
case $mode in prepare | smoke) ;; *) echo "planet-bench: unknown mode '$mode'"; exit 1 ;; esac

dest=$s3
if [ "$mode" = smoke ]; then
    max=${max:-60}
    [ -n "$s3" ] && dest=${s3%/}/smoke/$iid
fi
if [ -n "$max" ]; then
    shutdown -h "+$max" "planet-bench: $max minutes are up"
fi

upload_log() {
    if [ -n "$dest" ]; then
        aws s3 cp --only-show-errors "$log" "${dest%/}/init.log" || true
    fi
}
phase() {
    echo "planet-bench: $* ($(date -u +%H:%M:%S) UTC)"
    upload_log
}
failed_cmd=
trap 'failed_cmd="line $LINENO: $BASH_COMMAND"' ERR
finish() {
    local rc=$?
    if [ $rc != 0 ]; then
        echo "planet-bench: failed (exit $rc) at ${failed_cmd:-?}"
    fi
    upload_log
    if [ "$mode" = smoke ]; then
        echo "planet-bench: powering off"
        upload_log
        shutdown -h now
    fi
}
trap finish EXIT

phase "starting ($mode, instance $iid, scripts ${branch:-bench/planet-scripts}, ref ${ref:-main}${max:+, power off after $max min})"
B=/opt/planet-bench
mkdir -p "$B"
curl -fsSL "https://github.com/Kartore/planetore/archive/refs/heads/${branch:-bench/planet-scripts}.tar.gz" |
    tar -xz -C "$B" --strip-components=3 --wildcards '*/scripts/bench/*'
phase "setup"
"$B/setup.sh" ${dest:+--s3 "$dest"}
phase "building ${ref:-main}"
bin=$("$B/build.sh" "${ref:-main}")
if [ "$mode" = smoke ]; then
    if [ -z "$pbf" ]; then
        short=$(basename "$bin" | sed -E 's/^planetore-([0-9a-f]{12}).*/\1/')
        pbf=/mnt/bench/src/$short/tests/fixtures/sapporo.osm.pbf
    fi
    phase "fetching the inputs (PBF: $pbf)"
    "$B/fetch.sh" --pbf "$pbf" "$bin"
    phase "smoke test"
    "$B/smoke.sh" "${ref:-main}"
    phase "smoke test passed"
else
    phase "fetching the inputs"
    "$B/fetch.sh" "$bin"
    phase "ready"
fi

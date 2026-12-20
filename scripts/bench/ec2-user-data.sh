#!/bin/bash
# EC2 user data for a planet benchmark instance (aws ec2 run-instances --user-data file://...).
# At first boot, as root: gets the scripts, runs setup.sh, builds planetore and fetches the inputs,
# so that only the runs are left after logging in. Progress and errors:
# /var/log/planet-bench-init.log, which ends with "planet-bench: ready" when everything is there.
#
# Settings are instance tags (read from the instance metadata, so launch with
# --metadata-options HttpTokens=required,InstanceMetadataTags=enabled):
#   planet-bench-s3       where results are copied (s3://bucket/prefix); none: not copied
#   planet-bench-ref      planetore ref built first (default main)
#   planet-bench-scripts  branch to take these scripts from (default bench/planet-scripts)
set -euo pipefail
exec >>/var/log/planet-bench-init.log 2>&1
export HOME=/root

token=$(curl -fsS -X PUT http://169.254.169.254/latest/api/token \
    -H 'X-aws-ec2-metadata-token-ttl-seconds: 300')
tag() {
    curl -fsS -H "X-aws-ec2-metadata-token: $token" \
        "http://169.254.169.254/latest/meta-data/tags/instance/$1" 2>/dev/null || true
}
s3=$(tag planet-bench-s3)
ref=$(tag planet-bench-ref)
branch=$(tag planet-bench-scripts)

B=/opt/planet-bench
mkdir -p "$B"
curl -fsSL "https://github.com/Kartore/planetore/archive/refs/heads/${branch:-bench/planet-scripts}.tar.gz" |
    tar -xz -C "$B" --strip-components=3 --wildcards '*/scripts/bench/*'
"$B/setup.sh" ${s3:+--s3 "$s3"}
"$B/build.sh" "${ref:-main}"
"$B/fetch.sh"
echo "planet-bench: ready"

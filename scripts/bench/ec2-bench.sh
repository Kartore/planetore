#!/usr/bin/env bash
# From a laptop: runs the planet benchmark on an instance that exists only for it. The instance
# (ec2-user-data.sh in bench mode) prepares itself (setup, build, the planet and the other inputs),
# runs the steps one after another with series.sh, copies everything to S3 and powers off, which
# terminates it. This script follows its progress, then downloads the record and prints how each
# step went.
#
#   ec2-bench.sh --s3 s3://BUCKET/PREFIX --profile INSTANCE_PROFILE [options] [-- 'STEP'...]
#   ec2-bench.sh --follow INSTANCE_ID     follow a launched one again (after Ctrl-C), then download
#   ec2-bench.sh --follow s3://...        only download and print a record
#
# A step is a series.sh step, run in the scripts' directory on the instance; $PLANETORE_COMMIT is
# the commit built from --ref (the record shows the commit). The default steps:
#   planetiler.sh base1
#   planetore.sh $PLANETORE_COMMIT base1
#   planetore.sh $PLANETORE_COMMIT base2
#   planetiler.sh base2
#
#   --s3 URL            results go to URL/ec2/<UTC time>_<name>/ (the instance profile must be
#                       allowed s3:PutObject there)
#   --profile NAME      instance profile (AmazonSSMManagedInstanceCore and S3 PutObject)
#   -f FILE             the steps from a file (one per line; # starts a comment)
#   --ref REF           planetore branch, tag or commit built first (default main)
#   --name NAME         name of this benchmark, in the S3 path and the series (default bench)
#   --type TYPE         instance type with instance store NVMe (default r8gd.16xlarge)
#   --planet-date DATE  the planet of that date, e.g. 261214 (default the newest)
#   --pbf URL           a PBF instead of the planet
#   --max-hours H       after H hours the running step is stopped (recorded as interrupted, the
#                       rest skipped) and the instance powers off; 10 minutes later it powers off
#                       whatever happens (default 6)
#   --spot              a Spot instance: tried in the zones from the cheapest Spot price, skipping
#                       those with no capacity or no saving. An interruption notice stops the
#                       running step like the time limit; the finished steps stay in the record
#   --smoke             the smoke test instead: smoke.sh on a small PBF (default c8gd.4xlarge,
#                       0.75 hours), to try the scripts before a benchmark
#   --scripts BRANCH    branch the instance takes these scripts from (default bench/planet-scripts;
#                       it must be pushed)
#   --user-data FILE    this ec2-user-data.sh instead of the pushed one (to try a change to it)
#   --region REGION     default us-east-1
#   --out DIR           where to download the record (default ./bench-results/<UTC time>_<name>)
#   --dry-run           only check that the launch would be allowed
#
# Ctrl-C stops following, not the instance. Exits 0 when every step succeeded (or the smoke test
# passed). Needs the AWS CLI with credentials that may run instances and read the bucket, git
# and python3.
set -euo pipefail

repo_url=https://github.com/Kartore/planetore
s3=
profile=
steps_file=
ref=main
name=
type=
planet_date=
pbf=
max_minutes=
smoke=0
branch=bench/planet-scripts
user_data=
region=us-east-1
out=
dry_run=0
spot=0
follow=
steps=()
while [ $# -gt 0 ]; do
    case $1 in
    --s3) s3=$2; shift 2 ;;
    --profile) profile=$2; shift 2 ;;
    -f) steps_file=$2; shift 2 ;;
    --ref) ref=$2; shift 2 ;;
    --name) name=$2; shift 2 ;;
    --type) type=$2; shift 2 ;;
    --planet-date) planet_date=$2; shift 2 ;;
    --pbf) pbf=$2; shift 2 ;;
    --max-hours) max_minutes=$(awk -v h="$2" 'BEGIN { printf "%d", h * 60 }'); shift 2 ;;
    --max-minutes) max_minutes=$2; shift 2 ;;
    --smoke) smoke=1; shift ;;
    --scripts) branch=$2; shift 2 ;;
    --user-data) user_data=$2; shift 2 ;;
    --region) region=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --dry-run) dry_run=1; shift ;;
    --spot) spot=1; shift ;;
    --follow) follow=$2; shift 2 ;;
    --) shift; steps=("$@"); break ;;
    -h | --help) sed -n "2,$(($(grep -n '^set -euo' "$0" | cut -d: -f1) - 1))p" "$0"; exit 0 ;;
    *) echo "unknown option: $1 (--help)" >&2; exit 2 ;;
    esac
done
say() { echo "[$(date +%H:%M:%S)] $*" >&2; }
die() { echo "error: $*" >&2; exit 1; }

# --- following an instance and reporting its record ---------------------------------------------

# describe INSTANCE_ID: "state launch_epoch dest mode max_minutes lifecycle zone state_reason"
# (- for a missing value)
describe() {
    aws ec2 describe-instances --region "$region" --instance-ids "$1" --output json 2>/dev/null |
        python3 -c '
import datetime, json, sys
i = json.load(sys.stdin)["Reservations"][0]["Instances"][0]
t = {x["Key"]: x["Value"] for x in i.get("Tags", [])}
launch = datetime.datetime.fromisoformat(i["LaunchTime"].replace("Z", "+00:00")).timestamp()
print(i["State"]["Name"], int(launch), *[t.get(k) or "-" for k in
      ("planet-bench-dest", "planet-bench-mode", "planet-bench-max-minutes")],
      i.get("InstanceLifecycle") or "on-demand", i.get("Placement", {}).get("AvailabilityZone") or "-",
      (i.get("StateReason") or {}).get("Code") or "-")'
}

report() { # report DIR: prints the record's result; returns 0 when everything succeeded
    local dir=$1 status
    if [ -f "$dir/result.json" ]; then
        cat "$dir/result.md"
        python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1]))["ok"] else 1)' \
            "$dir/result.json"
        return
    fi
    status=$(find "$dir/series" -name status.json 2>/dev/null | sort | tail -1)
    if [ -z "$status" ]; then
        echo "no series record: the instance stopped before the steps. End of its progress log:" >&2
        tail -15 "$dir/progress.log" 2>/dev/null >&2 || echo "(no log in the record)" >&2
        return 1
    fi
    echo
    cat "$(dirname "$status")/status.md"
    echo
    if [ -f "$(dirname "$status")/report.html" ]; then
        echo "report: $(dirname "$status")/report.html (tables: summary.md next to it)"
    fi
    python3 -c '
import json, shlex, sys
s = json.load(open(sys.argv[1]))["steps"]
again = [x["command"] for x in s if x["result"] != "ok"]
if again:
    print("steps that did not succeed, to run them again: -- " + " ".join(shlex.quote(c) for c in again))
sys.exit(0 if s and not again else 1)' "$status"
}

follow_instance() { # follow_instance INSTANCE_ID [DEST MODE MAX]
    local iid=$1 info state launch dest mode max lifecycle zone why shown=0 n last_state='' fails=0
    local deadline tmp
    info=$(describe "$iid") || die "no instance $iid in $region (terminated over an hour ago? then download the record with --follow s3://...)"
    read -r state launch dest mode max lifecycle zone why <<<"$info"
    [ "$dest" != - ] || die "$iid has no planet-bench-dest tag: not launched by ec2-bench.sh"
    [ "$max" != - ] || max=480
    # The instance powers off by itself 10 minutes after max at the latest
    deadline=$((launch + (max + 20) * 60))
    out=${out:-./bench-results/$(basename "$dest")}
    tmp=$(mktemp "${TMPDIR:-/tmp}/planet-bench-progress.XXXXXX")
    trap 'rm -f "$tmp"; echo >&2; say "stopped following; $iid goes on and powers off when done. Follow again: $0 --follow $iid${region:+ --region $region}; stop it: aws ec2 terminate-instances --region $region --instance-ids $iid"; exit 130' INT
    say "following $iid ($mode, $lifecycle in $zone; record: $dest/); Ctrl-C stops following, not the instance"
    while :; do
        if info=$(describe "$iid"); then
            fails=0
            read -r state _ _ _ _ _ _ why <<<"$info"
        else
            fails=$((fails + 1))
            if [ $((fails % 10)) = 3 ]; then
                say "the AWS CLI keeps failing (expired credentials? aws sso login); still following"
            fi
        fi
        if [ "$state" != "$last_state" ]; then
            say "instance $state"
            last_state=$state
        fi
        if aws s3 cp --only-show-errors "$dest/progress.log" "$tmp" 2>/dev/null; then
            n=$(wc -l <"$tmp" | tr -d ' ')
            if [ "$n" -gt "$shown" ]; then
                tail -n +"$((shown + 1))" "$tmp" | sed 's/^planet-bench: //' >&2
                shown=$n
            fi
        fi
        case $state in terminated | stopped) break ;; esac
        if [ "$(date +%s)" -gt "$deadline" ]; then
            say "still $state $((max + 20)) minutes after the launch: terminating it"
            aws ec2 terminate-instances --region "$region" --instance-ids "$iid" >/dev/null || true
            break
        fi
        sleep 30
    done
    rm -f "$tmp"
    trap - INT
    if [ "$why" = Server.SpotInstanceTermination ]; then
        say "interrupted by Spot: the steps finished before are in the record"
    fi
    download "$dest"
}

download() {
    local dest=$1
    out=${out:-./bench-results/$(basename "$dest")}
    say "downloading $dest/ to $out/"
    mkdir -p "$out"
    aws s3 cp --recursive --only-show-errors "$dest/" "$out/" || say "the download failed"
    report "$out"
}

if [ -n "$follow" ]; then
    case $follow in
    s3://*) download "${follow%/}" ;;
    i-*) follow_instance "$follow" ;;
    *) die "--follow takes an instance id or an s3:// record" ;;
    esac
    exit
fi

# --- launching -----------------------------------------------------------------------------------

case $s3 in s3://*) ;; *) echo "--s3 s3://BUCKET/PREFIX is required (--help)" >&2; exit 2 ;; esac
[ -n "$profile" ] || { echo "--profile INSTANCE_PROFILE is required (--help)" >&2; exit 2; }
if [ $smoke = 1 ]; then
    mode=smoke
    name=${name:-smoke}
    type=${type:-c8gd.4xlarge}
    max_minutes=${max_minutes:-45}
    [ ${#steps[@]} = 0 ] && [ -z "$steps_file" ] || die "--smoke runs smoke.sh, not steps"
else
    mode=bench
    name=${name:-bench}
    type=${type:-r8gd.16xlarge}
    max_minutes=${max_minutes:-360}
fi
[[ $name =~ ^[A-Za-z0-9._-]+$ ]] || die "--name: letters, digits, . _ -"
[ "$max_minutes" -gt 0 ] 2>/dev/null || die "--max-hours: a positive number"

if [ $mode = bench ]; then
    if [ -n "$steps_file" ]; then
        [ -f "$steps_file" ] || die "no steps file: $steps_file"
        [ ${#steps[@]} = 0 ] || die "steps from -f or after --, not both"
        steps_text=$(cat "$steps_file")
    else
        if [ ${#steps[@]} = 0 ]; then
            # shellcheck disable=SC2016 # expanded on the instance
            steps=('planetiler.sh base1' 'planetore.sh $PLANETORE_COMMIT base1'
                'planetore.sh $PLANETORE_COMMIT base2' 'planetiler.sh base2')
        fi
        for s in "${steps[@]}"; do
            case $s in *$'\n'*) die "a step must be one line: $s" ;; esac
        done
        steps_text=$(printf '%s\n' "${steps[@]}")
    fi
    grep -qvE '^[[:space:]]*(#|$)' <<<"$steps_text" || die "no steps"
fi

# The scripts and planetore at the commits GitHub has now
scripts=$(git ls-remote "$repo_url.git" "refs/heads/$branch" | cut -f1)
[ -n "$scripts" ] || die "branch $branch is not on GitHub: push it first"
say "scripts: $branch at ${scripts:0:12}"
here=$(cd "$(dirname "$0")" && pwd)
if local_head=$(git -C "$here" rev-parse HEAD 2>/dev/null) && [ "$local_head" != "$scripts" ]; then
    say "note: the checkout here is at ${local_head:0:12}; the instance uses ${scripts:0:12}"
fi
ref_sha=$(git ls-remote "$repo_url.git" "refs/heads/$ref" "refs/tags/$ref^{}" "refs/tags/$ref" |
    sort -k2 -r | head -1 | cut -f1)
if [ -z "$ref_sha" ]; then
    [[ $ref =~ ^[0-9a-f]{7,40}$ ]] || die "planetore ref $ref is not on GitHub"
    ref_sha=$ref
fi
say "planetore: $ref at ${ref_sha:0:12}"

# The user data: the pushed ec2-user-data.sh (or --user-data), with the steps in front
ud=$(mktemp "${TMPDIR:-/tmp}/planet-bench-user-data.XXXXXX")
trap 'rm -f "$ud"' EXIT
if [ -n "$user_data" ]; then
    src=$(cat "$user_data")
else
    src=$(curl -fsSL "https://raw.githubusercontent.com/Kartore/planetore/$scripts/scripts/bench/ec2-user-data.sh") ||
        die "could not get ec2-user-data.sh of ${scripts:0:12} from GitHub"
fi
{
    echo '#!/bin/bash'
    if [ $mode = bench ]; then
        echo "PB_STEPS_B64=$(printf '%s\n' "$steps_text" | base64 | tr -d '\n')"
    fi
    sed 1d <<<"$src"
} >"$ud"
[ "$(wc -c <"$ud")" -le 16384 ] || die "the user data is over 16 KB: fewer or shorter steps"

arch=$(aws ec2 describe-instance-types --region "$region" --instance-types "$type" \
    --query 'InstanceTypes[0].ProcessorInfo.SupportedArchitectures[0]' --output text) ||
    die "no instance type $type in $region"
case $arch in arm64 | x86_64) ;; *) die "unknown instance type $type" ;; esac

id=$(date -u +%Y%m%dT%H%M%SZ)_$name
dest=${s3%/}/ec2/$id
tags="{Key=Name,Value=planet-bench-$name},{Key=planet-bench-mode,Value=$mode}"
tags="$tags,{Key=planet-bench-s3,Value=${s3%/}},{Key=planet-bench-dest,Value=$dest}"
tags="$tags,{Key=planet-bench-ref,Value=$ref_sha},{Key=planet-bench-scripts,Value=$scripts}"
tags="$tags,{Key=planet-bench-name,Value=$name},{Key=planet-bench-max-minutes,Value=$max_minutes}"
[ -n "$planet_date" ] && tags="$tags,{Key=planet-bench-planet-date,Value=$planet_date}"
[ -n "$pbf" ] && tags="$tags,{Key=planet-bench-pbf,Value=$pbf}"

# The on-demand price, when the pricing API answers
price=$(
    loc=$(aws ssm get-parameter --region "$region" --output text --query Parameter.Value \
        --name "/aws/service/global-infrastructure/regions/$region/longName" 2>/dev/null) &&
        aws pricing get-products --region us-east-1 --service-code AmazonEC2 --output text \
            --query 'PriceList[0]' --filters "Type=TERM_MATCH,Field=instanceType,Value=$type" \
            "Type=TERM_MATCH,Field=location,Value=$loc" Type=TERM_MATCH,Field=operatingSystem,Value=Linux \
            Type=TERM_MATCH,Field=tenancy,Value=Shared Type=TERM_MATCH,Field=preInstalledSw,Value=NA \
            Type=TERM_MATCH,Field=capacitystatus,Value=Used 2>/dev/null |
        python3 -c '
import json, sys
d = json.loads(sys.stdin.read())
od = next(iter(d["terms"]["OnDemand"].values()))
print(next(iter(od["priceDimensions"].values()))["pricePerUnit"]["USD"])' 2>/dev/null
) || price=
hours() { awk -v p="$1" -v m="$((max_minutes + 10))" 'BEGIN { printf "%.2f", p * m / 60 }'; }
# spot_zones: "zone subnet price" for the zones that have the type and a default subnet, by Spot
# price now, cheapest first
spot_zones() {
    local offered subnets prices
    offered=$(aws ec2 describe-instance-type-offerings --region "$region" --output json \
        --location-type availability-zone --filters "Name=instance-type,Values=$type" \
        --query 'InstanceTypeOfferings[].Location') &&
        subnets=$(aws ec2 describe-subnets --region "$region" --output json \
            --filters Name=default-for-az,Values=true --query 'Subnets[].[AvailabilityZone,SubnetId]') &&
        prices=$(aws ec2 describe-spot-price-history --region "$region" --output json \
            --instance-types "$type" --product-descriptions Linux/UNIX \
            --start-time "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
            --query 'SpotPriceHistory[].[AvailabilityZone,SpotPrice,Timestamp]') || return 1
    python3 -c '
import json, sys
offered, subnets = set(json.loads(sys.argv[1])), dict(json.loads(sys.argv[2]))
now = {}
for zone, price, t in json.loads(sys.argv[3]):
    if zone not in now or t > now[zone][1]:
        now[zone] = (float(price), t)
for zone, (price, _) in sorted(now.items(), key=lambda x: x[1][0]):
    if zone in offered and zone in subnets:
        print(zone, subnets[zone], f"{price:.4f}")' "$offered" "$subnets" "$prices"
}
cost="$type ($arch), stopped after $max_minutes minutes, powered off 10 minutes later at the latest"
if [ $spot = 1 ]; then
    lines=$(spot_zones) || die "could not get the Spot prices of $type in $region"
    zones=()
    while read -r z sub p; do
        [ -n "$z" ] || continue
        # (Spot at the on-demand price means little capacity there)
        if [ -n "$price" ] && awk -v a="$p" -v b="$price" 'BEGIN { exit !(a >= 0.98 * b) }'; then
            say "Spot in $z: \$$(printf '%.2f' "$p")/h, no cheaper than on demand: skipped"
            continue
        fi
        zones+=("$z $sub $p")
    done <<<"$lines"
    [ ${#zones[@]} -gt 0 ] || die "no zone of $region has $type cheaper on Spot than on demand: launch without --spot"
    read -r z _ p <<<"${zones[0]}"
    cost="$cost; Spot \$$(printf '%.2f' "$p")/h now in $z"
    if [ -n "$price" ]; then
        cost="$cost (on demand \$$(printf '%.2f' "$price")/h): about \$$(hours "$p") at this price, at most \$$(hours "$price") (Spot never charges more than on demand)"
    fi
    say "$cost"
    say "zones to try, in order: $(for zl in "${zones[@]}"; do read -r z _ p <<<"$zl"; printf '%s ($%.2f)  ' "$z" "$p"; done)"
else
    if [ -n "$price" ]; then
        cost="$cost; \$$(printf '%.2f' "$price")/h on demand, at most \$$(hours "$price")"
    fi
    say "$cost"
fi
if [ $mode = bench ]; then
    say "steps:"
    grep -vE '^[[:space:]]*(#|$)' <<<"$steps_text" | sed 's/^/    /' >&2
fi

launch() {
    aws ec2 run-instances "$@" --region "$region" --instance-type "$type" \
        --image-id "resolve:ssm:/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-$arch" \
        --iam-instance-profile "Name=$profile" \
        --block-device-mappings 'DeviceName=/dev/xvda,Ebs={VolumeSize=30,VolumeType=gp3,DeleteOnTermination=true}' \
        --metadata-options HttpTokens=required,InstanceMetadataTags=enabled \
        --instance-initiated-shutdown-behavior terminate \
        --user-data "file://$ud" \
        --tag-specifications "ResourceType=instance,Tags=[$tags]"
}
spot_options='MarketType=spot,SpotOptions={SpotInstanceType=one-time,InstanceInterruptionBehavior=terminate}'
z=
if [ $dry_run = 1 ]; then
    # A dry run that would succeed fails with DryRunOperation (capacity is not checked)
    if [ $spot = 1 ]; then
        read -r z sub _ <<<"${zones[0]}"
        set -- --subnet-id "$sub" --instance-market-options "$spot_options"
    fi
    if err=$(launch "$@" --dry-run 2>&1) || [[ $err == *DryRunOperation* ]]; then
        say "dry run: the launch would succeed (profile $profile, record to $dest/${z:+, Spot in $z})"
        exit 0
    fi
    echo "$err" >&2
    exit 1
fi
if [ $spot = 1 ]; then
    iid=
    errf=$(mktemp "${TMPDIR:-/tmp}/planet-bench-launch.XXXXXX")
    trap 'rm -f "$ud" "$errf"' EXIT
    for zl in "${zones[@]}"; do
        read -r z sub p <<<"$zl"
        if iid=$(launch --subnet-id "$sub" --instance-market-options "$spot_options" \
            --query 'Instances[0].InstanceId' --output text 2>"$errf"); then
            say "launched $iid, Spot in $z (\$$(printf '%.2f' "$p")/h now); record: $dest/"
            break
        fi
        iid=
        if grep -qE 'InsufficientInstanceCapacity|InsufficientCapacity|capacity-not-available|SpotMaxPriceTooLow|Unsupported' "$errf"; then
            say "no Spot capacity in $z ($(grep -oE '\([A-Za-z]+\)' "$errf" | head -1 | tr -d '()')): trying the next zone"
            continue
        fi
        cat "$errf" >&2
        exit 1
    done
    [ -n "$iid" ] || die "no zone had Spot capacity for $type: try again later, or launch without --spot"
else
    iid=$(launch --query 'Instances[0].InstanceId' --output text)
    say "launched $iid; record: $dest/"
fi
follow_instance "$iid"

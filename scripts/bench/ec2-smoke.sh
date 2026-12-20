#!/usr/bin/env bash
# From a laptop: launches a small instance that prepares itself like a planet benchmark instance
# (ec2-user-data.sh in smoke mode), runs smoke.sh on a small PBF, copies everything to S3 and
# terminates itself; waits for it, then downloads and prints the result.
#
#   ec2-smoke.sh --s3 s3://BUCKET/PREFIX --profile INSTANCE_PROFILE [options]
#
#   --s3 URL             results go to URL/smoke/<instance id>/ (the instance profile must be
#                        allowed s3:PutObject there)
#   --profile NAME       instance profile (AmazonSSMManagedInstanceCore and S3 PutObject)
#   --type TYPE          instance type with instance store NVMe (default c8gd.4xlarge)
#   --ref REF            planetore ref to build (default main)
#   --scripts BRANCH     branch the instance takes these scripts from (default
#                        bench/planet-scripts; it must be pushed)
#   --pbf URL            PBF to use (default the repository's Sapporo fixture)
#   --max-minutes N      the instance powers off after N minutes whatever happens (default 45)
#   --region REGION      default us-east-1
#   --out DIR            where to download the result (default ./smoke-<instance id>)
#   --dry-run            only check that the launch would be allowed (run-instances --dry-run)
#
# Ctrl-C terminates the instance. Exits 0 when the smoke test passed. Needs the AWS CLI with
# credentials that may run and terminate instances and read the bucket.
set -euo pipefail

s3=
profile=
type=c8gd.4xlarge
ref=main
branch=bench/planet-scripts
pbf=
max=45
region=us-east-1
out=
dry_run=
while [ $# -gt 0 ]; do
    case $1 in
    --s3) s3=$2; shift 2 ;;
    --profile) profile=$2; shift 2 ;;
    --type) type=$2; shift 2 ;;
    --ref) ref=$2; shift 2 ;;
    --scripts) branch=$2; shift 2 ;;
    --pbf) pbf=$2; shift 2 ;;
    --max-minutes) max=$2; shift 2 ;;
    --region) region=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --dry-run) dry_run=--dry-run; shift ;;
    -h | --help) sed -n '2,25p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done
case $s3 in s3://*) ;; *) echo "--s3 s3://BUCKET/PREFIX is required" >&2; exit 2 ;; esac
[ -n "$profile" ] || { echo "--profile INSTANCE_PROFILE is required" >&2; exit 2; }
say() { echo "[$(date +%H:%M:%S)] $*" >&2; }
here=$(cd "$(dirname "$0")" && pwd)

remote=$(git ls-remote https://github.com/Kartore/planetore.git "refs/heads/$branch" | cut -c1-12)
[ -n "$remote" ] || { echo "branch $branch is not on GitHub: push it first" >&2; exit 1; }
say "scripts: $branch at $remote (GitHub)"
if local_head=$(git -C "$here" rev-parse --short=12 HEAD 2>/dev/null) && [ "$local_head" != "$remote" ]; then
    say "note: this checkout is at $local_head; the instance uses $remote"
fi

arch=$(aws ec2 describe-instance-types --region "$region" --instance-types "$type" \
    --query 'InstanceTypes[0].ProcessorInfo.SupportedArchitectures[0]' --output text)
case $arch in arm64) ami_arch=arm64 ;; x86_64) ami_arch=x86_64 ;; *) echo "unknown type $type" >&2; exit 1 ;; esac

tags="{Key=Name,Value=planet-bench-smoke},{Key=planet-bench-mode,Value=smoke}"
tags="$tags,{Key=planet-bench-s3,Value=${s3%/}},{Key=planet-bench-ref,Value=$ref}"
tags="$tags,{Key=planet-bench-scripts,Value=$branch},{Key=planet-bench-max-minutes,Value=$max}"
[ -n "$pbf" ] && tags="$tags,{Key=planet-bench-pbf,Value=$pbf}"

if [ -n "$dry_run" ]; then
    # A dry run that would succeed fails with DryRunOperation
    if err=$(aws ec2 run-instances $dry_run --region "$region" --instance-type "$type" \
        --image-id "resolve:ssm:/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-$ami_arch" \
        --iam-instance-profile "Name=$profile" --instance-initiated-shutdown-behavior terminate \
        --metadata-options HttpTokens=required,InstanceMetadataTags=enabled \
        --user-data "file://$here/ec2-user-data.sh" \
        --tag-specifications "ResourceType=instance,Tags=[$tags]" 2>&1) ||
        [[ $err == *DryRunOperation* ]]; then
        say "dry run: the launch would succeed ($type, $arch, profile $profile, results to ${s3%/}/smoke/<instance id>/)"
        exit 0
    fi
    echo "$err" >&2
    exit 1
fi

iid=$(aws ec2 run-instances --region "$region" --instance-type "$type" \
    --image-id "resolve:ssm:/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-$ami_arch" \
    --iam-instance-profile "Name=$profile" \
    --block-device-mappings 'DeviceName=/dev/xvda,Ebs={VolumeSize=30,VolumeType=gp3,DeleteOnTermination=true}' \
    --metadata-options HttpTokens=required,InstanceMetadataTags=enabled \
    --instance-initiated-shutdown-behavior terminate \
    --user-data "file://$here/ec2-user-data.sh" \
    --tag-specifications "ResourceType=instance,Tags=[$tags]" \
    --query 'Instances[0].InstanceId' --output text)
dest=${s3%/}/smoke/$iid
out=${out:-./smoke-$iid}
say "launched $iid ($type, $arch); it powers off within $max minutes; results: $dest/"

terminate() {
    say "terminating $iid"
    aws ec2 terminate-instances --region "$region" --instance-ids "$iid" >/dev/null || true
    exit 130
}
trap terminate INT

last=
deadline=$(($(date +%s) + (max + 10) * 60))
while :; do
    state=$(aws ec2 describe-instances --region "$region" --instance-ids "$iid" \
        --query 'Reservations[0].Instances[0].State.Name' --output text 2>/dev/null || echo unknown)
    line=$(aws s3 cp --only-show-errors "$dest/init.log" - 2>/dev/null | grep '^planet-bench: ' | tail -1 || true)
    if [ -n "$line" ] && [ "$line" != "$last" ]; then
        say "${line#planet-bench: }"
        last=$line
    fi
    case $state in terminated | stopped) break ;; esac
    if [ "$(date +%s)" -gt "$deadline" ]; then
        say "still $state after $((max + 10)) minutes"
        aws ec2 terminate-instances --region "$region" --instance-ids "$iid" >/dev/null || true
        break
    fi
    sleep 20
done
say "instance $state; downloading $dest/ to $out"
mkdir -p "$out"
aws s3 cp --recursive --only-show-errors "$dest/" "$out/" || true
if [ -f "$out/result.md" ]; then
    cat "$out/result.md"
    python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1]))["ok"] else 1)' "$out/result.json"
else
    echo "no result: the instance stopped before the smoke test finished. End of its log:" >&2
    tail -30 "$out/init.log" 2>/dev/null >&2 || echo "(no log in $dest/)" >&2
    exit 1
fi

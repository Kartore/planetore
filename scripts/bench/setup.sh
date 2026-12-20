#!/usr/bin/env bash
# Prepares an EC2 instance for the planet benchmark. Run once per instance, as root:
#
#   setup.sh [--s3 s3://bucket/prefix] [--planetiler-version v0.11.2]
#
# - installs packages (git, gcc, tmux, screen, sysstat, perf, GNU time, ...)
# - makes one XFS file system over all unused local NVMe instance store disks (RAID 0 when there
#   are several) and mounts it on BENCH_ROOT (default /mnt/bench). Disks that are mounted,
#   partitioned or carry any signature are left alone. Without instance store, BENCH_ROOT is a
#   plain directory on the root volume
# - installs Rust (rustup), inferno (flame graphs), Amazon Corretto 25 and planetiler.jar
# - writes BENCH_ROOT and BENCH_S3 to /etc/planet-bench.env, read by the other scripts
#
# Running it again only does what is missing (after a reboot it mounts the file system again).
set -euo pipefail
. "$(dirname "$0")/common.sh"
need_root

s3=$BENCH_S3
pt_version=${PLANETILER_VERSION:-latest}
while [ $# -gt 0 ]; do
    case $1 in
    --s3) s3=$2; shift 2 ;;
    --planetiler-version) pt_version=$2; shift 2 ;;
    -h | --help) sed -n '2,15p' "$0"; exit 0 ;;
    *) die "unknown option: $1" ;;
    esac
done
case $s3 in "" | s3://*) ;; *) die "--s3 must start with s3://" ;; esac

install_packages() {
    if command -v dnf >/dev/null; then
        dnf install -y git gcc gcc-c++ make tar gzip unzip tmux screen sysstat perf time jq python3 procps-ng \
            mdadm xfsprogs nvme-cli util-linux
        command -v aws >/dev/null || dnf install -y awscli-2
    elif command -v apt-get >/dev/null; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -y
        apt-get install -y git build-essential curl tar gzip unzip tmux screen sysstat time jq python3 procps \
            mdadm xfsprogs nvme-cli util-linux
        apt-get install -y linux-tools-common "linux-tools-$(uname -r)" ||
            say "perf could not be installed (needed only for --perf)"
        command -v aws >/dev/null || snap install aws-cli --classic ||
            say "install the AWS CLI by hand (needed for --s3 and fetch.sh)"
    else
        die "neither dnf nor apt-get found"
    fi
}

# Unused instance store disks: no partitions, not mounted, no signature
free_instance_store() {
    lsblk -dn -o NAME,MODEL | awk '/Instance Storage/ {print "/dev/" $1}' | while read -r d; do
        [ "$(lsblk -n -o NAME "$d" | wc -l)" = 1 ] || continue
        [ -z "$(lsblk -n -o MOUNTPOINTS "$d" 2>/dev/null | tr -d '[:space:]')" ] || continue
        blkid -p "$d" >/dev/null 2>&1 && continue
        echo "$d"
    done
}

setup_disks() {
    if mountpoint -q "$BENCH_ROOT"; then
        say "$BENCH_ROOT is already mounted"
        return
    fi
    local dev
    dev=$(blkid -L planetbench 2>/dev/null || true)
    if [ -z "$dev" ]; then
        local disks
        mapfile -t disks < <(free_instance_store)
        if [ ${#disks[@]} = 0 ]; then
            say "no unused instance store NVMe found: $BENCH_ROOT stays on the root volume"
            mkdir -p "$BENCH_ROOT"
            return
        elif [ ${#disks[@]} = 1 ]; then
            dev=${disks[0]}
        else
            say "RAID 0 over ${disks[*]}"
            mdadm --create /dev/md/planetbench --run --level=0 --raid-devices=${#disks[@]} "${disks[@]}"
            dev=/dev/md/planetbench
        fi
        say "making XFS on $dev"
        mkfs.xfs -K -L planetbench "$dev"
    fi
    mkdir -p "$BENCH_ROOT"
    mount -o noatime "$dev" "$BENCH_ROOT"
    say "mounted $dev on $BENCH_ROOT"
}

install_rust() {
    if ! command -v cargo >/dev/null; then
        say "installing Rust"
        curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
    fi
    if ! command -v inferno-flamegraph >/dev/null; then
        say "installing inferno (flame graphs)"
        cargo install --locked inferno
    fi
}

install_java() {
    if [ -x "$BENCH_TOOLS/jdk/bin/java" ]; then
        return
    fi
    local arch
    case $(uname -m) in
    aarch64) arch=aarch64 ;;
    x86_64) arch=x64 ;;
    *) die "unsupported CPU: $(uname -m)" ;;
    esac
    say "installing Amazon Corretto 25"
    mkdir -p "$BENCH_TOOLS/jdk"
    curl -fsSL "https://corretto.aws/downloads/latest/amazon-corretto-25-$arch-linux-jdk.tar.gz" |
        tar -xz -C "$BENCH_TOOLS/jdk" --strip-components=1
}

install_planetiler() {
    if [ "$pt_version" = latest ]; then
        pt_version=$(curl -fsSI https://github.com/onthegomap/planetiler/releases/latest |
            awk -F/ 'tolower($1) ~ /^location:/ {print $NF}' | tr -d '\r')
        [ -n "$pt_version" ] || die "could not find the latest Planetiler release"
    fi
    local jar=$BENCH_TOOLS/planetiler-$pt_version.jar
    if [ ! -f "$jar" ]; then
        say "downloading Planetiler $pt_version"
        curl -fsSL -o "$jar.part" \
            "https://github.com/onthegomap/planetiler/releases/download/$pt_version/planetiler.jar"
        mv "$jar.part" "$jar"
    fi
    ln -sfn "planetiler-$pt_version.jar" "$BENCH_TOOLS/planetiler.jar"
}

install_packages
setup_disks
mkdir -p "$BENCH_DATA" "$BENCH_TMP" "$BENCH_OUT" "$BENCH_RUNS" "$BENCH_BIN" "$BENCH_SRC" "$BENCH_TOOLS" \
    "$OMT_DATA" "$PLANETILER_DATA"
{
    printf 'BENCH_ROOT=%q\n' "$BENCH_ROOT"
    printf 'BENCH_S3=%q\n' "$s3"
} >/etc/planet-bench.env
install_rust
install_java
install_planetiler

echo
echo "CPUs       : $(nproc)"
echo "memory     : $(mem_gib) GiB"
echo "disk       : $(df -h --output=source,size,avail "$BENCH_ROOT" | tail -1)"
echo "java       : $("$BENCH_TOOLS/jdk/bin/java" -version 2>&1 | head -1)"
echo "planetiler : $(readlink "$BENCH_TOOLS/planetiler.jar")"
echo "results to : ${s3:-(not copied; pass --s3 s3://bucket/prefix)}"

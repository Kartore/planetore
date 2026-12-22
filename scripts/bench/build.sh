#!/usr/bin/env bash
# Builds planetore at a git ref and prints the path of the binary:
#
#   build.sh REF [--fp] [--native]
#
# REF is a branch, tag or commit of REPO_URL (branches are taken from origin, so a pushed branch
# works without merging). Each commit gets its own worktree, BENCH_SRC/<commit>, whose
# examples/openmaptiles-plugin/data points to OMT_DATA, and its own binary,
# BENCH_BIN/planetore-<commit>[-fp][-native]. A binary that is already there is not built again.
#
#   --fp      keep frame pointers (-C force-frame-pointers=yes), for perf call stacks
#   --native  -C target-cpu=native
set -euo pipefail
. "$(dirname "$0")/common.sh"

[ $# -ge 1 ] || die "usage: build.sh REF [--fp] [--native]"
ref=$1
shift
suffix=
rustflags=
while [ $# -gt 0 ]; do
    case $1 in
    --fp) suffix+=-fp; rustflags+=" -C force-frame-pointers=yes" ;;
    --native) suffix+=-native; rustflags+=" -C target-cpu=native" ;;
    *) die "unknown option: $1" ;;
    esac
    shift
done

repo=$BENCH_SRC/repo
mkdir -p "$BENCH_SRC" "$BENCH_BIN" "$OMT_DATA"
if [ ! -d "$repo/.git" ]; then
    say "cloning $REPO_URL"
    git clone --quiet "$REPO_URL" "$repo"
fi
git -C "$repo" fetch --quiet --prune --tags origin
sha=$(git -C "$repo" rev-parse --verify --quiet "origin/$ref^{commit}" ||
    git -C "$repo" rev-parse --verify --quiet "$ref^{commit}") || die "no such ref: $ref"
short=${sha:0:12}
bin=$BENCH_BIN/planetore-$short$suffix

if [ ! -x "$bin" ]; then
    tree=$BENCH_SRC/$short
    if [ ! -d "$tree" ]; then
        git -C "$repo" worktree add --quiet --detach "$tree" "$sha"
    fi
    ln -sfn "$OMT_DATA" "$tree/examples/openmaptiles-plugin/data"
    say "building $ref ($short)${rustflags:+ with$rustflags}"
    # One target directory per set of flags, shared by all commits (incremental builds)
    target=$BENCH_ROOT/target${suffix:-}
    (cd "$tree" && CARGO_TARGET_DIR=$target RUSTFLAGS="${rustflags# }" \
        cargo build --release --locked -p planetore-cli >&2)
    cp "$target/release/planetore" "$bin.part"
    mv "$bin.part" "$bin"
    {
        echo "ref=$ref"
        echo "commit=$sha"
        echo "subject=$(git -C "$repo" log -1 --format=%s "$sha")"
        echo "rustflags=${rustflags# }"
        echo "rustc=$(cd "$tree" && rustc -V)"
        echo "built=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    } >"$bin.info"
fi
echo "$bin"

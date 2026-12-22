#!/usr/bin/env bash
# A measured planet build with planetore and the OpenMapTiles plugin schema:
#
#   planetore.sh REF LABEL [--fp] [--native] [run.sh options] [-- planetore build options]
#
#   planetore.sh main base                     # main as it is
#   planetore.sh my-branch base                # a pushed branch, without merging it
#   planetore.sh main t32 -- --threads 32      # more build options after --
#   planetore.sh main prof --fp --perf         # frame pointers, perf record of each stage
#   planetore.sh main mem128 --mem-limit 128G  # memory capped by a cgroup
#
# REF is built by build.sh if needed (--fp and --native are passed to it). run.sh options:
# --perf, --mem-limit SIZE, --keep-caches. The run is named planetore_LABEL_<commit>; the output is
# BENCH_OUT/planetore-LABEL.pmtiles (replaced) and temporary files go to BENCH_TMP/planetore
# (emptied first).
#
# Environment: PLANET_PBF, SCHEMA (default: the commit's examples/openmaptiles-plugin/schema.yaml),
# BOUNDS (--bounds, default world), PROGRESS_INTERVAL (seconds between progress lines, default 2;
# stages are found from them).
set -euo pipefail
. "$(dirname "$0")/common.sh"

[ $# -ge 2 ] || die "usage: planetore.sh REF LABEL [--fp] [--native] [run.sh options] [-- build options]"
ref=$1
label=$2
shift 2
build_args=()
run_args=()
extra=()
while [ $# -gt 0 ]; do
    case $1 in
    --fp | --native) build_args+=("$1"); shift ;;
    --perf | --keep-caches) run_args+=("$1"); shift ;;
    --mem-limit) run_args+=("$1" "$2"); shift 2 ;;
    --) shift; extra=("$@"); break ;;
    *) die "unknown option: $1 (put planetore build options after --)" ;;
    esac
done

bin=$("$BENCH_DIR/build.sh" "$ref" "${build_args[@]}")
short=$(basename "$bin" | sed -E 's/^planetore-([0-9a-f]{12}).*/\1/')
schema=${SCHEMA:-$BENCH_SRC/$short/examples/openmaptiles-plugin/schema.yaml}
[ -e "$PLANET_PBF" ] || die "no $PLANET_PBF: run fetch.sh first"
out=$BENCH_OUT/planetore-$label.pmtiles
tmp=$BENCH_TMP/planetore
rm -f "$out"
rm -rf "$tmp"
mkdir -p "$tmp" "$BENCH_OUT"

exec "$BENCH_DIR/run.sh" -n "planetore_${label}_${short:0:7}" --output "$out" "${run_args[@]}" -- \
    "$bin" build "$schema" --source "osm=$PLANET_PBF" --bounds "${BOUNDS:-world}" --tmp-dir "$tmp" \
    --progress-interval "${PROGRESS_INTERVAL:-2}" --stats-json '{run}/stats.json' -o "$out" \
    "${extra[@]}"

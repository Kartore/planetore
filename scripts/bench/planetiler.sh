#!/usr/bin/env bash
# A measured planet build with Planetiler (OpenMapTiles profile), on the same planet PBF:
#
#   planetiler.sh LABEL [--jfr] [run.sh options] [-- planetiler options]
#
#   planetiler.sh base
#   planetiler.sh t32 -- --threads=32
#   STORAGE=mmap NODEMAP_STORAGE=mmap XMX=40g planetiler.sh mmap
#   planetiler.sh prof --jfr                    # Java Flight Recorder: {run}/planetiler.jfr
#
# run.sh options: --mem-limit SIZE, --keep-caches (--perf sees only JIT code; use --jfr). The run is
# named planetiler_LABEL; the output is BENCH_OUT/planetiler-LABEL.pmtiles (replaced), temporary
# files go to BENCH_TMP/planetiler. Runs offline: the inputs must be there (fetch.sh). The GC log
# goes to {run}/gc.log.
#
# Environment (defaults follow PLANET.md for a machine with RAM >= 1.5x the PBF):
#   XMX              Java heap (default: half of the memory, in GiB)
#   STORAGE          --storage (ram)
#   NODEMAP_TYPE     --nodemap-type (array)
#   NODEMAP_STORAGE  --nodemap-storage (ram)
#   JAVA_OPTS        more JVM options
#   PROFILE          Planetiler profile (openmaptiles)
#   BOUNDS           --bounds (planet)
set -euo pipefail
. "$(dirname "$0")/common.sh"

[ $# -ge 1 ] || die "usage: planetiler.sh LABEL [--jfr] [run.sh options] [-- planetiler options]"
label=$1
shift
jfr=0
run_args=()
extra=()
while [ $# -gt 0 ]; do
    case $1 in
    --jfr) jfr=1; shift ;;
    --perf | --keep-caches) run_args+=("$1"); shift ;;
    --mem-limit) run_args+=("$1" "$2"); shift 2 ;;
    --) shift; extra=("$@"); break ;;
    *) die "unknown option: $1 (put Planetiler options after --)" ;;
    esac
done

[ -f "$PLANETILER_JAR" ] || die "no $PLANETILER_JAR: run setup.sh first"
[ -e "$PLANET_PBF" ] || die "no $PLANET_PBF: run fetch.sh first"
xmx=${XMX:-$(($(mem_gib) / 2))g}
java_opts=("-Xmx$xmx" -XX:MaxHeapFreeRatio=40 "-Xlog:gc:file={run}/gc.log:time,uptime")
if [ $jfr = 1 ]; then
    java_opts+=("-XX:StartFlightRecording=filename={run}/planetiler.jfr,settings=profile")
fi
read -ra more <<<"${JAVA_OPTS:-}"
out=$BENCH_OUT/planetiler-$label.pmtiles
tmp=$BENCH_TMP/planetiler
rm -f "$out"
rm -rf "$tmp"
mkdir -p "$tmp" "$BENCH_OUT"

# Planetiler's default input paths (data/sources/...) are relative to the working directory
cd "$PLANETILER_DATA"
exec "$BENCH_DIR/run.sh" -n "planetiler_$label" --output "$out" "${run_args[@]}" -- \
    java "${java_opts[@]}" "${more[@]}" -jar "$(readlink -f "$PLANETILER_JAR")" "${PROFILE:-openmaptiles}" \
    --osm-path="$PLANET_PBF" --offline --bounds="${BOUNDS:-planet}" --output="$out" --force --tmpdir="$tmp" \
    --storage="${STORAGE:-ram}" --nodemap-type="${NODEMAP_TYPE:-array}" \
    --nodemap-storage="${NODEMAP_STORAGE:-ram}" --loginterval=2s "${extra[@]}"

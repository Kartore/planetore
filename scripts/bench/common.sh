# shellcheck shell=bash
# Shared settings of the planet benchmark scripts (sourced, not run).
#
# Settings come from the environment, then /etc/planet-bench.env (written by setup.sh), then the
# defaults below.

if [ -f /etc/planet-bench.env ]; then
    # shellcheck disable=SC1091
    . /etc/planet-bench.env
fi

BENCH_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BENCH_ROOT=${BENCH_ROOT:-/mnt/bench}
BENCH_DATA=${BENCH_DATA:-$BENCH_ROOT/data}
BENCH_TMP=${BENCH_TMP:-$BENCH_ROOT/tmp}
BENCH_OUT=${BENCH_OUT:-$BENCH_ROOT/out}
BENCH_RUNS=${BENCH_RUNS:-$BENCH_ROOT/runs}
BENCH_BIN=${BENCH_BIN:-$BENCH_ROOT/bin}
BENCH_SRC=${BENCH_SRC:-$BENCH_ROOT/src}
BENCH_TOOLS=${BENCH_TOOLS:-$BENCH_ROOT/tools}
# Results are copied here after each run when set (s3://bucket/prefix)
BENCH_S3=${BENCH_S3:-}
REPO_URL=${REPO_URL:-https://github.com/Kartore/planetore.git}
PLANET_PBF=${PLANET_PBF:-$BENCH_DATA/planet.osm.pbf}
# Inputs of the OpenMapTiles plugin schema (natural_earth, water polygons, lake centerlines)
OMT_DATA=${OMT_DATA:-$BENCH_DATA/omt}
# Planetiler's inputs (its own formats: natural_earth zips, water_polygons.parquet, ...)
PLANETILER_DATA=${PLANETILER_DATA:-$BENCH_DATA/planetiler}
PLANETILER_JAR=${PLANETILER_JAR:-$BENCH_TOOLS/planetiler.jar}

export PATH="$HOME/.cargo/bin:$BENCH_TOOLS/jdk/bin:$PATH"
export BENCH_DIR BENCH_ROOT BENCH_DATA BENCH_TMP BENCH_OUT BENCH_RUNS BENCH_BIN BENCH_SRC BENCH_TOOLS BENCH_S3

die() {
    echo "error: $*" >&2
    exit 1
}

say() {
    echo "[$(date -u +%H:%M:%S)] $*" >&2
}

is_root() {
    [ "$(id -u)" = 0 ]
}

need_root() {
    is_root || die "run as root (sudo -i first)"
}

# The most recently built planetore binary in BENCH_BIN (empty if none)
newest_binary() {
    local f newest=
    for f in "$BENCH_BIN"/planetore-*; do
        [[ $f == *.info || ! -x $f ]] && continue
        if [ -z "$newest" ] || [ "$f" -nt "$newest" ]; then
            newest=$f
        fi
    done
    echo "$newest"
}

# Physical memory in GiB
mem_gib() {
    awk '/^MemTotal:/ {printf "%d", $2 / 1048576}' /proc/meminfo
}

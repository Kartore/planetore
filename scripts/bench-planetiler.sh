#!/usr/bin/env bash
# Compares planetore with Planetiler on one machine, building OpenMapTiles tiles from the same inputs.
# Made for a fresh Ubuntu 24.04 server and run as root (it installs packages and drops the page cache
# before each run). Run it inside screen or tmux: a planet build takes hours.
#
#   bench-planetiler.sh setup           install Java, Planetiler and planetore
#   bench-planetiler.sh download AREA   fetch the OSM extract and the other sources of both tools
#   bench-planetiler.sh run AREA [N]    build AREA N times with each tool (default 1), alternating which goes first
#   bench-planetiler.sh report          print the results table (and pack results/ into results.tar.gz)
#
# AREA is a Planetiler --area name without spaces: monaco, japan, planet, ... (Geofabrik extracts, and the
# latest planet from AWS). Both tools read the same .osm.pbf.
#
# What is compared: Planetiler's OpenMapTiles profile with its defaults, and planetore's
# examples/openmaptiles-plugin (a port of it), both without Wikidata names, z0-14, gzip, PMTiles output.
# Planetiler reads its water polygons and lake centerlines as GeoParquet (planetiler.onthegomap.com),
# planetore the osmdata.openstreetmap.de Shapefile; both are the same data.
#
# Settings (environment variables):
#   BENCH_DIR           where everything goes [/root/bench]
#   PLANETORE_VERSION   planetore release [0.1.0]
#   PLANETILER_VERSION  Planetiler release [0.11.2]
#   JAVA_VERSION        Temurin JRE major version [25]
#   THREADS             threads for both tools [all CPUs]
#   BOUNDS              w,s,e,n given to both tools [per area below; whole world for planet]
#   PLANETILER_XMX      Planetiler heap [half the .osm.pbf size + 4 GB, at least 8 GB, at most half the RAM]
#   PLANETILER_ARGS     extra Planetiler options (e.g. "--storage=ram")
#   JAVA_OPTS           extra JVM options for Planetiler (e.g. a proxy)
#   PLANETORE_ARGS      extra planetore options (e.g. "--node-store sparse")
#   COMPARE_ZOOM        zooms for `planetore compare` [all; 0-10 for planet, as all zooms take long]
#   KEEP_OUTPUTS        keep the .pmtiles after each round [1; 0 for planet, for disk space]

set -euo pipefail

BENCH_DIR=${BENCH_DIR:-/root/bench}
PLANETORE_VERSION=${PLANETORE_VERSION:-0.1.0}
PLANETILER_VERSION=${PLANETILER_VERSION:-0.11.2}
JAVA_VERSION=${JAVA_VERSION:-25}
THREADS=${THREADS:-$(nproc)}

JAVA=$BENCH_DIR/tools/java/bin/java
PLANETILER_JAR=$BENCH_DIR/tools/planetiler.jar
PLANETORE=$BENCH_DIR/tools/planetore/planetore
SCHEMA=$BENCH_DIR/planetore/schema.yaml
SOURCES=$BENCH_DIR/sources # Planetiler's download dir; the .osm.pbf files are shared
RESULTS=$BENCH_DIR/results
WORK=$BENCH_DIR/work # outputs and temporary files

log() { echo "[$(date +%T)] $*" >&2; }
die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  sed -n '2,/^$/s/^# \{0,1\}//p' "$0" >&2
  exit 2
}

default_bounds() {
  case $1 in
    planet) echo "" ;;
    japan) echo "122.4,20.2,154.3,45.8" ;;
    monaco) echo "7.40,43.72,7.44,43.76" ;;
    hokkaido) echo "139.3,41.3,146.0,45.6" ;;
    *) die "no default bounds for $1: set BOUNDS=w,s,e,n" ;;
  esac
}

pbf_of() { echo "$SOURCES/$1.osm.pbf"; }

planetiler() {
  # The JVM must not pick up options meant for other programs
  # shellcheck disable=SC2086
  env -u JAVA_TOOL_OPTIONS -u _JAVA_OPTIONS "$JAVA" ${JAVA_OPTS:-} "$@"
}

cmd_setup() {
  [ "$(id -u)" = 0 ] || die "run as root"
  local arch java_arch
  arch=$(uname -m)
  case $arch in
    x86_64) java_arch=x64 ;;
    aarch64) java_arch=aarch64 ;;
    *) die "unsupported architecture $arch" ;;
  esac
  log "installing packages"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -q
  apt-get install -y -q curl ca-certificates time jq screen tar gzip coreutils procps bsdextrautils

  mkdir -p "$BENCH_DIR/tools" "$BENCH_DIR/planetore" "$SOURCES" "$RESULTS" "$WORK"

  if [ ! -x "$JAVA" ]; then
    log "installing Temurin $JAVA_VERSION JRE"
    rm -rf "$BENCH_DIR/tools/java" && mkdir -p "$BENCH_DIR/tools/java"
    curl -fSL --retry 3 "https://api.adoptium.net/v3/binary/latest/$JAVA_VERSION/ga/linux/$java_arch/jre/hotspot/normal/eclipse" |
      tar -xz -C "$BENCH_DIR/tools/java" --strip-components=1
  fi

  log "downloading Planetiler $PLANETILER_VERSION"
  curl -fSL --retry 3 -o "$PLANETILER_JAR" \
    "https://github.com/onthegomap/planetiler/releases/download/v$PLANETILER_VERSION/planetiler.jar"

  log "downloading planetore $PLANETORE_VERSION"
  local name=planetore-$PLANETORE_VERSION-$arch-unknown-linux-gnu
  local base=https://github.com/Kartore/planetore/releases/download/v$PLANETORE_VERSION
  local tmp
  tmp=$(mktemp -d)
  curl -fSL --retry 3 -o "$tmp/$name.tar.gz" "$base/$name.tar.gz"
  curl -fSL --retry 3 -o "$tmp/$name.tar.gz.sha256" "$base/$name.tar.gz.sha256"
  (cd "$tmp" && sha256sum -c "$name.tar.gz.sha256")
  rm -rf "$BENCH_DIR/tools/planetore" && mkdir -p "$BENCH_DIR/tools/planetore"
  tar -xzf "$tmp/$name.tar.gz" -C "$BENCH_DIR/tools/planetore" --strip-components=1
  rm -rf "$tmp"
  # The schema of the same release; its sources are relative to it (data/...)
  curl -fSL --retry 3 -o "$SCHEMA" \
    "https://raw.githubusercontent.com/Kartore/planetore/v$PLANETORE_VERSION/examples/openmaptiles-plugin/schema.yaml"

  write_env
  log "setup done: $(planetiler -jar "$PLANETILER_JAR" version 2>/dev/null | head -1), $("$PLANETORE" --version)"
}

write_env() {
  mkdir -p "$RESULTS"
  {
    echo "date: $(date -Is)"
    echo "planetore: $("$PLANETORE" --version)"
    echo "planetiler: $(planetiler -jar "$PLANETILER_JAR" version 2>&1 | head -1)"
    echo "java: $(planetiler -version 2>&1 | head -1)"
    echo "threads: $THREADS"
    echo
    uname -a
    echo
    lscpu
    echo
    free -g
    echo
    df -h "$BENCH_DIR"
    echo
    cat /etc/os-release
  } >"$RESULTS/env.txt" 2>&1
}

cmd_download() {
  local area=${1:?area}
  [ -f "$PLANETILER_JAR" ] || die "run setup first"
  log "downloading $area and Planetiler's sources into $SOURCES"
  # Planetiler fetches the planet from AWS in parallel ranges, and the extracts from Geofabrik
  planetiler -jar "$PLANETILER_JAR" openmaptiles --area="$area" --download-dir="$SOURCES" --tile-weights="$SOURCES/tile_weights.tsv.gz" --only-download --color=false
  [ -f "$(pbf_of "$area")" ] || die "expected $(pbf_of "$area") after the download"

  # planetore fetches its own sources (Natural Earth, water polygons, lake centerlines) into
  # $BENCH_DIR/planetore/data with --download; build Monaco for that, which also checks that it runs
  if [ "$area" != monaco ] && [ ! -f "$(pbf_of monaco)" ]; then
    planetiler -jar "$PLANETILER_JAR" openmaptiles --area=monaco --download-dir="$SOURCES" --tile-weights="$SOURCES/tile_weights.tsv.gz" --only-download --color=false
  fi
  log "downloading planetore's sources into $BENCH_DIR/planetore/data"
  mkdir -p "$WORK/warmup"
  "$PLANETORE" build "$SCHEMA" --download --source osm="$(pbf_of monaco)" --bounds "$(default_bounds monaco)" \
    --tmp-dir "$WORK/warmup" -o "$WORK/warmup/monaco.pmtiles" --progress-interval 0 >"$WORK/warmup.log" 2>&1 ||
    die "planetore failed; see $WORK/warmup.log"
  rm -rf "$WORK/warmup"
  log "done; $(du -sh "$SOURCES" | cut -f1) in $SOURCES, $(du -sh "$BENCH_DIR/planetore/data" | cut -f1) in planetore/data"
}

# Samples memory in use (MemTotal - MemAvailable) and disk in use under $BENCH_DIR every 5 seconds
sampler() {
  local out=$1
  while true; do
    local mem disk
    mem=$(awk '/^MemTotal:/ {t=$2} /^MemAvailable:/ {a=$2} END {print t-a}' /proc/meminfo)
    disk=$(df -k --output=used "$BENCH_DIR" | tail -1 | tr -d ' ')
    echo "$(date +%s) $mem $disk"
    sleep 5
  done >"$out"
}

# run_one TOOL AREA DIR ORDER: one timed build
run_one() {
  local tool=$1 area=$2 dir=$3 order=$4
  local pbf bounds out tmp
  pbf=$(pbf_of "$area")
  bounds=${BOUNDS-$(default_bounds "$area")}
  out=$WORK/$tool.pmtiles
  tmp=$WORK/tmp-$tool
  rm -rf "$out" "$tmp" && mkdir -p "$tmp"

  local -a cmd
  if [ "$tool" = planetiler ]; then
    local xmx=${PLANETILER_XMX:-}
    if [ -z "$xmx" ]; then
      local pbf_gb ram_gb
      pbf_gb=$(($(stat -c %s "$pbf") / 1024 / 1024 / 1024))
      ram_gb=$(($(awk '/^MemTotal:/ {print $2}' /proc/meminfo) / 1024 / 1024))
      xmx=$((pbf_gb / 2 + 4))
      [ "$xmx" -ge 8 ] || xmx=8
      [ "$xmx" -le $((ram_gb / 2)) ] || xmx=$((ram_gb / 2))
      xmx=${xmx}g
    fi
    # shellcheck disable=SC2206
    cmd=(env -u JAVA_TOOL_OPTIONS -u _JAVA_OPTIONS "$JAVA" ${JAVA_OPTS:-} "-Xmx$xmx" -jar "$PLANETILER_JAR" openmaptiles
      --osm-path="$pbf" --download-dir="$SOURCES" --tile-weights="$SOURCES/tile_weights.tsv.gz" --offline
      --output="$out" --force --threads="$THREADS" --tmpdir="$tmp" --color=false)
    if [ -n "$bounds" ]; then cmd+=(--bounds="$bounds"); else cmd+=(--bounds=planet); fi
    # Planetiler's help: "array for the planet"
    if [ "$area" = planet ]; then cmd+=(--nodemap-type=array); fi
    # shellcheck disable=SC2206
    cmd+=(${PLANETILER_ARGS:-})
  else
    cmd=("$PLANETORE" build "$SCHEMA" --source osm="$pbf" -o "$out" --threads "$THREADS" --tmp-dir "$tmp"
      --stats-json "$dir/planetore-stats.json" --progress-interval 30)
    if [ -n "$bounds" ]; then cmd+=(--bounds "$bounds"); fi
    # shellcheck disable=SC2206
    cmd+=(${PLANETORE_ARGS:-})
  fi

  printf '%q ' "${cmd[@]}" >"$dir/$tool.cmd"
  echo >>"$dir/$tool.cmd"

  log "$area: $tool (order $order); log in $dir/$tool.log"
  sync
  echo 3 >/proc/sys/vm/drop_caches 2>/dev/null || log "could not drop the page cache"
  sleep 5
  local base_disk
  base_disk=$(df -k --output=used "$BENCH_DIR" | tail -1 | tr -d ' ')
  sampler "$dir/$tool.samples" &
  local sampler_pid=$!
  local status=0
  /usr/bin/time -v -o "$dir/$tool.time" "${cmd[@]}" >"$dir/$tool.log" 2>&1 || status=$?
  kill "$sampler_pid" 2>/dev/null || true
  wait "$sampler_pid" 2>/dev/null || true
  rm -rf "$tmp"

  # Wall time, peak RSS, CPU use, peak memory in use (system wide), peak extra disk, output size
  local wall rss cpu mem_peak disk_peak size
  wall=$(awk -F': ' '/Elapsed \(wall clock\)/ {
      n = split($2, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; printf "%.0f", s }' "$dir/$tool.time")
  rss=$(awk -F': ' '/Maximum resident set size/ {printf "%.1f", $2 / 1024 / 1024}' "$dir/$tool.time")
  cpu=$(awk -F': ' '/Percent of CPU/ {print $2}' "$dir/$tool.time")
  mem_peak=$(awk 'BEGIN {m = 0} $2 > m {m = $2} END {printf "%.1f", m / 1024 / 1024}' "$dir/$tool.samples")
  disk_peak=$(awk -v b="$base_disk" 'BEGIN {m = 0} $3 - b > m {m = $3 - b} END {printf "%.1f", m / 1024 / 1024}' "$dir/$tool.samples")
  size=$( [ -f "$out" ] && awk -v s="$(stat -c %s "$out")" 'BEGIN {printf "%.2f", s / 1024 / 1024 / 1024}' || echo -)

  if [ ! -f "$RESULTS/summary.tsv" ]; then
    printf 'area\tround\ttool\torder\texit\twall\twall_s\tcpu\tmax_rss_gb\tmem_used_peak_gb\tdisk_peak_gb\toutput_gb\n' >"$RESULTS/summary.tsv"
  fi
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$area" "$(basename "$dir")" "$tool" "$order" "$status" \
    "$(printf '%dh%02dm%02ds' $((wall / 3600)) $((wall % 3600 / 60)) $((wall % 60)))" "$wall" "$cpu" "$rss" \
    "$mem_peak" "$disk_peak" "$size" >>"$RESULTS/summary.tsv"
  log "$area: $tool exit $status, $wall s, max RSS $rss GB, disk +$disk_peak GB, output $size GB"

  if [ -f "$out" ]; then
    "$PLANETORE" inspect "$out" >"$dir/$tool.inspect.txt" 2>&1 || true
  fi
}

cmd_run() {
  local area=${1:?area} rounds=${2:-1}
  [ "$(id -u)" = 0 ] || die "run as root (to drop the page cache)"
  [ -f "$(pbf_of "$area")" ] || die "run download $area first"
  [ -x /usr/bin/time ] || die "GNU time is missing: run setup (or apt-get install time)"
  local keep=${KEEP_OUTPUTS:-$([ "$area" = planet ] && echo 0 || echo 1)}
  local zoom=${COMPARE_ZOOM-$([ "$area" = planet ] && echo 0-10 || echo "")}
  write_env
  local i
  for ((i = 1; i <= rounds; i++)); do
    local dir n=1
    while [ -e "$RESULTS/$area/round$n" ]; do n=$((n + 1)); done
    dir=$RESULTS/$area/round$n
    mkdir -p "$dir"
    # Alternate which tool goes first
    if [ $((n % 2)) = 1 ]; then
      run_one planetiler "$area" "$dir" 1
      run_one planetore "$area" "$dir" 2
    else
      run_one planetore "$area" "$dir" 1
      run_one planetiler "$area" "$dir" 2
    fi
    if [ -f "$WORK/planetiler.pmtiles" ] && [ -f "$WORK/planetore.pmtiles" ]; then
      log "$area: comparing the outputs${zoom:+ (zoom $zoom)}"
      "$PLANETORE" compare ${zoom:+--zoom "$zoom"} "$WORK/planetiler.pmtiles" "$WORK/planetore.pmtiles" \
        >"$dir/compare.txt" 2>&1 || true
    fi
    if [ "$keep" = 1 ]; then
      mkdir -p "$WORK/$area"
      mv -f "$WORK"/planetiler.pmtiles "$WORK"/planetore.pmtiles "$WORK/$area/" 2>/dev/null || true
    else
      rm -f "$WORK"/planetiler.pmtiles "$WORK"/planetore.pmtiles
    fi
  done
  cmd_report
}

cmd_report() {
  [ -f "$RESULTS/summary.tsv" ] || die "no results yet"
  if command -v column >/dev/null; then column -t -s $'\t' "$RESULTS/summary.tsv"; else cat "$RESULTS/summary.tsv"; fi
  tar -czf "$BENCH_DIR/results.tar.gz" -C "$BENCH_DIR" results
  log "results in $RESULTS (packed into $BENCH_DIR/results.tar.gz)"
}

case ${1:-} in
  setup) cmd_setup ;;
  download) cmd_download "${2:-}" ;;
  run) cmd_run "${2:-}" "${3:-1}" ;;
  report) cmd_report ;;
  *) usage ;;
esac

#!/usr/bin/env bash
# Downloads the inputs once, so that no run spends time downloading:
#
#   fetch.sh [--pbf FILE_OR_URL] [PLANETORE_BINARY]
#
# - the planet PBF from the AWS Open Data mirror (s3://osm-pds), dated (PLANET_DATE=261214 picks
#   one; default the newest), checked against its .md5, linked as PLANET_PBF. With --pbf, that
#   file (copied) or URL (downloaded, e.g. a Geofabrik extract) is linked instead, for short tests
# - the OpenMapTiles plugin schema's other inputs (Natural Earth, water polygons, lake centerlines)
#   into OMT_DATA, by `planetore build --download` on the small Sapporo fixture
# - Planetiler's other inputs into PLANETILER_DATA/data/sources (`--only-download`, run from
#   PLANETILER_DATA so that its default paths resolve there)
#
# PLANETORE_BINARY defaults to the newest binary in BENCH_BIN (made by build.sh).
set -euo pipefail
. "$(dirname "$0")/common.sh"

pbf=
if [ "${1:-}" = --pbf ]; then
    [ -n "${2:-}" ] || die "--pbf needs a file or URL"
    pbf=$2
    shift 2
fi
bin=${1:-$(newest_binary)}
[ -x "$bin" ] || die "no planetore binary: run build.sh main first"
mkdir -p "$BENCH_DATA" "$OMT_DATA" "$PLANETILER_DATA" "$BENCH_TMP"

fetch_planet() {
    if [ -e "$PLANET_PBF" ]; then
        say "planet: $(readlink -f "$PLANET_PBF") is there"
        return
    fi
    local key
    if [ -n "${PLANET_DATE:-}" ]; then
        key=20${PLANET_DATE:0:2}/planet-$PLANET_DATE.osm.pbf
    else
        key=$(aws s3 ls --no-sign-request --region us-east-1 "s3://osm-pds/$(date -u +%Y)/" |
            awk '$4 ~ /^planet-[0-9]+\.osm\.pbf$/ {print $4}' | sort | tail -1)
        [ -n "$key" ] || key=$(aws s3 ls --no-sign-request --region us-east-1 \
            "s3://osm-pds/$(($(date -u +%Y) - 1))/" |
            awk '$4 ~ /^planet-[0-9]+\.osm\.pbf$/ {print $4}' | sort | tail -1)
        [ -n "$key" ] || die "no planet file found in s3://osm-pds"
        key=20${key:7:2}/$key
    fi
    local file
    file=$BENCH_DATA/$(basename "$key")
    say "downloading s3://osm-pds/$key"
    # More parallel parts than the CLI's default of 10
    local cfg
    cfg=$(mktemp)
    printf '[default]\ns3 =\n  max_concurrent_requests = 64\n  multipart_chunksize = 64MB\n' >"$cfg"
    AWS_CONFIG_FILE=$cfg aws s3 cp --no-sign-request --region us-east-1 --only-show-errors \
        "s3://osm-pds/$key" "$file.part"
    if AWS_CONFIG_FILE=$cfg aws s3 cp --no-sign-request --region us-east-1 --only-show-errors \
        "s3://osm-pds/$key.md5" "$file.md5" 2>/dev/null; then
        say "checking MD5"
        [ "$(md5sum <"$file.part" | cut -d' ' -f1)" = "$(cut -d' ' -f1 "$file.md5")" ] ||
            die "MD5 mismatch for $file.part"
    fi
    rm -f "$cfg"
    mv "$file.part" "$file"
    ln -sfn "$(basename "$file")" "$PLANET_PBF"
}

# A small PBF in place of the planet (--pbf)
fetch_pbf() {
    local file
    file=$BENCH_DATA/$(basename "${pbf%%\?*}")
    if [[ $pbf =~ ^https?:// ]]; then
        say "downloading $pbf"
        curl -fsSL --retry 3 -o "$file.part" "$pbf"
        mv "$file.part" "$file"
    elif [ "$(readlink -f "$pbf")" != "$(readlink -f "$file")" ]; then
        [ -f "$pbf" ] || die "no such file: $pbf"
        cp "$pbf" "$file"
    fi
    ln -sfn "$(basename "$file")" "$PLANET_PBF"
    say "PLANET_PBF -> $file ($(du -h "$file" | cut -f1))"
}

fetch_omt() {
    local schema
    schema=$BENCH_SRC/$(basename "$bin" | sed -E 's/^planetore-([0-9a-f]{12}).*/\1/')
    schema=$schema/examples/openmaptiles-plugin/schema.yaml
    [ -f "$schema" ] || die "no schema at $schema"
    say "fetching the OpenMapTiles inputs into $OMT_DATA"
    local tmp
    tmp=$(mktemp -d -p "$BENCH_TMP")
    "$bin" build "$schema" --download \
        --source osm="$(dirname "$schema")/../../tests/fixtures/sapporo.osm.pbf" \
        --bounds 141.34,43.06,141.36,43.07 --maxzoom 10 \
        --tmp-dir "$tmp" -o "$tmp/check.pmtiles"
    rm -rf "$tmp"
}

fetch_planetiler() {
    [ -f "$PLANETILER_JAR" ] || die "no $PLANETILER_JAR: run setup.sh"
    say "fetching Planetiler's inputs into $PLANETILER_DATA/data/sources"
    (cd "$PLANETILER_DATA" && java -jar "$PLANETILER_JAR" openmaptiles --only-download \
        --osm-path="$PLANET_PBF")
}

if [ -n "$pbf" ]; then
    fetch_pbf
else
    fetch_planet
fi
fetch_omt
fetch_planetiler

{
    echo "planet: $(readlink -f "$PLANET_PBF")"
    ls -l "$(readlink -f "$PLANET_PBF")"
    cat "$(readlink -f "$PLANET_PBF").md5" 2>/dev/null || true
    echo
    echo "planetore OpenMapTiles inputs ($OMT_DATA):"
    (cd "$OMT_DATA" && find . -type f -printf '%10s %TY-%Tm-%Td %p\n' | sort -k3)
    echo
    echo "Planetiler inputs ($PLANETILER_DATA/data/sources):"
    (cd "$PLANETILER_DATA/data/sources" && find . -type f -printf '%10s %TY-%Tm-%Td %p\n' | sort -k3)
} >"$BENCH_DATA/inputs.txt"
say "inputs listed in $BENCH_DATA/inputs.txt"

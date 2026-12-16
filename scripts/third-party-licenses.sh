#!/usr/bin/env bash
# Writes the license texts of the crates compiled into the planetore binary (THIRD-PARTY-LICENSES.txt).
#
#   scripts/third-party-licenses.sh [--target TRIPLE] [OUT]
#
# OUT defaults to THIRD-PARTY-LICENSES.txt in the repository root. --target limits the list to the
# dependencies of that platform (default: the Linux targets in scripts/about.toml).
#
# Binary distributions of planetore (release archives, container images) must include this file. It is
# not committed: generate it when building what is distributed (the Dockerfile does this).
#
# Needs cargo-about 0.9 (cargo install --locked cargo-about@0.9.3 --features cli). Settings are in
# scripts/about.toml and the layout in scripts/about.hbs. License texts are read from the crates as
# published (offline), so the output depends only on Cargo.lock.

set -euo pipefail

usage() {
  echo "usage: $0 [--target TRIPLE] [OUT]" >&2
  exit 2
}
target=()
if [ "${1-}" = --target ]; then
  [ $# -ge 2 ] || usage
  target=(--target "$2")
  shift 2
fi
[ $# -le 1 ] || usage
out=${1:-$(dirname "$0")/../THIRD-PARTY-LICENSES.txt}
out="$(cd "$(dirname "$out")" && pwd)/$(basename "$out")"
cd "$(dirname "$0")/.."

# --offline reads only downloaded crates: fetch all of them, for every platform
cargo fetch --locked --quiet

tmp=$(mktemp)
trap 'rm -f "$tmp" "$tmp.log"' EXIT
if ! cargo about generate --config scripts/about.toml --manifest-path crates/cli/Cargo.toml \
  --locked --offline --fail "${target[@]}" --output-file "$tmp" scripts/about.hbs 2>"$tmp.log"; then
  cat "$tmp.log" >&2
  exit 1
fi
# Not cp: mktemp makes the file private (0600), and a container image must be readable by any user
cat "$tmp" >"$out"
echo "wrote $out"

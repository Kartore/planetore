#!/usr/bin/env bash
# Builds a release archive of the planetore binary for one platform.
#
#   scripts/build-release.sh TARGET OUT_DIR
#
# Writes OUT_DIR/planetore-VERSION-TARGET.tar.gz (and .sha256), holding the binary, README.md,
# LICENSE, NOTICE, LICENSES/ and THIRD-PARTY-LICENSES.txt (the licenses of the crates compiled in).
# Used by .github/workflows/release.yml; builds for the host (no cross-compiling).
# Needs cargo-about (see scripts/third-party-licenses.sh). Set PLANETORE_GIT_HASH to record the commit.

set -euo pipefail

[ $# -eq 2 ] || {
  echo "usage: $0 TARGET OUT_DIR" >&2
  exit 2
}
target=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."

version=$(cargo pkgid -p planetore-cli | sed 's/.*[#@]//')
name=planetore-$version-$target
cargo build --release --locked -p planetore-cli --target "$target"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
dir=$stage/$name
mkdir -p "$dir"
cp "target/$target/release/planetore" "$dir/"
# The release profile keeps debug info for profiling; symbol names stay for readable backtraces
case "$target" in
  *-apple-darwin) strip -S "$dir/planetore" ;;
  *) strip --strip-debug "$dir/planetore" ;;
esac
cp -R README.md LICENSE NOTICE LICENSES "$dir/"
scripts/third-party-licenses.sh --target "$target" "$dir/THIRD-PARTY-LICENSES.txt" >/dev/null
chmod -R u=rwX,go=rX "$dir"

# COPYFILE_DISABLE: no AppleDouble (._*) files from macOS tar
COPYFILE_DISABLE=1 tar -C "$stage" -czf "$out/$name.tar.gz" "$name"
(cd "$out" && { sha256sum "$name.tar.gz" 2>/dev/null || shasum -a 256 "$name.tar.gz"; } >"$name.tar.gz.sha256")
echo "wrote $out/$name.tar.gz"

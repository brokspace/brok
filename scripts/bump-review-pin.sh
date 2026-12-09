#!/usr/bin/env bash
# Updates the brok pin (BROK_VERSION and BROK_SHA256) in every workflow that has one.
#
#   scripts/bump-review-pin.sh vX.Y.Z <sha256> [workflow dir]
#
# The SHA-256 must be the one of brok-linux-x86_64 from that release, computed by
# the caller from the file itself. Prints the files it changed, one per line.
set -euo pipefail

version="${1:?usage: bump-review-pin.sh vX.Y.Z <sha256> [workflow dir]}"
sha="${2:?usage: bump-review-pin.sh vX.Y.Z <sha256> [workflow dir]}"
dir="${3:-.github/workflows}"

if ! [[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "not a release version: $version" >&2; exit 2
fi
if ! [[ "$sha" =~ ^[0-9a-f]{64}$ ]]; then
  echo "not a SHA-256: $sha" >&2; exit 2
fi

found=0
for f in "$dir"/*.yml "$dir"/*.yaml; do
  [ -f "$f" ] || continue
  # Only files that pin both, as `  BROK_VERSION: v...` and `  BROK_SHA256: <hex>`.
  grep -Eq '^[[:space:]]+BROK_VERSION:[[:space:]]+v[0-9]' "$f" || continue
  grep -Eq '^[[:space:]]+BROK_SHA256:[[:space:]]+[0-9a-f]{64}' "$f" || continue
  found=1
  before="$(cat "$f")"
  sed -E -i \
    -e "s/^([[:space:]]+BROK_VERSION:[[:space:]]+)v[0-9][^[:space:]#]*/\1${version}/" \
    -e "s/^([[:space:]]+BROK_SHA256:[[:space:]]+)[0-9a-f]{64}/\1${sha}/" \
    "$f"
  if [ "$before" != "$(cat "$f")" ]; then echo "$f"; fi
done

if [ "$found" = 0 ]; then
  echo "no workflow in $dir pins BROK_VERSION and BROK_SHA256" >&2; exit 1
fi

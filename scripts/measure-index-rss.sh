#!/usr/bin/env bash
# Peak resident memory of one `brok index` of a small synthetic workspace
# (text only: no model, no network). Linux only (GNU time).
#
#   scripts/measure-index-rss.sh <brok> <files> <kib-per-file> [key=value ...]
#
# Each key=value is applied with `brok config set` before indexing, for
# example `runtime.resource_profile=low`. RUNS (default 3) repeats the index
# of a fresh copy and prints one line per run: peak KiB, wall seconds, CPU
# seconds. Bounded on purpose: a few hundred files, a few tens of MiB.
set -euo pipefail

brok=$(realpath "$1")
files=$2
kib=$3
shift 3
runs=${RUNS:-3}

if ! /usr/bin/time -v true >/dev/null 2>&1; then
  echo "needs GNU time (/usr/bin/time -v)" >&2
  exit 2
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export BROK_CONFIG_DIR="$work/config" BROK_MODELS_DIR="$work/models" BROKSPACE_HOME="$work/home" NO_COLOR=1 RUST_LOG=warn

# Deterministic content: functions with a shared vocabulary, about $kib KiB each.
make_workspace() {
  local dir=$1
  mkdir -p "$dir/src"
  awk -v files="$files" -v kib="$kib" -v dir="$dir/src" 'BEGIN {
    split("billing search cache queue index parse render config route store", words, " ")
    for (f = 0; f < files; f++) {
      path = sprintf("%s/mod_%04d.rs", dir, f)
      bytes = 0
      n = 0
      while (bytes < kib * 1024) {
        w = words[(f + n) % 10 + 1]
        line = sprintf("/// Handles %s case %d of module %d.\npub fn handle_%s_%d_%d(input: u32) -> u32 {\n    input + %d\n}\n\n", w, n, f, w, f, n, n)
        printf "%s", line > path
        bytes += length(line)
        n++
      }
      close(path)
    }
  }'
}

for run in $(seq 1 "$runs"); do
  ws="$work/ws-$run"
  # `brok init` indexes what is there, so it runs on an empty folder and the files come after.
  mkdir -p "$ws"
  (cd "$ws" && "$brok" init >/dev/null 2>&1 && "$brok" config set embeddings.enabled false >/dev/null)
  make_workspace "$ws"
  for setting in "$@"; do
    (cd "$ws" && "$brok" config set "${setting%%=*}" "${setting#*=}" >/dev/null)
  done
  if ! (cd "$ws" && /usr/bin/time -v -o "$work/time-$run" "$brok" index >/dev/null 2>"$work/err-$run"); then
    echo "brok index failed: $(cat "$work/err-$run")" >&2
    exit 1
  fi
  awk '
    /Maximum resident set size/ { rss = $NF }
    /Elapsed \(wall clock\)/ { n = split($NF, t, ":"); wall = (n == 3) ? t[1] * 3600 + t[2] * 60 + t[3] : t[1] * 60 + t[2] }
    /User time/ { user = $NF }
    /System time/ { sys = $NF }
    END { printf "peak_kib=%d wall_s=%.2f cpu_s=%.2f\n", rss, wall, user + sys }
  ' "$work/time-$run"
  rm -rf "$ws"
done

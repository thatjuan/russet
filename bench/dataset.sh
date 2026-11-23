#!/usr/bin/env bash
# Fills a mounted APFS volume with the benchmark data set and writes
# bench/dataset.manifest.json (files and bytes per directory). Runs on macOS.
#
#   bench/dataset.sh [--cache <dir>] <mounted volume>
#
# The cache holds the downloaded Silesia corpus between runs.
set -euo pipefail

SILESIA_URL=https://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip
CODECS=(zlib lzvn lzfse lzbitmap)
here=$(cd "$(dirname "$0")" && pwd)
cache=${TMPDIR:-/tmp}/russet-bench-cache

if [[ ${1:-} == --cache ]]; then cache=$2; shift 2; fi
vol=${1:?usage: dataset.sh [--cache <dir>] <mounted volume>}
[[ -d $vol ]] || { echo "dataset.sh: $vol is not a directory" >&2; exit 1; }
for d in seq small tree comp rand; do
  [[ ! -e $vol/$d ]] || { echo "dataset.sh: $vol/$d already exists" >&2; exit 1; }
done

say() { printf '%s %s\n' "$(date +%T)" "$*"; }

# seq/ and rand/: one file of random bytes each.
say "seq: 8 GiB"
mkdir "$vol/seq" "$vol/rand"
dd if=/dev/urandom of="$vol/seq/seq.bin" bs=1m count=8192 status=none
say "rand: 4 GiB"
dd if=/dev/urandom of="$vol/rand/rand.bin" bs=1m count=4096 status=none

# small/: 100,000 files of 4 KiB, 100 per directory. split cuts 400 KiB of
# random bytes into 100 distinct files.
say "small: 100,000 x 4 KiB"
for ((d = 0; d < 1000; d++)); do
  dir=$vol/small/$(printf %03d "$d")
  mkdir -p "$dir"
  head -c $((100 * 4096)) /dev/urandom | split -b 4096 -a 2 - "$dir/f"
done

# tree/: 500,000 empty files, 500 per directory.
say "tree: 500,000 empty files"
for ((d = 0; d < 1000; d++)); do
  dir=$vol/tree/$(printf %03d "$d")
  mkdir -p "$dir"
  (cd "$dir" && touch $(seq -f 'f%03g' 0 499))
done

# comp/<codec>/: the Silesia corpus (about 202 MiB) extracted five times per
# codec with transparent compression forced on every file.
mkdir -p "$cache"
if [[ ! -f $cache/silesia.aar ]]; then
  say "downloading Silesia"
  curl -fsSL -o "$cache/silesia.zip" "$SILESIA_URL"
  rm -rf "$cache/silesia"
  mkdir "$cache/silesia"
  unzip -q "$cache/silesia.zip" -d "$cache/silesia"
  aa archive -d "$cache/silesia" -o "$cache/silesia.aar"
fi
for codec in "${CODECS[@]}"; do
  say "comp/$codec"
  for copy in 1 2 3 4 5; do
    dst=$vol/comp/$codec/$copy
    mkdir -p "$dst"
    aa extract -i "$cache/silesia.aar" -d "$dst" -afsc "$codec" -afsc-all
  done
  # aa stores a file uncompressed when the codec saves nothing; none should be.
  if [[ -n $(find "$vol/comp/$codec" -type f ! -flags compressed -print -quit) ]]; then
    echo "dataset.sh: comp/$codec has files without transparent compression" >&2
    exit 1
  fi
done

# Manifest: regular files and the sum of their logical sizes per directory.
say "manifest"
entry() {
  find "$vol/$1" -type f -print0 | xargs -0 stat -f %z |
    awk -v k="$1" '{ n++; b += $1 } END { printf "  \"%s\": {\"files\": %d, \"bytes\": %.0f}", k, n, b }'
}
{
  echo "{"
  dirs=(seq small tree rand)
  for codec in "${CODECS[@]}"; do dirs+=("comp/$codec"); done
  for i in "${!dirs[@]}"; do
    entry "${dirs[$i]}"
    ((i + 1 < ${#dirs[@]})) && echo "," || echo
  done
  echo "}"
} >"$here/dataset.manifest.json"
say "done: $here/dataset.manifest.json"

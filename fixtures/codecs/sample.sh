#!/bin/sh
# Builds a directory of files that macOS compressed with each codec, for extract.py
# when compressed.img is not at hand: `sample.sh DIR && extract.py DIR fixtures/codecs`.
# macOS only (aa). The files are mixed.bin (a compressible, a random and a short final
# 64 KiB chunk) and small.txt (3000 bytes, stored inline).
set -eu
dir=$1
mkdir -p "$dir/src"
python3 -I - "$dir/src" <<'PY'
import os, random, sys
rng = random.Random(8)
words = ("apfs volume container checkpoint btree extent inode snapshot keybag crypto "
         "chunk fork decmpfs zlib lzvn lzfse lzbitmap the of and a to in is").split()
def text(n):
    out, size = [], 0
    while size < n:
        w = rng.choice(words) + (" " if rng.random() < 0.9 else "\n")
        out.append(w)
        size += len(w)
    return "".join(out).encode()[:n]
d = sys.argv[1]
open(os.path.join(d, "mixed.bin"), "wb").write(text(65536) + rng.randbytes(65536) + text(10000))
open(os.path.join(d, "small.txt"), "wb").write(text(3000))
PY
aa archive -d "$dir/src" -o "$dir/src.aar"
for alg in zlib lzvn lzfse lzbitmap; do
    mkdir -p "$dir/$alg"
    aa extract -i "$dir/src.aar" -d "$dir/$alg" -afsc "$alg" -afsc-all
done
rm -r "$dir/src" "$dir/src.aar"

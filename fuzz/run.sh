#!/bin/sh
# Runs the four decoder fuzz targets in parallel for SECONDS each (default 600), each
# seeded with its codec's vectors from fixtures/codecs. Run on spider:
#   cargo xtask spider -- fuzz/run.sh 600
set -eu
cd "$(dirname "$0")"
seconds=${1:-600}
cargo +nightly fuzz build -O
pids=""
for codec in zlib lzvn lzfse lzbitmap; do
    corpus=corpus/decode_$codec
    mkdir -p "$corpus"
    cp ../fixtures/codecs/"$codec"-*.bin "$corpus"/
    if [ "$codec" = lzbitmap ]; then cp ../fixtures/codecs/libzbitmap/*.bin "$corpus"/; fi
    cargo +nightly fuzz run -O "decode_$codec" "$corpus" -- \
        -max_total_time="$seconds" -rss_limit_mb=2048 >"decode_$codec.log" 2>&1 &
    pids="$pids $!"
done
status=0
for pid in $pids; do wait "$pid" || status=1; done
for codec in zlib lzvn lzfse lzbitmap; do
    echo "== decode_$codec"; tail -n 3 "decode_$codec.log"
done
exit $status

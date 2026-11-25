#!/bin/sh
# Runs fuzz targets in parallel, each for SECONDS with JOBS (default 4) libFuzzer
# workers, every input limited to 2 GiB and 10 seconds. With no target named it runs
# all of them. Run on spider, usually through xtask:
#   cargo xtask fuzz catalog_walk 3600
#   cargo xtask spider -- fuzz/run.sh 600 decode_lzvn decode_zlib
# corpus/<target> keeps what each run finds; the next rsync of xtask leaves it in place.
# A crash, timeout or out-of-memory input lands in artifacts/<target>/ and the run goes
# on; the script fails at the end if any target left one. Logs go to logs/<target>.log.
set -eu
cd "$(dirname "$0")"
seconds=${1:?usage: run.sh SECONDS [TARGET...]}
shift
jobs=${JOBS:-4}
# One rayon thread per worker: the workers already fill the machine.
export RAYON_NUM_THREADS=1
# No sanitizer by default: the parsing crates forbid unsafe code, and ASan's allocator
# made the whole-image targets ten times slower. -rss_limit_mb still catches runaway
# memory. SANITIZER=address brings it back.
sanitizer=${SANITIZER:-none}
[ $# -gt 0 ] || set -- $(cargo +nightly fuzz list)
cargo +nightly fuzz build -O -s "$sanitizer"
mkdir -p logs

# seeds <target>: the read-only seed directories of a target.
seeds() {
    case $1 in
    decode_*) echo "corpus/$1" ;; # seeded by copying, below
    container_open) echo seeds/images ;;
    catalog_walk) echo seeds/images seeds/catalog_walk ;;
    *) echo "seeds/$1" ;;
    esac
}

pids=""
for target; do
    mkdir -p "corpus/$target" "artifacts/$target"
    case $target in
    decode_*)
        codec=${target#decode_}
        cp ../fixtures/codecs/"$codec"-*.bin "corpus/$target"/
        if [ "$codec" = lzbitmap ]; then cp ../fixtures/codecs/libzbitmap/*.bin "corpus/$target"/; fi
        max_len=""
        ;;
    container_open | catalog_walk | unlock) max_len=-max_len=4194304 ;;
    operation_sequence) max_len=-max_len=512 ;;
    *) max_len="" ;;
    esac
    # shellcheck disable=SC2046 # seeds lists directories without spaces
    cargo +nightly fuzz run -O -s "$sanitizer" "$target" "corpus/$target" $(seeds "$target") -- \
        -max_total_time="$seconds" -fork="$jobs" -rss_limit_mb=2048 -malloc_limit_mb=2048 \
        -timeout=10 $max_len -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1 \
        -artifact_prefix="artifacts/$target/" >"logs/$target.log" 2>&1 &
    pids="$pids $!"
done
for pid in $pids; do wait "$pid" || true; done

status=0
for target; do
    found=$(find "artifacts/$target" -type f | wc -l)
    echo "== $target: $found artifacts"
    grep -E '^#[0-9]+' "logs/$target.log" | tail -n 1
    [ "$found" -eq 0 ] || status=1
done
exit $status

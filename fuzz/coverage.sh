#!/bin/sh
# Prints the coverage of russet-core and russet-codecs that each target's corpus and
# seeds reach, as the TOTAL line of llvm-cov's report (regions, functions, lines). Run
# on spider after fuzz/run.sh, with llvm-tools-preview on the nightly toolchain:
#   cargo xtask spider -- fuzz/coverage.sh catalog_walk unlock
set -eu
cd "$(dirname "$0")"
[ $# -gt 0 ] || set -- $(cargo +nightly fuzz list)
bin=$(rustc +nightly --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin
for target; do
    case $target in
    container_open) seeds=seeds/images ;;
    catalog_walk) seeds="seeds/images seeds/catalog_walk" ;;
    decode_*) seeds="" ;;
    *) seeds=seeds/$target ;;
    esac
    # shellcheck disable=SC2086 # seed directories have no spaces
    cargo +nightly fuzz coverage "$target" "corpus/$target" $seeds >"logs/$target.coverage.log" 2>&1
    printf '%s: ' "$target"
    "$bin/llvm-cov" report \
        "target/x86_64-unknown-linux-gnu/coverage/x86_64-unknown-linux-gnu/release/$target" \
        -instr-profile="coverage/$target/coverage.profdata" \
        -ignore-filename-regex='/(\.cargo|rustc|fuzz)/' | tail -n 1
done

#!/usr/bin/env bash
# Three interleaved rounds of before (main c43beff, glibc release build) and after (the
# static release archive), all workloads on both images; then pools the runs into
# before-<image>.json and after-<image>.json. Expects ~/bench-17/main to hold main's
# tree with `cargo build --release` done, and ~/bench-17/after the unpacked archive.
set -u
b=$HOME/bench-17
m=$b/main/bench/results/2026-11-23-russet/measure.sh
for r in 1 2 3; do
  sudo "$m" "$b/main/bench" "$b/main/target/release/russet" "before-r$r" "$b/out2"
  sudo "$m" "$b/main/bench" "$b/after/russet-0.1.0-x86_64-unknown-linux-gnu/russet" "after-r$r" "$b/out2"
done
sudo python3 - "$b/out2" <<"PY"
import json, sys
out = sys.argv[1]
for name in ("before", "after"):
    for image in ("plain", "enc"):
        parts = [json.load(open(f"{out}/{name}-r{r}-{image}.json")) for r in (1, 2, 3)]
        merged = dict(parts[0])
        merged["label"] = f"russet {name} {image}"
        merged["runs"] = [run for p in parts for run in p["runs"]]
        json.dump(merged, open(f"{out}/{name}-{image}.json", "w"), indent=1)
PY

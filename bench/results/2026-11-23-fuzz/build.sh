#!/usr/bin/env bash
# Builds the two russet binaries of the before/after bench for #15 on spider: main at
# 410a044 and this branch. Run from ~/bench-15 after copying both trees there, from the
# Mac:
#   cargo xtask spider -- true
#   git archive 410a044 | ssh user@spider 'mkdir -p ~/bench-15/src-main && tar -x -C ~/bench-15/src-main'
set -euo pipefail
cd ~/bench-15
export PATH=$HOME/.cargo/bin:$PATH
(cd src-main && cargo build -q --release -p russet)
(cd ~/build/apfs-linux/thatjuan/issue-15 && cargo build -q --release -p russet)
mkdir -p before after
cp src-main/target/release/russet before/russet
cp ~/build/apfs-linux/thatjuan/issue-15/target/release/russet after/russet

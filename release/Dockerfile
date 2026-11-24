# The build environment of `cargo xtask release`: Rust 1.98.1 on Debian 13, pinned by
# digest, with the two musl targets and llvm-objcopy. musl-tools is there only for the
# C code of criterion's dependencies, so that the benchmarks build for musl too.
FROM rust:1.98.1-slim-trixie@sha256:4cd829461bd5c4d511c32e269da9cb8929223b666519d8004e35fc8d1d771ab7
RUN rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
 && rustup component add llvm-tools \
 && apt-get update && apt-get install -y --no-install-recommends musl-tools \
 && rm -rf /var/lib/apt/lists/*

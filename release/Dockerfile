# The build environment of `cargo xtask release`: Rust 1.98.1 on Debian 13, pinned by
# digest, with the aarch64 target, llvm-objcopy, the components rust-toolchain.toml
# names, and Debian's aarch64 cross compiler and C library at pinned versions. The
# x86_64 C library comes with the base image.
FROM rust:1.98.1-slim-trixie@sha256:4cd829461bd5c4d511c32e269da9cb8929223b666519d8004e35fc8d1d771ab7
RUN rustup target add aarch64-unknown-linux-gnu \
 && rustup component add llvm-tools clippy rustfmt \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      gcc-aarch64-linux-gnu=4:14.2.0-1 libc6-dev-arm64-cross=2.41-11cross1 \
 && rm -rf /var/lib/apt/lists/*

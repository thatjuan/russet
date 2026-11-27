#!/bin/sh
# Builds the release archives inside the image of release/Dockerfile. Run by
# `cargo xtask release`, which mounts the source read-only at /src and the output
# directory at /dist:
#
#   build.sh <version>
#
# For each target: a static binary from the `dist` profile, linked against glibc with
# `crt-static` (musl's allocator and memcpy cost a quarter of the speed on compressed
# reads; see bench/results/2026-11-24-release.md), its symbols split into
# dist/russet-<version>-<target>.debug, and dist/russet-<version>-<target>.tar.gz
# with the stripped binary, LICENSE, THIRD-PARTY-NOTICES.md and README.md, plus its
# .sha256; then dist/install.sh, scripts/install.sh with the version filled in.
# Paths are fixed inside the container and remapped, and the archive's times come
# from SOURCE_DATE_EPOCH, so the same commit gives the same bytes.
set -eu
version=$1
: "${SOURCE_DATE_EPOCH:?set it to the commit time}"
cd /src
objcopy="$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/llvm-objcopy"
export RUSTFLAGS="-C target-feature=+crt-static --remap-path-prefix=/src=. --remap-path-prefix=$CARGO_HOME=/cargo"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
stage=$(mktemp -d)

for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
    cargo build --locked --profile dist -p russet --target "$target"
    name=russet-$version-$target
    mkdir "$stage/$name"
    cd /dist
    rm -f "$name.debug"
    "$objcopy" --only-keep-debug "$CARGO_TARGET_DIR/$target/dist/russet" "$name.debug"
    "$objcopy" --strip-all --add-gnu-debuglink="$name.debug" \
        "$CARGO_TARGET_DIR/$target/dist/russet" "$stage/$name/russet"
    cp /src/LICENSE /src/THIRD-PARTY-NOTICES.md /src/README.md "$stage/$name/"
    chmod 0755 "$stage/$name/russet"
    chmod 0644 "$stage/$name"/*.md "$stage/$name/LICENSE"
    tar -C "$stage" --sort=name --owner=0 --group=0 --numeric-owner \
        --mtime="@$SOURCE_DATE_EPOCH" -cf - "$name" | gzip -9n >"$name.tar.gz"
    sha256sum "$name.tar.gz" >"$name.tar.gz.sha256"
    chown "${HOST_UID:-0}:${HOST_GID:-0}" "$name.debug" "$name.tar.gz" "$name.tar.gz.sha256"
    cd /src
done
sed "s/@VERSION@/$version/" /src/scripts/install.sh >/dist/install.sh
chmod 0755 /dist/install.sh
chown "${HOST_UID:-0}:${HOST_GID:-0}" /dist/install.sh
cat /dist/*.sha256

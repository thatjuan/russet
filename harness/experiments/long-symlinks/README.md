# Long symlink targets

The native run tries targets 1,023, 1,024, 2,000, 3,803 and 4,095 bytes long on
a disposable copy of `plain-cs-100`. The probes use images with the targets
stored as embedded attributes or, for 4,095 bytes, as an attribute stream.
Each target uses leading `./`
components to point to the fixture's `files/size-0`. The guest checks with
`fsck_apfs -n -W`, calls `readlink` with an 8 KiB buffer, and runs the macOS
`readlink` and `stat -L` utilities.

On Linux, generate the embedded probes from the repository root.

```sh
export RUSSET_LONG_SYMLINKS="$PWD/target/harness/long-symlinks-input"
cargo test -p russet-write --lib long_symlink_census_images -- --ignored
gzip -dc fixtures/out/plain-cs-100.img.gz > "$RUSSET_LONG_SYMLINKS/native.img"
```

Run both modes from a checkout with access to the macOS harness and the images.
Use `host:main-mac`, `russet-macos27` or `russet-macos26` for `mac`.

```sh
harness/locked.sh --target "$mac" harness/experiments/long-symlinks/run.sh \
    "$mac" native "$RUSSET_LONG_SYMLINKS/native.img"
harness/locked.sh --target "$mac" harness/experiments/long-symlinks/run.sh \
    "$mac" probe "$RUSSET_LONG_SYMLINKS"/embedded-*.img "$RUSSET_LONG_SYMLINKS"/streamed-*.img
```

Results go in `target/harness/long-symlinks/$mac/`. Compare the `native.img`
returned there with the input `native.img` using `russet census --json` to see
the attribute length and flags. The [symlink census](../../../docs/format/census/symlink.md)
summarizes the observations.

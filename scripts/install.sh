#!/usr/bin/env bash
# Installs russet from its GitHub release on Linux, through an authenticated gh:
#
#   gh release download -R thatjuan/russet -p install.sh -O - | bash
#
# `cargo xtask release` copies this script to dist/ with the release's version in place
# of @VERSION@, so it installs the archive of the release it is attached to.
set -euo pipefail

repo=thatjuan/russet
version=@VERSION@
tag=v$version

if [[ $(uname -s) != Linux ]]; then
    echo "russet: runs on Linux only" >&2
    exit 1
fi
case $(uname -m) in
    x86_64) target=x86_64-unknown-linux-gnu ;;
    aarch64) target=aarch64-unknown-linux-gnu ;;
    *) echo "russet: no build for $(uname -m)" >&2; exit 1 ;;
esac
name=russet-$version-$target

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gh release download "$tag" -R "$repo" -D "$work" -p "$name.tar.gz" -p "$name.tar.gz.sha256"
(cd "$work" && sha256sum --quiet -c "$name.tar.gz.sha256")
tar -xzf "$work/$name.tar.gz" -C "$work"
sudo install -m 0755 "$work/$name/russet" /usr/local/bin/russet

/usr/local/bin/russet --version
if ! command -v fusermount3 >/dev/null; then
    echo "russet needs fusermount3 to mount. Install it with: sudo apt install fuse3"
fi
echo "Release notes: https://github.com/$repo/releases/tag/$tag"

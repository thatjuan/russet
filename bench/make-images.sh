#!/usr/bin/env bash
# Builds the two 24 GB benchmark images on macOS and fills each with dataset.sh:
# bench-plain.img (unencrypted volume "bench") and bench-enc.img (volume
# "bench-enc" encrypted with the passphrase "bench-passphrase").
#
#   bench/make-images.sh <output dir>
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: make-images.sh <output dir>}
mnt=$(mktemp -d)  # mount points stay off the output dir, which may be a network share
mkdir -p "$out"

# Attaches image $1 at mount point $2 and prints its whole-disk device.
attach() {
  diskutil image attach --nobrowse --mountPoint "$2" "$1" | awk 'NR == 1 { print $1 }'
}

say() { printf '%s %s\n' "$(date +%T)" "$*"; }

say "bench-plain.img"
diskutil image create blank --format RAW --size 24g --fs APFS --volumeName bench "$out/bench-plain.img"
disk=$(attach "$out/bench-plain.img" "$mnt/plain")
mdutil -i off "$mnt/plain" >/dev/null 2>&1 || true
"$here/dataset.sh" --cache "$out/cache" "$mnt/plain"
cp "$here/dataset.manifest.json" "$out/manifest-plain.json"
diskutil eject "$disk"

say "bench-enc.img"
diskutil image create blank --format RAW --size 24g --fs APFS --volumeName default "$out/bench-enc.img"
disk=$(attach "$out/bench-enc.img" "$mnt/default")
container=$(diskutil info -plist "$mnt/default" | plutil -extract APFSContainerReference raw -)
default_vol=$(diskutil info -plist "$mnt/default" | plutil -extract DeviceIdentifier raw -)
diskutil apfs addVolume "$container" APFS bench-enc -passphrase bench-passphrase
diskutil apfs deleteVolume "$default_vol"
enc_mnt=$(diskutil info -plist bench-enc | plutil -extract MountPoint raw -)
mdutil -i off "$enc_mnt" >/dev/null 2>&1 || true
"$here/dataset.sh" --cache "$out/cache" "$enc_mnt"
diskutil eject "$disk"

# Both volumes hold the same names and sizes, so their manifests must match.
cmp "$out/manifest-plain.json" "$here/dataset.manifest.json"
rm "$out/manifest-plain.json"
say "done"

#!/bin/bash
# Check russet info against a GPT image and its read-only macOS device nodes.
# Run under harness/locked.sh for the host or VM being tested.
set -euo pipefail
[[ $# -eq 2 && $(uname -s) == Darwin ]] || {
    echo "usage on macOS: macos-device.sh <russet binary> <gpt.img.gz>" >&2
    exit 2
}
russet=$1
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-device.XXXXXX")
disk=
cleanup() {
    if [[ -n $disk ]]; then hdiutil detach "$disk"; fi
    rm -rf "$work"
}
trap cleanup EXIT

image="$work/gpt.img"
gzip -dc "$2" >"$image"
"$russet" info "$image" | sed '/^  writable: /d' >"$work/expected"
hdiutil attach -readonly -nomount -nobrowse -noautofsck -plist "$image" >"$work/attach.plist"
# The fixture's first entry is the image's whole disk and its APFS partition is slice 1.
whole=$(/usr/libexec/PlistBuddy -c 'Print :system-entities:0:dev-entry' "$work/attach.plist")
[[ $whole =~ ^/dev/disk[0-9]+$ ]]
disk=$whole
partition=$(/usr/libexec/PlistBuddy -c 'Print :system-entities:1:dev-entry' "$work/attach.plist")
[[ $partition == "${disk}s1" ]]

for node in "$disk" "$partition" "/dev/r${disk#/dev/}" "/dev/r${partition#/dev/}"; do
    "$russet" info "$node" >"$work/actual"
    grep -q '^  writable: no (the target is a block device;' "$work/actual"
    grep -q 'read-write access requires an image file on macOS' "$work/actual"
    sed '/^  writable: /d' "$work/actual" | diff -u "$work/expected" -
    echo "$node: matches the image and is read-only"
done

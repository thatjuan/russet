#!/bin/bash
# Builds the 2 MiB fuzzing seed images into fuzz/seeds/images/, as the normal user.
#
#   fixtures/make.sh tiny
#
# Three containers, each holding one file per feature the reader decodes: tiny-ci
# (case-insensitive), tiny-cs (case-sensitive) and tiny-enc (encrypted, passphrase
# tiny-passphrase). A 1 MiB container mounts, but macOS refuses to write to it. The
# images stay uncompressed, since libFuzzer reads its seeds as they are.
# `cargo run -p russet-core --example fuzz-seeds` cuts the other targets' seeds from them.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$here/lib.sh"
seeds=$here/../fuzz/seeds/images
passphrase=tiny-passphrase

# fill <root>: a plain file, one with extents, a compressed file inline and one with
# its chunks in the resource fork, small and stream attributes, a symlink and a
# directory of 50 entries.
fill() {
	local root=$1 src=$work/src i
	printf 'hello\n' >"$root/plain.txt"
	python3 -c 'import random, sys; sys.stdout.buffer.write(random.Random("tiny").randbytes(20000))' >"$root/extents.bin"
	mkdir -p "$src"
	python3 -c 'print("apfs fuzz seed " * 200)' >"$src/inline.txt"
	python3 -c 'print("\n".join(f"line {i} of a compressed fork" for i in range(5000)))' >"$src/fork.txt"
	ditto --hfsCompression "$src" "$root/compressed"
	xattr -w user.small value "$root/plain.txt"
	xattr -w user.stream "$(python3 -c 'print("x" * 5000)')" "$root/plain.txt"
	ln -s plain.txt "$root/link"
	mkdir "$root/dir"
	for i in $(seq 50); do printf '%s\n' "$i" >"$root/dir/entry-$i"; done
}

# tiny <name> <personality> <volname> [addVolume options]
tiny() {
	local name=$1 personality=$2 volname=$3 img=$work/$1.dmg root=$mnt/$1
	shift 3
	say "$name"
	udif 2m Scratch "$img"
	attach "$img"
	replace_volume "$personality" "$volname" "$@"
	mkdir -p "$root"
	if [[ $# -gt 0 ]]; then
		diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -mountpoint "$root" >/dev/null
	else
		mount_rw "$root"
	fi
	fill "$root"
	detach
	check_raw "$name" "$img" 32
	attach -readonly "$img"
	if [[ $# -gt 0 ]]; then
		diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -nomount >/dev/null
	fi
	fsck_apfs -n -l "$container" >/dev/null 2>&1 || fail "$name: fsck_apfs failed"
	detach
	cp "$img" "$seeds/$name.img"
}

mkdir -p "$seeds"
tiny tiny-ci APFS TinyCI
tiny tiny-cs APFSX TinyCS
tiny tiny-enc APFS TinyEnc -passphrase "$passphrase"
ls -l "$seeds"

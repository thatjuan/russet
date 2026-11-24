#!/bin/bash
# Writes the manifests of the committed images again with the current manifest.py,
# without changing the images, and checks that every field the old manifest had is
# unchanged.
#
#   fixtures/rewalk.sh all | <name>...
#
# Each image is unpacked into a temporary directory, attached read-only, unlocked
# with the passphrase its manifest records, mounted read-only with owners on and
# walked. multi gives one manifest per volume. As the normal user.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
all=(plain-ci plain-cs gpt enc-new enc-rolled compressed multi)
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$here/lib.sh"

# field <manifest> <python expression on m>: a value from a manifest.
field() { python3 -c 'import json, sys; m = json.load(open(sys.argv[1])); v = eval(sys.argv[2]); print("" if v is None else v)' "$1" "$2"; }

# unpack <gz> <image>: gunzip, leaving zero-filled megabytes as holes (multi is
# 1.2 GiB, nearly all of it zeros).
unpack() {
	python3 - "$1" "$2" <<-'PY'
		import gzip, sys
		with gzip.open(sys.argv[1]) as src, open(sys.argv[2], "wb") as dst:
		    while chunk := src.read(1 << 20):
		        if chunk.count(0) == len(chunk):
		            dst.seek(len(chunk), 1)
		        else:
		            dst.write(chunk)
		    dst.truncate()
	PY
}

# rewalk_volume <name> <manifest label> <volume device> <mount point>
rewalk_volume() {
	local name=$1 json=$out/$2.manifest.json dev=$3 root=$4 passphrase
	passphrase=$(field "$json" 'm["volume"]["passphrase"]')
	if [[ -n $passphrase ]]; then
		diskutil apfs unlockVolume "$dev" -user disk -passphrase "$passphrase" -nomount >/dev/null
	fi
	mount_ro "$root" "$dev"
	python3 "$here/manifest.py" --image "$name" --root "$root" --device "$dev" \
		--container-offset "$(field "$json" 'm["container_offset"]')" \
		${passphrase:+--passphrase "$passphrase"} -o "$work/new.json"
	python3 - "$json" "$work/new.json" <<-'PY'
		import json, sys
		old, new = (json.load(open(p)) for p in sys.argv[1:])
		for key in old:
		    if key != "entries" and old[key] != new[key]:
		        sys.exit(f"{sys.argv[1]}: {key} changed")
		if [e["path"] for e in old["entries"]] != [e["path"] for e in new["entries"]]:
		    sys.exit(f"{sys.argv[1]}: the paths changed")
		for a, b in zip(old["entries"], new["entries"]):
		    changed = [k for k in a if a[k] != b[k]]
		    if changed:
		        sys.exit(f"{sys.argv[1]}: {a['path']}: {changed} changed")
	PY
	mv "$work/new.json" "$json"
}

rewalk() {
	local name=$1 img raw=()
	say "$name"
	case $name in
	gpt | multi) img=$work/$name.img raw=(-imagekey diskimage-class=CRawDiskImage) ;;
	*) img=$work/$name.dmg ;;
	esac
	unpack "$out/$name.img.gz" "$img"
	attach -readonly ${raw[@]+"${raw[@]}"} "$img"
	if [[ $name == multi ]]; then
		local dev label
		for dev in "${volumes[@]}"; do
			case $(diskutil info "$dev" | sed -n 's/^ *Volume Name: *//p') in
			MultiCI) label=ci ;; MultiCS) label=cs ;; MultiEnc) label=enc ;;
			*) fail "multi: unexpected volume on $dev" ;;
			esac
			rewalk_volume multi "multi.$label" "$dev" "$mnt/$label"
		done
	else
		rewalk_volume "$name" "$name" "$volume" "$mnt/$name"
	fi
	detach
	rm "$img"
}

[[ $# -gt 0 ]] || fail "usage: rewalk.sh all | <name>... (images: ${all[*]})"
[[ $1 == all ]] && set -- "${all[@]}"
for name in "$@"; do rewalk "$name"; done

#!/bin/bash
# Run under locked.sh --target <target>. The image names in probe mode end in their
# target length, e.g. embedded-1024.img. Native mode takes one unmodified fixture.
set -euo pipefail
[[ $# -ge 3 ]] || { echo "usage: run.sh <target> <native|probe> <image>..." >&2; exit 2; }
target=$1 mode=$2
shift 2
[[ $mode == native || $mode == probe ]] || { echo "unknown mode: $mode" >&2; exit 2; }
harness=$(cd "$(dirname "$0")/../.." && pwd)
out=$harness/../target/harness/long-symlinks/$target
mkdir -p "$out"
# shellcheck source-path=SCRIPTDIR source=../../lock.sh
source "$harness/lock.sh"
harness_lock_for "$target" long-symlinks "$mode"
"$harness/vm.sh" revert "$target"
trap '"$harness/vm.sh" stop "$target"' EXIT
for image in "$@"; do
	guest_image=$("$harness/vm.sh" push "$target" "$image")
	name=$(basename "$image" .img)
	if [[ $mode == native ]]; then
		"$harness/vm.sh" run "$target" bash harness/long-symlink.sh "$mode" "$guest_image" |
			tee "$out/$name.native.txt"
		"$harness/vm.sh" pull "$target" "$guest_image" "$out"
	else
		"$harness/vm.sh" run "$target" bash harness/long-symlink.sh "$mode" "$guest_image" "${name##*-}" |
			tee "$out/$name.txt"
	fi
done

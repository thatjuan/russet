#!/bin/bash
# run.sh <suite> [<argument>...]: inside the suites image (harness/suites.sh), build russet
# and run one external suite through a read-write russet mount of a copy of a fixture.
#
#   fsx <fixture> <seconds> [<seed>]   fsx for <seconds>, on one file, with every operation
#                                      the mount offers and a full read-back after each
#   pjdfstest <fixture> <expected> [<dir>...]
#                                      harness/pjdfstest.sh, against <expected>, on <dir>s of
#                                      pjdfstest's tests (default all)
#   fstests <fixture> <check arguments...>
#                                      xfstests' check, FSTYP fuse.russet, on a test device
#                                      that is the copy; e.g. -g generic/quick
#
# Afterwards `russet check` must find nothing in the copy. Results go to
# target/suites/<suite>-<fixture>/ in the repository. Exits 1 if the suite fails.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
[[ $# -ge 2 ]] || { sed -n '2,15p' "$0" >&2; exit 2; }
suite=$1 fixture=$2
shift 2
out=$root/target/suites/$suite-$fixture
rm -rf "$out"
mkdir -p "$out"
work=$(mktemp -d)
# The suites' other users must reach the mount below it.
chmod 755 "$work"
image=$work/$fixture.img

cargo build -q --release -p russet --manifest-path "$root/Cargo.toml"
install "${CARGO_TARGET_DIR:-$root/target}/release/russet" /usr/local/bin/russet
# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
gzip -dc "$root/fixtures/out/$fixture.img.gz" | cp --sparse=always /dev/stdin "$image"
passphrase=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' \
	"$root/fixtures/out/$fixture.manifest.json")
secret=()
if [[ -n $passphrase ]]; then
	printf '%s\n' "$passphrase" >"$work/passphrase"
	secret=(--passphrase-file "$work/passphrase")
fi
mnt=$work/mnt
mkdir "$mnt"
status=0

case $suite in
fsx)
	seconds=$1 seed=${2:-$RANDOM}
	russet mount --read-write=require "${secret[@]+"${secret[@]}"}" "$image" "$mnt"
	# The mount offers no fallocate mode, clone, dedupe, copy or exchange range, atomic
	# or dontcache I/O, or writable mmap: those operations are off. -X reads the whole
	# file back after every operation.
	/opt/xfstests/ltp/fsx -a -F -H -z -Y -C -I -J -B -E -0 -K -T -u -R -W -X -q \
		-S "$seed" -P "$out" --duration="$seconds" "$mnt/fsx-file" >"$out/fsx.txt" 2>&1 || status=1
	russet unmount "$mnt"
	tail -3 "$out/fsx.txt"
	echo "fsx seed $seed for ${seconds}s on $fixture: exit $status"
	;;
pjdfstest)
	expected=$1
	shift
	PJDFSTEST_SRC=/opt/pjdfstest RUSSET_BIN=/usr/local/bin/russet RUSSET_PJD_FIXTURE=$fixture \
		RUSSET_PJD_EXPECTED=$root/$expected RUSSET_PJD_OUT=$out "$root/harness/pjdfstest.sh" "$@" ||
		status=1
	;;
fstests)
	# fstests mounts with `mount -t fuse.russet <image> <dir>`, which calls this helper,
	# with stored owners as on macOS, and unmounts through umount.sh.
	cat >/sbin/mount.fuse.russet <<-'HELPER'
		#!/bin/sh
		exec /usr/local/bin/russet mount --read-write=require --allow-other --owner=disk "$1" "$2" 2>>/tmp/russet-mount.log
	HELPER
	chmod +x /sbin/mount.fuse.russet
	mkdir -p "$work/test"
	cat >/opt/xfstests/local.config <<-CONFIG
		export FSTYP=fuse
		export FUSE_SUBTYP=.russet
		export TEST_DEV=$image
		export TEST_DIR=$work/test
		export RESULT_BASE=$out/results
		export UMOUNT_PROG=$root/harness/suites/umount.sh
	CONFIG
	# check runs from /opt/xfstests, where a relative exclusion file would not be found.
	args=()
	while (($#)); do
		case $1 in
		-E | -X) args+=("$1" "$(realpath "$2")") && shift 2 ;;
		*) args+=("$1") && shift ;;
		esac
	done
	(cd /opt/xfstests && ./check "${args[@]}") >"$out/check.txt" 2>&1 || status=1
	grep -E '^(Ran|Not run|Failures|Passed)' "$out/check.txt" || tail -5 "$out/check.txt"
	if mountpoint -q "$work/test"; then russet unmount "$work/test"; fi
	;;
*) echo "run.sh: unknown suite $suite" >&2; exit 2 ;;
esac
russet check "${secret[@]+"${secret[@]}"}" "$image" | tee "$out/russet-check.txt" || status=1
[[ -z ${HOST_UID:-} ]] || chown -R "$HOST_UID" "$out"
rm -rf "$work"
exit $status

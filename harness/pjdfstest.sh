#!/bin/bash
# pjdfstest.sh [<dir>...]: run pjdfstest's tests in <dir>s of its tests/ (default unlink and
# rmdir, the parts step C supports) through a read-write russet mount of a copy of a
# fixture, on spider. For the step C gate (#82).
#
#   harness/pjdfstest.sh
#   RUSSET_PJD_FIXTURE=plain-cs-100 harness/pjdfstest.sh unlink rmdir
#   RUSSET_PJD_OWNER=disk harness/pjdfstest.sh rename link chmod chown utimensat
#
# The first run clones pjdfstest at $rev into target/pjdfstest/src and builds it,
# statically, in a debian:13 container, since spider has no autotools. The tests need
# root: russet mounts the copy as root with --allow-other, so that the tests' other users
# reach it, and prove runs them as root from a fresh directory in the mount, with
# --owner=$RUSSET_PJD_OWNER (default mounter; the step D groups need disk, which stores the
# owners the tests set). Afterwards russet unmounts, and `russet check` must find nothing in
# the image.
#
# Some assertions fail because the mount does not offer what they use, such as an
# owner stored without --owner=disk. harness/pjdfstest-expected.txt lists those failures, as
# "<test file> <assertion number>", each with its reason; the run fails if any other
# assertion fails, or a listed one passes. Results go to target/pjdfstest/<fixture>/:
# prove's verbose output (prove.txt), the failing assertions (failed.txt) and those
# that differ from the list (unexpected.txt). RUSSET_BIN names the russet binary (default
# target/release/russet), RUSSET_PJD_EXPECTED another list, RUSSET_PJD_OUT another results
# directory, and PJDFSTEST_SRC a pjdfstest already built at $rev, as the suites image has
# (harness/suites.sh). The <dir> `all` runs every directory of tests/. An encrypted
# fixture is unlocked with the passphrase its manifest records.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
rev=85a8aea9e685999ef0540392fd80535f873d7ff7
fixture=${RUSSET_PJD_FIXTURE:-plain-ci}
owner=${RUSSET_PJD_OWNER:-mounter}
russet=$(realpath "${RUSSET_BIN:-$root/target/release/russet}")
src=${PJDFSTEST_SRC:-$root/target/pjdfstest/src}
out=${RUSSET_PJD_OUT:-$root/target/pjdfstest/$fixture}
expected_list=${RUSSET_PJD_EXPECTED:-$here/pjdfstest-expected.txt}
[[ $# -gt 0 ]] || set -- unlink rmdir
if [[ $* == all ]]; then
	# shellcheck disable=SC2046 # one directory per word
	set -- $(cd "$src/tests" && find . -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
fi

if [[ ! -x $src/pjdfstest ]]; then
	rm -rf "$src"
	git clone -q https://github.com/pjd/pjdfstest "$src"
	git -C "$src" checkout -q "$rev"
	docker run --rm -v "$src:/src" -w /src debian:13 sh -c "
		apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq autoconf automake gcc make >/dev/null &&
		autoreconf -ifs >/dev/null 2>&1 && ./configure -q && make -s LDFLAGS=-static &&
		chown -R $(id -u):$(id -g) /src"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/russet-pjd.XXXXXX")
mnt=$work/mnt
image=$work/$fixture.img
mkdir "$mnt"
cleanup() {
	if mountpoint -q "$mnt"; then sudo fusermount3 -u -z "$mnt" 2>/dev/null || true; fi
	sudo rm -rf "$work"
}
trap cleanup EXIT
# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
gzip -dc "$root/fixtures/out/$fixture.img.gz" | cp --sparse=always /dev/stdin "$image"
passphrase=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' \
	"$root/fixtures/out/$fixture.manifest.json")
secret=()
if [[ -n $passphrase ]]; then
	printf '%s\n' "$passphrase" >"$work/passphrase"
	secret=(--passphrase-file "$work/passphrase")
fi

sudo "$russet" mount --read-write=require --allow-other --owner="$owner" "${secret[@]+"${secret[@]}"}" "$image" "$mnt" 2>"$work/mount.err" ||
	{ cat "$work/mount.err" >&2; exit 1; }
sudo mkdir "$mnt/pjdfstest"
mkdir -p "$out"
dirs=()
for dir in "$@"; do dirs+=("$src/tests/$dir"); done
# prove exits non-zero when any assertion fails; the list decides.
(cd "$mnt/pjdfstest" && sudo prove -rv "${dirs[@]}") >"$out/prove.txt" 2>&1 || true
sudo "$russet" unmount "$mnt"
"$russet" check "${secret[@]+"${secret[@]}"}" "$image"

# "<file> <n>" for each failing assertion, the file relative to tests/.
python3 - "$out/prove.txt" "$src/tests/" >"$out/failed.txt" <<'PY'
import re, sys
current = None
for line in open(sys.argv[1], errors="replace"):
    if line.startswith(sys.argv[2]):
        current = line.split(" ", 1)[0][len(sys.argv[2]):]
    m = re.match(r"not ok (\d+)", line)
    # prove itself passes the TODO assertions, which POSIX leaves open.
    if m and current and "# TODO" not in line:
        print(current, m.group(1))
PY
# Only the listed failures of the groups run.
{ grep -vE '^\s*(#|$)' "$expected_list" || true; } |
	awk -v groups="$*" 'BEGIN { n = split(groups, g, " "); for (i = 1; i <= n; i++) run[g[i]] = 1 }
		{ split($1, part, "/"); if (part[1] in run) print $1, $2 }' | sort >"$work/expected"
sort "$out/failed.txt" >"$work/failed"
comm -3 "$work/expected" "$work/failed" | sed 's/^\t/failed, not listed: /; t; s/^/listed, passed: /' >"$out/unexpected.txt"
summary=$(grep -E '^(Files=|Result:)' "$out/prove.txt" | tr '\n' ' ')
echo "pjdfstest $* on $fixture: $(wc -l <"$out/failed.txt") assertions failed, $(wc -l <"$out/unexpected.txt") unexpectedly; $summary"
if [[ -s $out/unexpected.txt ]]; then
	cat "$out/unexpected.txt"
	exit 1
fi

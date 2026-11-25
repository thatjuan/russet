#!/bin/bash
# host.sh [<host>]: run the acceptance experiment's macOS half on a Mac host (default
# user@main-mac) as its user, without sudo, from spider, under the harness lock:
#
#   harness/locked.sh harness/experiments/acceptance/host.sh
#
# For a Mac that is someone's own machine: everything happens in a fresh run folder under
# /Volumes/ExtendedStorage/development/russet-harness/ on it, which is deleted at the end,
# also after a failure; guest.sh attaches only the images in that folder and detaches them.
# It needs the variants run.sh made in target/experiments/acceptance/variants/, and writes
# the host's results to target/experiments/acceptance/<host name>/, then results/<host
# name>.txt and .json with analyze.py.
set -euo pipefail
PATH=$PATH:$HOME/.cargo/bin

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
host=${1:-user@main-mac}
name=${host#*@}
work=$root/target/experiments/acceptance
out=$work/$name
bin=$root/target/debug
variants=(base noblock0 nostamp many split single empty emptied)
to_host=(ssh -o BatchMode=yes -o IdentitiesOnly=yes -i "$HOME/.ssh/russet-harness" "$host")

# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock_for host:main-mac "$@"

"${to_host[@]}" 'mount | grep -q " on /Volumes/ExtendedStorage "' || {
	echo "host.sh: ExtendedStorage is not mounted on $host" >&2
	exit 1
}
run=/Volumes/ExtendedStorage/development/russet-harness/acceptance-$(date -u +%Y%m%dT%H%M%S)-$$
rm -rf "$out"
mkdir -p "$out"
"${to_host[@]}" mkdir -p "$run"
# Whatever happens, bring back what the host wrote, then delete the run folder.
finish() {
	"${to_host[@]}" "[ -d $run/out ] && tar -C $run/out -czf - ." | tar -C "$out" -xmzf - 2>/dev/null || true
	"${to_host[@]}" rm -rf "$run"
}
trap finish EXIT
on_host() { "${to_host[@]}" "RUN=$run bash $run/guest.sh $(printf '%q ' "$@")"; }
push() { tar -C "$(dirname "$1")" -cSf - "$(basename "$1")" | "${to_host[@]}" "tar -C $run -xf -"; }

push "$here/guest.sh"
for v in "${variants[@]}"; do
	echo "$name: $v"
	push "$work/variants/$v.img"
	on_host "$run/$v.img" "$v"
done
echo "$name: events"
cp "$work/plain-ci.img" "$out/events-src.img"
push "$out/events-src.img"
on_host "$run/events-src.img" events-src prep
"${to_host[@]}" "tar -C $run -cf - events-src.img" | tar -C "$out" -xf -
cp "$out/events-src.img" "$out/events-control.img"
cp "$out/events-src.img" "$out/events.img"
"$bin/accept" "$out/events.img" base >"$out/events.accept.txt"
"$bin/russet" check "$out/events.img" >"$out/events.check.txt" || true
push "$out/events.img"
on_host "$run/events.img" events events
echo "$name: events-control"
push "$out/events-control.img"
on_host "$run/events-control.img" events-control events
finish
trap - EXIT
python3 "$here/analyze.py" "$work" "$name" "$here/results/$name"

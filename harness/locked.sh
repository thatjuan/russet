#!/bin/bash
# locked.sh [--wait SECONDS] [--target TARGET]... <command...>: run a command under the
# harness locks of the targets it uses (every target when none is named), for a run made
# of several vm.sh calls. See lock.sh.
#
#   harness/locked.sh --wait 600 harness/experiments/commit-order/run.sh
#   harness/locked.sh --target host:main-mac harness/roundtrip.sh <image> <manifest> host:main-mac
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
usage() {
	echo "usage: locked.sh [--wait SECONDS] [--target TARGET]... <command...>" >&2
	exit 2
}
targets=""
while [[ $# -gt 0 ]]; do
	case $1 in
	--wait)
		[[ $# -ge 2 ]] || usage
		export RUSSET_HARNESS_WAIT=$2
		shift 2
		;;
	--target)
		[[ $# -ge 2 ]] || usage
		targets+=" $2"
		shift 2
		;;
	*) break ;;
	esac
done
[[ $# -gt 0 ]] || usage
# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "${targets:-$harness_targets}" "$@"
"$@"

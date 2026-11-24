#!/bin/bash
# locked.sh [--wait SECONDS] <command...>: run a command under the harness lock, for an
# experiment made of several vm.sh calls. See lock.sh.
#
#   harness/locked.sh --wait 600 harness/experiments/commit-order/run.sh
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
if [[ ${1:-} == --wait ]]; then
	RUSSET_HARNESS_WAIT=${2:?usage: locked.sh [--wait SECONDS] <command...>}
	export RUSSET_HARNESS_WAIT
	shift 2
fi
[[ $# -gt 0 ]] || {
	echo "usage: locked.sh [--wait SECONDS] <command...>" >&2
	exit 2
}
# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock "$@"
"$@"

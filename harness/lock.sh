# shellcheck shell=bash
# The harness locks: one run at a time on each target, since a run reverts the VMs it uses
# and empties the host's run folder. Sourced by vm.sh, roundtrip.sh, census.sh, damage.sh
# and locked.sh; call `harness_lock_for "<targets>" <who...>` (or `harness_lock <who...>`
# for every target) once, near the start of a run.
#
# Each target has its own flock(2), on ~/.russet-harness-<target>.lock on spider
# (RUSSET_LOCK_HOST, default user@spider), whichever host the run starts on. A run takes
# the locks of the targets it uses, in a fixed order, so two runs never wait on each other
# in a cycle. A run on macOS 15 reserves one older VM lock as a guest slot, even
# for harness copies that predate it. Every run also holds
# ~/.russet-harness.lock shared, so a script that still takes that file exclusively (the
# single lock before this one) waits for all of them, and they for it.
#
# On spider the locks are taken directly; from any other host, through an SSH session to
# spider that holds them until this process exits. Either way the kernel drops a lock when
# its holder dies, however it dies, so a lock is never left behind: the files only name the
# last holder, for the message a waiter prints.
#
# RUSSET_HARNESS_WAIT is how many seconds to wait (default 3600; 0 fails at once). The
# holder exports RUSSET_HARNESS_LOCKED, the targets it holds, so the scripts it runs do not
# wait on them; asking for a target the holder does not hold is an error.

lock_host=${RUSSET_LOCK_HOST:-user@spider}

# Every target, in the order their locks are taken, and the descriptor each is held on.
harness_targets="russet-macos26 russet-macos27 russet-macos15 host:main-mac"
lock_fd() {
	case $1 in
	russet-macos26) echo 20 ;;
	russet-macos27) echo 21 ;;
	host:main-mac) echo 22 ;;
	russet-macos15) echo 23 ;;
	*) return 1 ;;
	esac
}

# The shell code that takes the locks of targets $3... and records the holder in each;
# $1 is the wait, $2 who is asking. It runs on spider, here or over SSH.
lock_script() {
	local wait=$1 who=$2 t fd
	shift 2
	cat <<-SCRIPT
		exec 9>>"\$HOME/.russet-harness.lock" || exit 3
		if ! flock -s -n 9; then
		    echo "harness: waiting up to ${wait}s for the old single lock, held by: \$(cat "\$HOME/.russet-harness.lock")" >&2
		    flock -s -w $wait 9 || { echo "harness: the old single lock is still held after ${wait}s" >&2; exit 3; }
		fi
	SCRIPT
	for t in $harness_targets; do
		[[ " $* " == *" $t "* ]] || continue
		fd=$(lock_fd "$t")
		cat <<-SCRIPT
			f=\$HOME/.russet-harness-${t//:/-}.lock
			exec $fd>>"\$f" || exit 3
			if ! flock -n $fd; then
			    echo "harness: waiting up to ${wait}s for $t, held by: \$(cat "\$f")" >&2
			    flock -w $wait $fd || { echo "harness: $t is still held after ${wait}s" >&2; exit 3; }
			fi
			printf '%s\n' $(printf '%q' "$who") >"\$f"
		SCRIPT
	done
}

# harness_lock_for "<targets>" <who...>: take the locks of the targets, space-separated.
harness_lock_for() {
	local targets=$1 t needed=()
	shift
	for t in $targets; do
		lock_fd "$t" >/dev/null || { echo "harness: unknown target $t" >&2; exit 2; }
		[[ " ${RUSSET_HARNESS_LOCKED:-} " == *" $t "* ]] || needed+=("$t")
	done
	[[ ${#needed[@]} -gt 0 ]] || return 0
	if [[ -n ${RUSSET_HARNESS_LOCKED:-} ]]; then
		echo "harness: this run holds ${RUSSET_HARNESS_LOCKED}, not ${needed[*]}" >&2
		exit 2
	fi
	local wait=${RUSSET_HARNESS_WAIT:-3600}
	[[ $wait =~ ^[0-9]+$ ]] || { echo "harness: RUSSET_HARNESS_WAIT must be seconds" >&2; exit 2; }
	local who
	who="$(hostname -s) pid $$ since $(date -u +%Y-%m-%dT%H:%M:%SZ): $(basename "$0") $*"
	local reservations=("${needed[@]}")
	if [[ " ${needed[*]} " == *" russet-macos15 "* ]]; then
		if [[ " ${needed[*]} " == *" russet-macos26 "* ]]; then
			reservations+=(russet-macos27)
		else
			reservations+=(russet-macos26)
		fi
	fi
	if [[ $(uname) == Linux && $(hostname -s) == "${lock_host#*@}" ]]; then
		# The descriptors stay open in this shell and its children until the run ends.
		eval "$(lock_script "$wait" "$who" "${reservations[@]}")" || exit 3
	else
		harness_lock_remote "$wait" "$who" "${reservations[@]}"
	fi
	export RUSSET_HARNESS_LOCKED="${needed[*]}"
}

# harness_lock <who...>: take every target's lock.
harness_lock() {
	harness_lock_for "$harness_targets" "$@"
}

# Holds the locks through `ssh spider`, whose standard input is a FIFO this shell keeps
# open on fd 8: when the shell exits, the remote side reads end of file, exits, and the
# locks go with it.
harness_lock_remote() {
	local dir
	dir=$(mktemp -d "${TMPDIR:-/tmp}/russet-lock.XXXXXX")
	mkfifo "$dir/in"
	ssh -o BatchMode=yes "$lock_host" "$(lock_script "$@"); echo locked; cat >/dev/null" \
		<"$dir/in" >"$dir/out" &
	local pid=$!
	exec 8>"$dir/in"
	until grep -q '^locked$' "$dir/out" 2>/dev/null; do
		if ! kill -0 "$pid" 2>/dev/null; then
			rm -rf "$dir"
			echo "harness: could not take the lock on $lock_host" >&2
			exit 3
		fi
		sleep 1
	done
	rm -rf "$dir"
}

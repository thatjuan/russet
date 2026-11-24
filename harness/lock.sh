# shellcheck shell=bash
# The harness lock: one run at a time on the two VMs, since every run reverts them.
# Sourced by vm.sh, roundtrip.sh, census.sh and locked.sh; call `harness_lock` once, near
# the start of a run.
#
# The lock is an flock(2) on ~/.russet-harness.lock on spider (RUSSET_LOCK_HOST, default
# user@spider), whichever host the run starts on. On spider it is taken directly; from any
# other host, through an SSH session to spider that holds it until this process exits.
# Either way the kernel drops it when its holder dies, however it dies, so a lock is never
# left behind: the file only names the last holder, for the message a waiter prints.
#
# RUSSET_HARNESS_WAIT is how many seconds to wait for it (default 3600; 0 fails at once).
# The holder exports RUSSET_HARNESS_LOCKED, so the scripts it runs do not wait on it.

lock_host=${RUSSET_LOCK_HOST:-user@spider}

# The shell code that waits for the lock on fd 9 and records the holder; $1 is the wait,
# $2 who is asking. It runs on spider, here or over SSH.
lock_script() {
	cat <<-SCRIPT
		f=\$HOME/.russet-harness.lock
		exec 9>>"\$f" || exit 3
		if ! flock -n 9; then
		    echo "harness: waiting up to $1s for the lock on spider, held by: \$(cat "\$f")" >&2
		    flock -w $1 9 || { echo "harness: the lock is still held after $1s" >&2; exit 3; }
		fi
		printf '%s\n' $(printf '%q' "$2") >"\$f"
	SCRIPT
}

harness_lock() {
	[[ -z ${RUSSET_HARNESS_LOCKED:-} ]] || return 0
	local wait=${RUSSET_HARNESS_WAIT:-3600}
	[[ $wait =~ ^[0-9]+$ ]] || { echo "harness: RUSSET_HARNESS_WAIT must be seconds" >&2; exit 2; }
	local who
	who="$(hostname -s) pid $$ since $(date -u +%Y-%m-%dT%H:%M:%SZ): $(basename "$0") $*"
	if [[ $(uname) == Linux && $(hostname -s) == "${lock_host#*@}" ]]; then
		# fd 9 stays open in this shell and its children until the run ends.
		eval "$(lock_script "$wait" "$who")" || exit 3
	else
		harness_lock_remote "$wait" "$who"
	fi
	export RUSSET_HARNESS_LOCKED="$who"
}

# Holds the lock through `ssh spider`, whose standard input is a FIFO this shell keeps
# open on fd 8: when the shell exits, the remote side reads end of file, exits, and the
# lock goes with it.
harness_lock_remote() {
	local dir
	dir=$(mktemp -d "${TMPDIR:-/tmp}/russet-lock.XXXXXX")
	mkfifo "$dir/in"
	ssh -o BatchMode=yes "$lock_host" "$(lock_script "$1" "$2"); echo locked; cat >/dev/null" \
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

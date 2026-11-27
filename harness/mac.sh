#!/bin/bash
# The harness's gate on main-mac: the only things vm.sh asks of the Mac that hosts the VMs.
#
#   mac.sh state <vm>      print the VM's state (running, stopped, suspended, ...)
#   mac.sh start <vm>      start it in the background and wait until it is running
#   mac.sh stop <vm>       shut it down and wait until it is off; forced off if that fails
#   mac.sh revert <vm>     revert a shut-down VM to its snapshot "clean"
#   mac.sh connect <vm>    join stdin and stdout to the guest's SSH port (an ssh ProxyCommand)
#
# vm.sh runs it directly on main-mac, and from other hosts as "ssh main-mac .local/bin/russet-mac
# <args>", where README.md says how to install it.
# The arguments come from argv, or from SSH_ORIGINAL_COMMAND when an authorized_keys line
# forces this script as its command; either way only the verbs above run, and only on the
# VMs named russet-macos<N>. README.md has the authorized_keys line.
set -euo pipefail

vmpal=/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine

if [[ $# -eq 0 && -n ${SSH_ORIGINAL_COMMAND:-} ]]; then
	# Words only, no shell: VM names and verbs have no spaces or quotes.
	read -r -a words <<<"$SSH_ORIGINAL_COMMAND"
	[[ ${words[0]##*/} == russet-mac ]] && words=("${words[@]:1}")
	set -- "${words[@]}"
fi

fail() {
	echo "mac.sh: $*" >&2
	exit 1
}

[[ $# -eq 2 ]] || fail "usage: mac.sh state|start|stop|revert|connect <vm>"
verb=$1 vm=$2
[[ $vm =~ ^russet-macos[0-9]+$ ]] || fail "not a harness VM: $vm"

cli() { "$vmpal" --cli "$@"; }

# field <name>: one top-level field of the VM, from vmpal info --json (never the password).
field() {
	cli info "$vm" --json | /usr/bin/python3 -c 'import json, sys; v = json.load(sys.stdin).get(sys.argv[1]); print("" if v is None else v)' "$1"
}

# Apple's licence allows two macOS guests running at once on one Mac.
check_licence() {
	local others
	others=$(cli list --json | /usr/bin/python3 -c '
import json, sys
print(sum(1 for v in json.load(sys.stdin)["vms"]
          if v.get("guest") == "macOS" and v.get("kind") != "computer"
          and v.get("state") not in ("stopped", "suspended") and v.get("name") != sys.argv[1]))' "$vm")
	[[ $others -lt 2 ]] || fail "$others other macOS VMs are active; Apple's licence allows two at once"
}

case $verb in
state) field state ;;
start)
	# Serialize the check and start across target locks until VMPal reports the VM running.
	exec 9>>"$HOME/.russet-harness-macos-start.lock"
	/usr/bin/lockf 9
	[[ $(field state) == running ]] && exit 0
	check_licence
	# Not --wait, which waits for VMPal Tools in the guest: the harness reaches guests by
	# SSH only, and vm.sh waits for that. After VMPal 0.124 the Tools in russet-macos26
	# (0.42) no longer connect, and --wait gave up after ten minutes on a guest whose SSH
	# was up.
	cli start "$vm" --background >/dev/null
	for _ in $(seq 120); do
		[[ $(field state) == running ]] && exit 0
		sleep 1
	done
	fail "$vm is not running two minutes after starting"
	;;
stop)
	state=$(field state)
	[[ $state == stopped ]] && exit 0
	# A VM VMPal suspended (as when VMPal relaunches to update itself) stays suspended
	# through vmpal stop; it is turned off, as nothing in it is kept.
	if [[ $state == suspended ]]; then
		msg="$(date -u +%Y-%m-%dT%H:%M:%SZ) $vm was suspended; forced it off"
		echo "mac.sh: $msg" >&2
		echo "$msg" >>"$HOME/Library/Logs/russet-harness.log"
		cli stop "$vm" --force >/dev/null
		exit 0
	fi
	# vmpal waits five minutes for the guest to shut down. A guest that hangs in shutdown
	# (seen after a Finder AppleEvent timed out in a session without a GUI) is then turned
	# off: the harness reverts it to "clean" before its next use, so nothing in it is kept.
	if ! cli stop "$vm" >/dev/null; then
		msg="$(date -u +%Y-%m-%dT%H:%M:%SZ) $vm did not shut down; forced it off"
		echo "mac.sh: $msg" >&2
		echo "$msg" >>"$HOME/Library/Logs/russet-harness.log"
		cli stop "$vm" --force >/dev/null
	fi
	;;
revert)
	[[ $(field state) == stopped ]] || fail "$vm is not shut down"
	cli revert "$vm" clean >/dev/null
	;;
connect)
	# The guest's address on the Mac's local VM network appears a little after it starts.
	for _ in $(seq 60); do
		addr=$(field localAddress)
		[[ -n $addr ]] && exec /usr/bin/nc "$addr" 22
		sleep 1
	done
	fail "$vm has no local address"
	;;
*) fail "unknown verb: $verb" ;;
esac

#!/bin/bash
# Drive the harness's macOS VMs on main-mac, from main-mac itself or from any host that
# reaches it over SSH (spider).
#
#   vm.sh start <vm>                       start it and wait for its SSH
#   vm.sh state <vm>                       print its state (running, stopped, suspended, ...)
#   vm.sh stop <vm>                        shut it down
#   vm.sh revert <vm>                      shut it down, revert to "clean", start it, copy guest/ in
#   vm.sh push <vm> <image>                sparse-aware copy into ~/images/ in the guest; prints its path
#   vm.sh pull <vm> <guest path> [<dir>]   copy a file or folder out of the guest into <dir> (default .)
#   vm.sh run <vm> <command...>            run a command in the guest as russet, over SSH
#
# The VMs are russet-macos27 and russet-macos26. The target host:main-mac runs the same verbs
# on main-mac itself, as the user that logs in there and without root, in a run folder that
# start and revert make afresh and stop deletes; see README.md, "main-mac as a host".
# Lifecycle verbs go through mac.sh on main-mac;
# everything else is SSH to the guest, with mac.sh as the ProxyCommand. Both authenticate with
# the key ~/.ssh/russet-harness. Each call takes the harness lock (lock.sh) unless the
# script that runs it holds it already; a run of several calls takes it once with locked.sh.
# Environment:
#   RUSSET_MAC           how to reach main-mac (default user@main-mac); unused on main-mac itself
#   RUSSET_HARNESS_WAIT  seconds to wait for the lock (default 3600)
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
mac_host=${RUSSET_MAC:-user@main-mac}
key=$HOME/.ssh/russet-harness
known=$HOME/.ssh/russet-harness_known_hosts

fail() {
	echo "vm.sh: $*" >&2
	exit 1
}

# On main-mac the gate runs from this checkout; elsewhere it is the copy installed on main-mac.
on_mac() { [[ $(uname) == Darwin && -x /Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine ]]; }

# The gate's path on main-mac, relative to the home folder SSH starts in.
gate=.local/bin/russet-mac
to_mac=(ssh -o BatchMode=yes -o IdentitiesOnly=yes -i "$key" "$mac_host")

mac() {
	if on_mac; then
		"$here/mac.sh" "$@"
	else
		"${to_mac[@]}" "$gate" "$@"
	fi
}

proxy() {
	if on_mac; then
		printf '%q connect %q' "$here/mac.sh" "$1"
	else
		printf '%q ' "${to_mac[@]}" "$gate" connect "$1"
	fi
}

# guest <vm> [ssh arguments...]: ssh to the guest's russet account. Host keys are kept under
# the VM's name, which stays the same across reverts while its address may not.
guest() {
	local vm=$1
	shift
	ssh -o BatchMode=yes -o IdentitiesOnly=yes -i "$key" \
		-o UserKnownHostsFile="$known" -o StrictHostKeyChecking=accept-new -o HostKeyAlias="$vm" \
		-o ProxyCommand="$(proxy "$vm")" "russet@$vm" "$@"
}

# quote <words...>: one command line for the guest's shell, each word kept as one argument.
quote() {
	local out="" w
	for w in "$@"; do out+="$(printf '%q' "$w") "; done
	printf '%s' "$out"
}

wait_ssh() {
	local _
	for _ in $(seq 60); do
		guest "$1" -o ConnectTimeout=5 true 2>/dev/null && return 0
		sleep 2
	done
	fail "$1: no SSH after two minutes"
}

# shut_down <vm>: ask the guest to shut down over SSH and wait up to a minute for it to stop,
# then leave the rest to mac.sh stop. vmpal's own shutdown goes through VMPal Tools, which
# do not connect in russet-macos26 since VMPal 0.124, and its five-minute wait then ends in
# a forced stop.
shut_down() {
	local _
	if [[ $(mac state "$1") == running ]] && guest "$1" -o ConnectTimeout=5 'sudo shutdown -h now' >/dev/null 2>&1; then
		for _ in $(seq 30); do
			[[ $(mac state "$1") == stopped ]] && break
			sleep 2
		done
	fi
	mac stop "$1"
}

# GNU tar needs -S to store holes; bsdtar finds them by itself and takes -S to make them on
# extraction.
sparse_create() { if tar --version 2>/dev/null | grep -q 'GNU tar'; then echo -cSf; else echo -cf; fi; }

[[ $# -ge 2 ]] || fail "usage: vm.sh state|start|stop|revert|push|pull|run <vm> ..."
verb=$1 vm=$2
shift 2

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$vm" "$verb" "$vm"

# main-mac as a host. Images and the run folder live on ExtendedStorage; mount points live
# in the home folder, since macOS refuses a user's mount on a directory of ExtendedStorage
# (it is itself mounted noowners). Only images attached from the run folder are detached.
if [[ $vm == host:* ]]; then
	[[ $vm == host:main-mac ]] || fail "unknown host target: $vm"
	folder=/Volumes/ExtendedStorage/development/russet-harness/run
	# Expanded on main-mac.
	# shellcheck disable=SC2016
	mnts='$HOME/.russet-harness-mnt'
	on_host() { if on_mac; then bash -c "$1"; else "${to_mac[@]}" "$1"; fi; }
	clear_run() {
		# shellcheck disable=SC2016 # the script runs on main-mac
		on_host "$(printf 'folder=%q; ' "$folder")"'
			mount | grep -q " on /Volumes/ExtendedStorage " || { echo "vm.sh: ExtendedStorage is not mounted on main-mac" >&2; exit 1; }
			hdiutil info -plist | /usr/bin/python3 -c "
import plistlib, re, sys
for image in plistlib.loads(sys.stdin.buffer.read()).get(\"images\", []):
    if image.get(\"image-path\", \"\").startswith(sys.argv[1] + \"/\"):
        print(next(e[\"dev-entry\"] for e in image[\"system-entities\"] if re.fullmatch(r\"/dev/disk[0-9]+\", e[\"dev-entry\"])))" "$folder" |
				while read -r disk; do hdiutil detach "$disk" -quiet 2>/dev/null || hdiutil detach "$disk" -force -quiet; done
			rm -rf "$folder" '"$mnts"
	}
	case $verb in
	start | revert)
		clear_run
		on_host "mkdir -p $(printf %q "$folder")/images $(printf %q "$folder")/out $mnts"
		tar -C "$here" -chf - guest | on_host "tar -C $(printf %q "$folder") -xf - && mv $(printf %q "$folder")/guest $(printf %q "$folder")/harness"
		;;
	stop) clear_run ;;
	state) echo running ;;
	push)
		[[ $# -eq 1 && -f $1 ]] || fail "usage: vm.sh push <target> <image>"
		tar -C "$(dirname "$1")" "$(sparse_create)" - "$(basename "$1")" | on_host "tar -C $(printf %q "$folder")/images -xmSf -"
		echo "images/$(basename "$1")"
		;;
	pull)
		[[ $# -eq 1 || $# -eq 2 ]] || fail "usage: vm.sh pull <target> <path> [<dir>]"
		dest=${2:-.}
		mkdir -p "$dest"
		on_host "tar -C $(printf %q "$folder")/$(printf %q "$(dirname "$1")") -cf - $(printf %q "$(basename "$1")")" | tar -C "$dest" -xmf -
		;;
	run)
		[[ $# -ge 1 ]] || fail "usage: vm.sh run <target> <command...>"
		# RUSSET_MNT_BASE first, so that its $HOME is the real one.
		on_host "cd $(printf %q "$folder") && RUSSET_MNT_BASE=$mnts HOME=$(printf %q "$folder") RUSSET_HOST=1 $(quote "$@")"
		;;
	*) fail "unknown verb: $verb" ;;
	esac
	exit 0
fi

case $verb in
state) mac state "$vm" ;;
start)
	mac start "$vm"
	wait_ssh "$vm"
	;;
stop) shut_down "$vm" ;;
revert)
	shut_down "$vm"
	mac revert "$vm"
	mac start "$vm"
	wait_ssh "$vm"
	# -h copies what guest/'s symlinks point at, such as the fixtures' manifest.py.
	tar -C "$here" -chf - guest | guest "$vm" 'rm -rf harness && mkdir harness && tar -C harness -xf - --strip-components 1'
	;;
push)
	[[ $# -eq 1 && -f $1 ]] || fail "usage: vm.sh push <vm> <image>"
	tar -C "$(dirname "$1")" "$(sparse_create)" - "$(basename "$1")" | guest "$vm" 'mkdir -p images && tar -C images -xmSf -'
	echo "images/$(basename "$1")"
	;;
pull)
	[[ $# -eq 1 || $# -eq 2 ]] || fail "usage: vm.sh pull <vm> <guest path> [<dir>]"
	dest=${2:-.}
	mkdir -p "$dest"
	guest "$vm" "tar -C $(printf '%q' "$(dirname "$1")") -cf - $(printf '%q' "$(basename "$1")")" | tar -C "$dest" -xmf -
	;;
run)
	[[ $# -ge 1 ]] || fail "usage: vm.sh run <vm> <command...>"
	guest "$vm" "$(quote "$@")"
	;;
*) fail "unknown verb: $verb" ;;
esac

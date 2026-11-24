#!/bin/bash
# setup-guest.sh: run once in a new harness VM, as root (sudo), before its "clean" snapshot.
# README.md says how it gets there. Safe to run again.
set -euo pipefail
[[ $(id -u) == 0 ]] || { echo "setup-guest.sh: run as root" >&2; exit 1; }
user=${SUDO_USER:-russet}

# Passwordless sudo for the harness account.
echo "$user ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/russet
chmod 0440 /etc/sudoers.d/russet
visudo -cf /etc/sudoers.d/russet

# SSH.
launchctl enable system/com.openssh.sshd
launchctl bootstrap system /System/Library/LaunchDaemons/ssh.plist 2>/dev/null || true

# No Spotlight on any volume, and none on volumes attached later.
mdutil -a -i off >/dev/null
defaults write /Library/Preferences/com.apple.SpotlightServer.plist ExternalVolumesIgnore -bool true

# Never sleep: the harness reaches it over the network at any time.
pmset -a sleep 0 displaysleep 0 disksleep 0

# The Command Line Tools, for python3 (manifest.py). softwareupdate lists them only while this
# file exists.
if ! xcode-select -p >/dev/null 2>&1; then
	touch /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
	label=$(softwareupdate -l 2>/dev/null | sed -n 's/^\* Label: \(Command Line Tools.*\)$/\1/p' | sort -V | tail -1)
	[[ -n $label ]] || { echo "setup-guest.sh: no Command Line Tools in softwareupdate -l" >&2; exit 1; }
	softwareupdate -i "$label"
	rm -f /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
fi
python3 --version

# The build stays the one recorded in README.md: no automatic checks, downloads or installs,
# security responses included. Last, because installing the Command Line Tools rewrites this file.
for key in AutomaticCheckEnabled AutomaticDownload AutomaticallyInstallMacOSUpdates CriticalUpdateInstall ConfigDataInstall; do
	defaults write /Library/Preferences/com.apple.SoftwareUpdate "$key" -bool false
done
defaults write /Library/Preferences/com.apple.commerce AutoUpdate -bool false

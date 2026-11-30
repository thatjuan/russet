#!/bin/bash
# stamps.sh: make the three images whose stamps name this macOS's writer identities, in
# ~/out/stamps/ (run by harness/qualify-macos.sh in the guest):
#   newfs.img     formatted by newfs_apfs
#   diskutil.img  formatted by diskutil eraseDisk, which formats through storagekitd
#   kext.img      newfs.img after the kernel extension has written a file to it
# with sw_vers.txt, the loaded APFS kext and fsck_apfs -n's verdict on each image.
set -euo pipefail
out=$HOME/out/stamps
rm -rf "$out" && mkdir -p "$out" "$HOME/mnt"
sw_vers >"$out/sw_vers.txt"
kmutil showloaded 2>/dev/null | grep com.apple.filesystems.apfs >"$out/kext.txt" || true
attach() { hdiutil attach -nomount -nobrowse -noautofsck -imagekey diskimage-class=CRawDiskImage "$1" | awk 'NR==1 {print $1}'; }
mkfile -n 40m "$out/newfs.img"
d=$(attach "$out/newfs.img")
sudo newfs_apfs -v Newfs "$d" >/dev/null
hdiutil detach "$d" >/dev/null
mkfile -n 40m "$out/diskutil.img"
d=$(attach "$out/diskutil.img")
sudo diskutil eraseDisk APFS Kitd GPT "$d" >/dev/null
sudo diskutil unmountDisk "$d" >/dev/null || true
hdiutil detach "$d" >/dev/null
cp "$out/newfs.img" "$out/kext.img"
d=$(attach "$out/kext.img")
sudo mount -t apfs "${d}s1" "$HOME/mnt"
echo written by macOS | sudo tee "$HOME/mnt/file" >/dev/null
sync
sudo umount "$HOME/mnt"
hdiutil detach "$d" >/dev/null
for i in newfs diskutil kext; do
	d=$(attach "$out/$i.img")
	c=$d
	[[ $i == diskutil ]] && c=$(diskutil list "$d" | awk '/Apple_APFS/ {print "/dev/" $NF; exit}')
	# shellcheck disable=SC2024 # the verdict is written as the guest user, on purpose
	sudo fsck_apfs -n "$c" >"$out/$i.fsck.txt" 2>&1 || echo "fsck_apfs exit $?" >>"$out/$i.fsck.txt"
	hdiutil detach "$d" >/dev/null
done

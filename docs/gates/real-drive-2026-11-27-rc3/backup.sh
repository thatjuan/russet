#!/bin/bash
# One read of the whole partition: its SHA-256, and a sparse image of it that only takes
# space for nonzero blocks. Stops if the image passes 30 GB. Run as root.
set -u; cd /home/user/rc3
dd if=/dev/sda2 bs=16M iflag=direct status=none > >(tee >(openssl dgst -sha256 | sed "s/^.*= //" > logs/03-partition-sha256-before.txt) | dd of=drive-backup.img bs=16M conv=sparse status=none) &
reader=$!
while kill -0 $reader 2>/dev/null; do
    used=$(du -B1 drive-backup.img 2>/dev/null | cut -f1)
    if [ "${used:-0}" -gt 32212254720 ]; then kill $reader; echo "stopped: image over 30 GB"; exit 1; fi
    sleep 10
done
wait $reader; echo "reader exit $?"; sleep 5
echo "image: $(du -h drive-backup.img | cut -f1) on disk, $(stat -c %s drive-backup.img) bytes; partition sha256 $(cat logs/03-partition-sha256-before.txt); done $(date -u +%T)"

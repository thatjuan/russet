# Benchmarks

The same five workloads run against any mounted copy of the data set, so they measure the existing tools now and russet later. `DESIGN.md` ("Benchmarks") says why; results go in `results/`.

| Script | Runs on | Does |
|---|---|---|
| `make-images.sh <dir>` | macOS | Builds `bench-plain.img` and `bench-enc.img` (passphrase `bench-passphrase`), 24 GB raw images, and fills each with `dataset.sh` |
| `dataset.sh <volume>` | macOS | Writes the data set into a mounted volume and `dataset.manifest.json` |
| `run.sh` | Linux, root | Runs W1–W5 against a mount, cold, three times each; fails if a tool reads less than the manifest lists |
| `raw.sh <device>` | Linux, root | The device ceiling with `O_DIRECT`, as W1 and W5 |
| `guest.sh` | spider | A KVM guest with linux-apfs-rw, which Secure Boot keeps off the host |
| `baseline.sh <dir>` | spider | The whole loop-device baseline: raw device, apfs-fuse, and in the guest the raw device and linux-apfs-rw |
| `report.py` | anywhere | Result files to Markdown tables |

The images live on spider in `/srv/russet/bench/`. To measure one tool by hand:

```sh
dev=$(sudo losetup --direct-io=on -r -P -f --show /srv/russet/bench/bench-plain.img)p1
sudo bench/run.sh --mount /mnt/russet-bench/root --label "apfs-fuse plain" --driver apfs-fuse \
  --device "$dev" --out apfs-fuse-plain.json --remount \
  "umount /mnt/russet-bench; echo 3 > /proc/sys/vm/drop_caches; apfs-fuse $dev /mnt/russet-bench"
bench/report.py --device "Loop device on NVMe" apfs-fuse-plain.json
```

# Real-drive test of russet at main 023e4a9

Run on spider on 2026-11-27 (UTC). The drive was a 1 TB USB SSD (Realtek bridge 0bda:9210), formatted by macOS 27 as encrypted APFS: container on `/dev/sda2`, volume `russet-test`, last written by `apfs_kext (3288.41.1)`, 440 of Juan's files. russet was a static `dist` build of main 023e4a9 (`russet 0.2.0-rc.1`), installed as `/usr/local/bin/russet`. Kernel 7.3.0-10-generic. The stage 1 gate was running, with the load average near 27, so the builds ran with `nice -n 19` and four jobs. The logs are in `spider:~/rc-test/logs/`.

The steps follow the release notes, with two differences. The password came from `--passphrase-file` and the volume name from `--yes-i-typed-it`, because the commands ran over ssh without a terminal. The 931 GiB backup image of step 0 was skipped, because Juan said the drive is for testing.

## Results

| Step | Result |
|---|---|
| `russet info` as a user without read access | `Permission denied`, as expected. With the device set to `root:user 0640` to stand in for Juan's udev rule, it works and reports `writable: no (the device cannot be opened for writing: writing to block devices requires root; the volume is locked; ...)`. |
| `sudo russet info` | `writable: no (the volume is locked; unlock it to write to it)` and one warning: USB bridge 0bda:9210. No write-cache warning: the device reports write back. |
| Read-only mount as the user | `fuse.russet`, read-only. All 440 files readable and checksummed. |
| `russet check` with the password, before writing | 0 findings. |
| Read-write mount (`--read-write=require --i-have-a-backup --allow-other --foreground`) | `fuseblk.russet`, `rw`. It printed the warnings, the rollback file's path and `mounted read-write`. |
| Copy of 3,012 files, 5.2 GiB: 3,000 files of 1 to 65 KiB, 100 MiB, 1 GiB, 1 GiB and 3 GiB | 95 s including `sync`, about 56 MiB/s. Every file matched its source. |
| Rename, overwrite, append, truncate, hard link, symlink, xattrs (small, and 8,000 bytes into a stream), `chmod`, `touch`, `chown`, `mkfifo`, editor-style save, deletes including a 3 GiB file and `rm -r` | All succeeded. The `mv`/`rm` errors in `11-session1.txt` come from paths in my script that didn't exist, not from russet. |
| `umount` | Returned in 0.55 s, with exit 0. The log shows "closed the container cleanly" and a final commit of 0.025 s. The server process was still visible for a moment after `umount` returned. |
| Remount read-only | Contents, tree (types, modes, sizes, link counts) and xattr values identical to the live mount. Juan's 440 files unchanged. Writer stamp `russet (0.2.0-rc.1)`. |
| `russet check` with the password, after writing | 0 findings. |
| Rollback file | 5.5 GiB after the session: about as much as was written. |
| `russet rollback` | 115 s. Restored checkpoint 58, with the file count, writer stamp and every file as before. Check: 0 findings. The rollback file was removed. |
| `kill -9` of the server 40 s into the copy | The keeper unmounted, and no process was left. The drive held checkpoint 61: 2,653 files, all identical to the source, with `check` clean and Juan's files unchanged. Of 978 MB copied, 90 MB was committed. |
| After the crash | `writable: no (the container was not cleanly unmounted (block 0 is at xid 58, the newest checkpoint at xid 61); mount it once on a Mac)`. |
| `russet rollback` after the crash | 37 s. Restored checkpoint 58 and made the drive writable again. |
| `kill -9` of the keeper and the server together | The mount was left behind, answering `ENOTCONN`. `umount` cleared it. The drive held checkpoint 60: 1,987 files, all identical, with `check` clean. `--read-write=require` refused with exit 6, giving the same reason as above. Rollback restored checkpoint 58. |
| rc.1, the published binary, on the same drive | `writable: no (the space manager has allocation zones in use; ...)`. Only main with #222 can write this drive. |

The drive was left at checkpoint 58, exactly as Juan formatted it. The device's owner and mode were restored, and the test data and the binary were removed from spider.

## Findings

1. [#224](https://github.com/thatjuan/russet/issues/224): timed commits stop while any file is open for writing. `Writer::tick` skips the whole commit rather than leaving out just that file's records, as the design says. During a `cp -r`, nothing was committed for 43 s while 1.9 GB was written, including about 750 small files that `cp` had already closed. No corruption followed: every crash state checked clean. But a crash or unplug loses much more than the design promises.
2. [#226](https://github.com/thatjuan/russet/issues/226): a second `russet rollback`, with no rollback file left, prints only `russet: No such file or directory (os error 2)`. It should name the missing file and say there is nothing to roll back.
3. Withdrawn: the test script read the foreground mount's exit status with a bare `wait`, which always returns 0. Run again with `wait <pid>`, a foreground mount whose server got `kill -9` exits 1: as read-only and read-write image mounts, and as a `fuseblk` mount of a loop device.
4. [#227](https://github.com/thatjuan/russet/issues/227): each read-write session logs two `fuser` warnings, `[Not Implemented] poll(...)` and `[Not Implemented] ioctl(... cmd: 2150388778 ...)`, at WARN level. They're harmless but look alarming in a log Juan sends back.
5. Release notes fixed: `russet check` never prompts, so the notes now pass the password on a descriptor. The notes now say that a Mac-formatted drive's APFS partition is usually `sda2`. They also cover what a crash or unplug leaves, rollback after a crash, the `ENOTCONN` mount after a kill, how long a rollback takes, the #224 caveat, and rc.1's refusal of allocation zones.

## The copy-and-kill rerun on images, for #224

Run on hare on 2026-11-27, in a privileged `russet-suites` container, with release builds of main a6e46b4 and of the #224 branch. macOS 27.2.1 made the two blank 16 GiB images on main-mac, as `fixtures/make.sh` makes `plain-ci-1g` and `enc-new-1g`. One holds a case-insensitive volume, the other a volume encrypted when it was created. The source tree has the drive test's layout: 3,000 files of 1 to 65 KiB (2,250 in `small/`, 750 in `nested/a/b/c/`), eight notes, and files of 100 MiB, 1 GiB, 1 GiB and 3 GiB, 5.2 GiB in all. `cp -r` copied `small/` and `nested/`, then the large files. As in session 3, the server and its keeper got `kill -9` together. The kill came once 1.9 GB had been written. The script listed the files `cp` had closed just before the kill, remounted the image read-only and compared every file with its source.

| Run | Commits during the copy | Closed files lost | What remained of the open file | `russet check` |
|---|---|---|---|---|
| main, encrypted | 10, the last 5.6 minutes before the kill | 320 of 3,003: 317 of `nested/` and three large files, the oldest closed 338 s before the kill | not on the volume | 0 findings |
| #224, encrypted | 56, every 5 to 7 s, the last 4 s before the kill | 0 of 3,002 | 84 MB of the 3 GiB file, identical to the start of its source | 0 findings |
| #224, plain | 63, every 5 to 7 s | 0 of 3,002 | 194 MB of the 3 GiB file, identical to the start of its source | 0 findings |

Every surviving file was identical to its source, or for the open file, to the start of it. After each kill, `russet info` reported that the container was not cleanly unmounted. Both builds copied at about 5 MB/s in this setup, so the copy took several minutes before the kill. The drive's 56 MiB/s is no basis for a comparison.

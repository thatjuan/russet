# Step A gate

Step A of the write design is create-only writing on plain volumes in image files ([WRITE-DESIGN.md](../WRITE-DESIGN.md#stages-and-gates)). Its gate has three parts, all run at one commit. All three passed on 2026-11-25 at russet commit `973a9bb`, tagged `gate/step-a`: main at `4282f75` plus the gate's harness commits (#72). Those commits were rebased onto later main afterwards; on this branch the same harness ends at `f4c28e1`.

| Part | Required | Result |
|---|---|---|
| Fuzzed operation sequences | 1,000,000 with no invariant failure or model mismatch | 1,000,000 clean |
| macOS round trips | 1,000 clean on each of macOS 27 and 26 | 1,000 clean on macOS 27.2.1 (26B131), 1,000 clean on macOS 26.6.2 (25G83) |
| Crash states | every crash state of every one- and two-operation workload valid | 648,196 on `gpt` and 677,520 on `plain-cs`, all valid |

`harness/step-gate.sh` ran the three parts on spider (Ryzen 9 9955HX, 16 cores, Linux 7.3) from a copy of the commit. Its log is [step-a/gate.log](step-a/gate.log), and every round trip's result line is in [step-a/roundtrip-results.jsonl.gz](step-a/roundtrip-results.jsonl.gz).

```sh
RUSSET_COMMIT=973a9bb harness/step-gate.sh
```

## Round trips

`roundtrip run --rounds 1000 --release 27 --release 26 --target 27=russet-macos27`, seed 1795606973, ran macOS 27.2.1 in the VM `russet-macos27` and macOS 26.6.2 in `russet-macos26`, in parallel, from 11:42 to 13:28 UTC, 568 an hour on each. Both VMs run the guest's checks as root, so every directory mode and every path, `.fseventsd` included, was in play on both releases. No round was interrupted and run again.

Each release ran 200 chains of five rounds, 100 on `plain-ci` (100 MiB, case-insensitive) and 100 on `plain-cs-100` (100 MiB, case-sensitive). In each round:

1. On Linux, russet's writer applies 20 generated step A operations to the image, the way the mount applies them, and the model predicts every answer. `russet check` must find nothing.
2. In the VM, `fsck_apfs -n -W` checks the container, macOS mounts the volume read-only, and its walk must match the model's manifest.
3. macOS mounts the volume read-write and applies 20 operations of its own. Then `fsck_apfs -n -W` runs again and the walk is repeated.
4. Back on Linux, `russet verify` compares the image with macOS's second walk and `russet check` checks it. The next round's model is built from that walk.

A round passes only if every answer matched the model, both checks found nothing, both `fsck_apfs` runs passed with warnings fatal, and no walk differed. All 2,000 passed. The median round took 5.5 s.

The generator gives every new directory mode 0755 and reaches restrictive modes through `chmod`. Replaying each chain's first round from its seed, 400 rounds in all, russet applied chmods without owner read and search to directories it had made 7 times on macOS 26 (six to 0600, one to 0644) and 9 times on macOS 27 (five to 0600, four to 0644). macOS walked those directories as root in the next step.

## The main free queue

Every round records the main free queue's block count after russet's writes and after macOS's. It grew during macOS's session in all 2,000 rounds, from a median of 176.5 to 223 blocks on macOS 27 and of 178 to 225.5 on macOS 26. The round trips' macOS sessions last a few seconds, and in them macOS releases nothing from the main queue, not even its own entries. The fixture's entries from transaction 2 are still queued after five rounds. A 20-round trial with the counter added in `4be2a20`, which also counts the blocks freed by russet's own transactions, found that count the same after macOS's session as before it in every round, with `fsck_apfs` clean.

A longer session does release them. `harness/queue-drain.sh` has russet apply 60 operations to a template. macOS then mounts the volume read-write, writes and deletes 2 MiB thirty times with a sync after each, idles two minutes, unmounts and runs `fsck_apfs -n -W`. It ran with the script as committed in `e9a59e5`:

| Target | After russet | After macOS | `fsck_apfs`, `russet check` |
|---|---|---|---|
| macOS 27.2.1, `plain-ci` | 112 blocks, 100 freed by russet (xids 5 to 11) | 22 blocks, none of them russet's; oldest xid 86 | clean |
| macOS 26.6.2, `plain-cs-100` | 106 blocks, 81 freed by russet (xids 8 to 14) | 18 blocks, none of them russet's; oldest xid 89 | clean |

macOS accepts the entries russet queues: it keeps them through short sessions without complaint, and releases them with its own once a session runs long enough.

## Fuzzed sequences

`opfuzz run --sequences 1000000 --seed 0 --threads 24` generated one million step A sequences of up to 24 operations over the fixtures, applied each to russet's writer and the model, and checked the image against the model and the checker's invariants. None failed. None was refused at mount or stopped at the main queue's bound. It took 7,449 s, 134 sequences a second.

## Crash states

`opfuzz crash` recorded every write and flush of each of the 1,860 one- and two-operation workloads and judged every state a crash could leave. A state is valid when it mounts as the commit before or the commit after, with nothing an `fsync` returned lost.

| Fixture | Commits | Crash states | As before | As after | Either | Failed |
|---|---|---|---|---|---|---|
| `gpt` | 2,232 | 648,196 | 614,772 | 30,564 | 2,860 | 0 |
| `plain-cs` | 2,232 | 677,520 | 642,420 | 32,448 | 2,652 | 0 |

`harness/crash-macos.sh russet-macos27 russet-macos26` then sent a sample of 1,000 of those states to each release, half of them around a superblock write. On both, `fsck_apfs -n -W`, a read-only mount and macOS's walk accepted 918 as the earlier or the later state. The other 82 are the two torn-write hazards the writer shares with macOS (#71): a torn block 0 that macOS does not recognise (20), and a torn checkpoint superblock, which mounts as before (62). None was rejected.

## The mount on the final code

The gate's parts drive russet's writer directly, not through FUSE. After the last two fixes below, both of them in the mount, the mount path was checked again on main at `e95fec9`:

- `harness/copy-tree.sh russet-macos27 russet-macos26` copied a tree of 10,000 files, 100 of them symlinks and 200 with data, into a read-write mount of `plain-ci` with `cp -r`. The copy and `russet unmount` took 18 s. `russet verify` found 15,310 entries and no difference from the model's manifest, and `russet check` found nothing. On macOS 27.2.1 and 26.6.2, `fsck_apfs -n -W` passed and macOS's walk matched the same manifest.
- `tests/mount/read-write.sh` passed, with its tests for both fixes.

## Write benchmark

`bench/write.sh`, as committed in `5cf9429`, measured the read-write mount on 2026-11-25 with russet as on main at `e95fec9`, which has every fix below. The image is a blank 8 GiB APFS volume that macOS 27.2.1 made with `hdiutil` (`bench/make-write-image.sh`). Each run copies it sparse and mounts the copy read-write, and each run waited for the one-minute load average to fall under 1 (0.70, 0.92 and 0.93 at the starts).

| Workload | Runs | Median |
|---|---|---|
| Write one 4 GiB file with `cp`, to the end of `russet unmount`, MiB/s | 312, 314, 311 | 312 |
| Read it back with fio, 1 MiB requests, after a read-only remount and a dropped page cache, MiB/s | 2,924, 3,094, 2,837 | 2,924 |
| `cp -r` 100,000 files of 1 to 8 KiB in 100 directories, files/s | 700, 676, 677 | 677 |
| Read them back with 8 readers, files/s | 65,607, 65,533, 66,705 | 65,607 |
| Write 1,000 files of 4 KiB, each `fsync`'d, files/s | 183, 210, 217 | 210 |

`russet check` found nothing after every run. The 4 GiB copy is a single transaction, committed at unmount, and #140's retry path did not run.

The runs used spider's WD_BLACK SN770, in a scratch directory on its ext4 partition (mounted at `/boot`) that was removed afterwards. They were first run on `/srv`, a RAID 1 of two Crucial E100 drives where the read benchmarks' images live. There the sequential write measured 88, 59 and 60 MiB/s against 293 in an earlier run, and small files 491 to 705 a second. The drives, not russet, were the limit: they are QLC with an SLC cache that the gate's writing had used up, and `fio` writing 128 KiB blocks with `O_DIRECT` to them fell from 1,997 MiB/s to 176 MiB/s within fifteen minutes, while the SN770 gave 2,030 MiB/s before its runs. A first attempt on `/srv` also showed that Ubuntu's AppArmor profile for `fusermount3` refuses mount points there, so the benchmark now mounts under `/tmp`.

## Failures met on the way

Each was fixed in its own pull request. The first five came before the gate's run and the next two before the checks on the final code, each with a regression test; the last is the benchmark's own.

| Failure | Fix |
|---|---|
| `attach.sh` under macOS's `/bin/bash` 3.2 treated an empty array as unbound, so every round failed on the host target. | #134, and `harness/tests/attach-bash32.sh` |
| The checker rejected free-queue leaves whose tables macOS had grown past their capacity (608 to 704 bytes against 576); `fsck_apfs` accepts them. | #135, and a unit test of the table rule |
| The writer refused to rewrite such a leaf at a commit: "the entries cannot fit in a B-tree node". | #136, and a tree test of a leaf growing to 200 ghosts |
| On `host:main-mac`, where the walk runs as the user, a directory russet left at 0600 could be listed but not entered. | #137, keeping u+rx in Linux operations there, with a unit test. The gate then moved macOS 27 to `russet-macos27`, which walks as root. |
| On `host:main-mac`, a directory russet made in `.fseventsd` was invisible to the walk, so the model forgot it. | #138, with a unit test |
| After a large write, the keeper outlived its server for a moment and took down an immediate remount of the same image (found by the write benchmark). | #139, and a mount test that holds the keeper with SIGSTOP |
| A fast `cp -r` of 10,000 files got `ENOSPC` with most of the image free: a write's reserve for the transaction's metadata outgrew the room before the commit trigger fired (found by `copy-tree.sh` on main). | #140, and a mount test writing 400 files in one burst |
| Ubuntu's AppArmor profile for `fusermount3` refuses mount points under `/srv`, which `bench/write.sh` used. | The benchmark mounts under `/tmp` (`bf252d5`, in this pull request) |

Before macOS 27 moved to its VM, two partial runs on `host:main-mac` reached 806 and 407 passing rounds, with no interruptions.

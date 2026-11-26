# Step B gate

Step B of the write design is step A's writing on volumes with one-key software encryption, unlocked by passphrase ([WRITE-DESIGN.md](../WRITE-DESIGN.md#stages-and-gates)). Its gate runs step A's three parts at one commit on encrypted volumes, and adds three checks. Every crash state is searched for the plaintext its workload wrote. In every round with a file russet made, macOS appends to that file and rewrites part of it. The volume's crypto users must be the same after macOS's session as before it. All three parts passed on 2026-11-26 at russet commit `69daf5f`, tagged `gate/step-b`: main at `a2a3f2d` plus the gate's harness commits (#74). Main has since moved on by a change to one test (`crates/russet/tests/census.rs`, #157), which leaves the writer as it was.

| Part | Required | Result |
|---|---|---|
| Fuzzed operation sequences | 1,000,000 on `enc-new` and `enc-rolled` with no invariant failure or model mismatch | 1,000,000 clean |
| macOS round trips | 1,000 clean on each of macOS 27 and 26, unlocked by passphrase, `fsck_apfs` without `-F`; macOS appends to and rewrites russet's files and russet reads the result; crypto users and unlocking unchanged | 1,000 clean on macOS 27.2.1 (26B131), 1,000 clean on macOS 26.6.2 (25G83) |
| Crash states | every crash state of every one- and two-operation workload on `enc-new` and `enc-rolled` valid, and none holding the workload's plaintext | 672,136 on each, all valid, none with plaintext |

`harness/step-gate.sh` ran the three parts on spider (Ryzen 9 9955HX, 16 cores, Linux 7.3) from a copy of the commit. Its log is [step-b/gate.log](step-b/gate.log), and every round trip's result line is in [step-b/roundtrip-results.jsonl.gz](step-b/roundtrip-results.jsonl.gz).

```sh
RUSSET_COMMIT=69daf5f RUSSET_GATE_STEP=B harness/step-gate.sh
```

## Round trips

`roundtrip run --rounds 1000 --release 27 --release 26 --target 27=russet-macos27 --step B --templates enc-new-100,enc-rolled-100`, seed 1795653831, ran macOS 27.2.1 in the VM `russet-macos27` and macOS 26.6.2 in `russet-macos26`, in parallel, from 00:43 to 02:28 UTC, 572 an hour on each. Both VMs walk as root. No round was interrupted and run again.

Each release ran 200 chains of five rounds, 100 on each template. Both templates are 100 MiB, case-insensitive, and above the writer's 64 MiB free-space floor. `enc-new-100` was encrypted when it was created (passphrase `test-passphrase-5`). `enc-rolled-100` was filled first and then encrypted, so its volume has `APFS_INCOMPAT_ENC_ROLLED` (passphrase `test-passphrase-6`). Each round is step A's, with these changes:

1. On Linux, russet's writer unlocks the volume with the template's passphrase and applies 20 generated operations. It encrypts every block of file data and every catalog node it writes. `russet check` runs with the key, so it walks the decrypted catalog.
2. In the VM, `diskutil apfs listCryptoUsers` lists the volume's crypto users. Then `diskutil apfs unlockVolume` with the original passphrase runs before every `fsck_apfs -n -W` and every mount, since an unmount locks the volume again. `fsck_apfs` runs without `-F`, which does not work on an encrypted volume.
3. When the chain has a file russet created that holds data, macOS's 20 operations begin with two writes to the newest such file. The first appends 5,000 bytes at its end, and the second rewrites 4,097 bytes from offset 1, across the first block boundary. The model gets the same writes. After `fsck_apfs` and the second walk, the crypto users are listed again.
4. Back on Linux, `russet verify --passphrase-file` reads the image through the key and compares it with macOS's second walk, every file's hash included, and `russet check` checks it.

A round passes only if all of step A's conditions hold. Both of macOS's writes to russet's file must also return success, and the two lists of crypto users must be identical and non-empty. Where no later operation of macOS's reached the file, its hash in macOS's second walk must equal the model's.

| | macOS 27 | macOS 26 |
|---|---|---|
| Rounds | 1,000 passed | 1,000 passed |
| Rounds where macOS appended to and rewrote a russet file | 798 | 806 |
| of which the file's hash was compared with the model's | 472 | 457 |
| Crypto users unchanged | 1,000 | 1,000 |
| Median round | 5.3 s | 5.3 s |

In the other 202 and 194 rounds, the chain had no file yet that russet had created and written data to. In the rewritten rounds whose hash was not compared, a later operation of macOS's reached the file, for example a rename onto another spelling of a directory above it. Their content was still compared in step 4, where russet read the image macOS left and matched macOS's own walk, hash for hash.

Each list held one crypto user, the passphrase's disk user, with hint `hint` on `enc-new-100` and none on `enc-rolled-100`.

The main free queue grew during macOS's session in 977 rounds on each release, as in step A: macOS releases nothing from it in a session this short.

## Fuzzed sequences

`opfuzz run --sequences 1000000 --seed 0 --threads 24 --encrypted` cycled through `enc-new` and `enc-rolled` (each 40 MiB, with an eighth of the container as the free-space floor). It generated one million sequences of up to 24 operations, applied each to russet's writer with the volume's key and to the model, and checked the image against the model and the checker's invariants. The checker read the catalog decrypted. The writer's delta check confirmed that every new catalog node decrypted to a block whose checksum verified, and that every written range read back through its extent's `crypto_id`. None failed. None was refused at mount or stopped at the main queue's bound. It took 2,297 s, 435 sequences a second, alongside the round trips.

## Crash states

`opfuzz crash` recorded every write and flush of each of the 1,860 one- and two-operation workloads and judged every state a crash could leave. A state is valid if it mounts as the commit before or the commit after, with nothing lost that an `fsync` had returned. On these fixtures the judge also searches each state for plaintext. That plaintext is the target of every symlink the workload makes, and a 32-byte sample of what each write puts at the start of every file block it covers. The search covers each range the state's writes reached, widened so that a sample straddling the edge of a range is still found. The fixture's own image holds none of these strings. A state containing one fails as `Plaintext`.

| Fixture | Commits | Crash states | As before | As after | Either | Failed | Plaintext |
|---|---|---|---|---|---|---|---|
| `enc-new` | 2,232 | 672,136 | 638,712 | 30,564 | 2,860 | 0 | 0 |
| `enc-rolled` | 2,232 | 672,136 | 637,164 | 32,112 | 2,860 | 0 | 0 |

The test `plaintext_planted_on_an_encrypted_volume_is_caught` (`harness/opfuzz/tests/crash.rs`) plants an unencrypted write of a marker before a workload's first flush, and the judge fails that state as `Plaintext`. The sample of crash states sent to macOS (`harness/crash-macos.sh`) stays step A's, on `gpt`.

## Write benchmark

`bench/write.sh` measured the read-write mount on 2026-11-26 with russet as on main at `900c810`, which writes as the gate commit does. It ran on an encrypted image and on a plain one, three runs each. The encrypted image is a blank 8 GiB volume, encrypted when created, that macOS 27.2.1 made with `bench/make-write-image.sh <out> <passphrase>`. The plain image is step A's. `RUSSET_BENCH_PASSPHRASE_FILE` gave the passphrase to the mount, the read-only remount and `russet check`. The runs used the same scratch directory on spider's WD_BLACK SN770 as step A, removed afterwards. Each run waited for the one-minute load average to fall under 1, and every start was between 0.94 and 0.99.

| Workload | Encrypted runs | Median | Plain runs | Median |
|---|---|---|---|---|
| Write one 4 GiB file with `cp`, to the end of `russet unmount`, MiB/s | 267, 265, 266 | 266 | 303, 310, 310 | 310 |
| Read it back with fio, 1 MiB requests, after a read-only remount and a dropped page cache, MiB/s | 2,578, 2,337, 2,514 | 2,514 | 3,084, 2,938, 3,039 | 3,039 |
| `cp -r` 100,000 files of 1 to 8 KiB in 100 directories, files/s | 706, 711, 713 | 711 | 705, 686, 696 | 696 |
| Read them back with 8 readers, files/s | 65,792, 65,424, 66,053 | 65,792 | 66,231, 65,669, 66,932 | 66,231 |
| Write 1,000 files of 4 KiB, each `fsync`'d, files/s | 315, 312, 298 | 312 | 324, 324, 323 | 324 |

`russet check` found nothing after every run. Encryption costs 14% of the sequential write and 17% of the sequential read. Small files and `fsync` are level with the plain image within the spread of the runs. The plain `fsync` figure is above step A's 210, which was measured at `e95fec9`; the other plain figures are within 4% of step A's.

## Failures met on the way

The gate ran four times. Every stop came from the new round-trip checks of this pull request, not from russet's writer or checker, and each was fixed in `harness/roundtrip` before the next run. The fuzz and crash parts passed on all four.

| Run | What stopped it | Fix |
|---|---|---|
| `7b6680e` | Three rounds failed the rewrite check. It decided by comparing names whether macOS's later operations had touched the file, so it missed renames reaching it through another spelling on the case-insensitive volume, such as `FILES` for `files`. | `bf8a648`: apply macOS's later operations to the model, and compare only if the same node still holds the same content |
| `bf8a648` | One round failed it. macOS renamed a directory above the file, `d07`, to its own other spelling, `D07`. macOS stores the new spelling, while Linux, and so the model, keeps the old one, so the file was not found under the model's path. | `b45fe6d`: find the file by its inode in macOS's walks |
| `b45fe6d` | After 1,000 clean rounds on macOS 26 and 622 on macOS 27, a macOS 27 round never finished: `diskutil unmount` waited for three hours, with fseventsd in uninterruptible sleep. That round's macOS operations had renamed the fixture's FIFO over `.fseventsd/00000000002f1968`, a log that macOS had written in the round before. `harness/guest/fseventsd-fifo.sh` showed the same hang with macOS alone on the `enc-new-100` fixture, while a regular file in the FIFO's place unmounted in 10 s ([fseventsd.md](../format/fseventsd.md)). | `69daf5f`: neither side's operations rename anything into `.fseventsd` |

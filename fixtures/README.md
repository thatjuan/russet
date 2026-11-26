# Test images

Raw APFS images made on macOS 27.2.1 (26B131), each with a manifest of what it holds and the output of `fsck_apfs -n`. Every reader test compares an image in `out/` against its manifest.

| Image | Size | Container starts at | Volume | Passphrase | Content |
|---|---|---|---|---|---|
| `plain-ci` | 100 MiB | 0 | `PlainCI`, case-insensitive | | full matrix |
| `plain-cs` | 40 MiB | 0 | `PlainCS`, case-sensitive | | small matrix, plus `Case.txt` and `case.txt` |
| `plain-cs-100` | 100 MiB | 0 | `PlainCS100`, case-sensitive | | as `plain-cs`; large enough for the writer's 64 MiB free-space floor |
| `gpt` | 40 MB | 20480 (GPT, LBA 40) | `Gpt`, case-insensitive | | small matrix |
| `enc-new` | 40 MiB | 0 | `EncNew`, encrypted when created | `test-passphrase-1` (hint `hint`) | small matrix, plus `marker.txt` |
| `enc-new-100` | 100 MiB | 0 | `EncNew100`, encrypted when created | `test-passphrase-5` (hint `hint`) | as `enc-new`; large enough for the writer's 64 MiB free-space floor |
| `enc-rolled` | 40 MiB | 0 | `EncRolled`, encrypted after it was filled | `test-passphrase-2` | small matrix, plus `marker.txt` |
| `enc-rolled-100` | 100 MiB | 0 | `EncRolled100`, encrypted after it was filled | `test-passphrase-6` | as `enc-rolled`; large enough for the writer's 64 MiB free-space floor |
| `plain-ci-1g` | 1 GiB | 0 | `PlainCI1G`, case-insensitive | | as `plain-ci`; for the stage 1 soak, whose 500 rounds would reach the free-space floor of a 100 MiB image |
| `enc-new-1g` | 1 GiB | 0 | `EncNew1G`, encrypted when created | `test-passphrase-7` (hint `hint`) | as `enc-new`; for the stage 1 soak |
| `compressed` | 100 MiB | 0 | `Compressed`, case-insensitive | | compression matrix |
| `docid-100` | 100 MiB | 0 | `DocId100`, case-sensitive | | as `plain-cs-100`, with document ids on `files/size-0`, `files/size-1`, `files/size-4097`, `modes/0644`, `xattrs/small`, the hard-linked `links/a/file` and the `empty` directory |
| `enc-docid-100` | 100 MiB | 0 | `EncDocId100`, case-sensitive, encrypted when created | `test-passphrase-8` (hint `hint`) | as `docid-100`, plus `marker.txt` |
| `multi` | 1.2 GiB, sparse | 0 | `MultiCI`, `MultiCS` (case-sensitive) and `MultiEnc` (encrypted when created), indexes 0 to 2 | `test-passphrase-3` for `MultiEnc` | small matrix in each, plus `Case.txt` and `case.txt` in `MultiCS` and `marker.txt` in `MultiEnc` |
| `snapshots` (not made yet) | 60 MiB | 0 | `Snapshots`, case-insensitive | | snapshots `snap-a` and `snap-b`; see below |
| `enc-snap` (not made yet) | 40 MiB | 0 | `EncSnap`, encrypted when created | `test-passphrase-4` | small matrix in `a/` with `a/marker.txt`, snapshot `snap-1`, then edit step 1 |

Every encrypted volume unlocks as the "disk" user: `diskutil apfs unlockVolume <volume> -user disk -passphrase <passphrase>`.

## Regenerating

```sh
fixtures/make.sh all            # the first thirteen
fixtures/make.sh enc-new gpt    # some of them
```

It runs on a Mac as the normal user, without `sudo`, and needs only the tools macOS ships (`hdiutil`, `diskutil`, `aa`, `ditto`, `fsck_apfs`, Python 3). All thirteen take about a minute. Working files go to a temporary directory under `$TMPDIR`, and every image it attaches is detached on exit, also after a failure.

For each image `make.sh` creates the image, fills it with `content.py`, and detaches it. It then checks the raw file: `NXSB` must sit at byte 32 (20512 for `gpt`), and on the encrypted images the plaintext of `marker.txt` must appear zero times. Last, it reattaches the image read-only with the `owners` mount option, so the walk sees stored owners and changes nothing, saves `fsck_apfs -n -l` output (and stops unless both the container and the volume are reported OK), writes the manifest with `manifest.py`, detaches, and gzips the image.

`make-root.sh` makes the last three:

```sh
sudo fixtures/make-root.sh all          # snapshots, multi and enc-snap
fixtures/make-root.sh multi             # multi needs no root
```

Root is needed only to create snapshots with `fs_snapshot_create(2)` (falling back to Apple's `apfs_systemsnapshot`) and to mount them with `mount_apfs -s`. On a stock Mac root is not enough, so `snapshots` and `enc-snap` are not in `out/` yet; see [Snapshots](#snapshots). The script writes file contents as the user behind `sudo`, so stored owners match the other images, and gives its outputs in `out/` back to that user. It touches nothing but the images it creates: no `tmutil`, no change to the Mac's own disks or settings. It follows the same steps and checks as `make.sh`, with `fsck_apfs` passing every volume. Volume groups are left out on purpose; trying one as a normal user left `storagekitd` holding the image open (research note 05, section 4).

UUIDs and timestamps differ on every run, so a regenerated image is a new image; commit its manifest and fsck output with it. File contents come from `random.Random(<path>)` and do not change.

## Content

The full matrix, in `plain-ci`:

- `files/`: regular files of 0, 1, 4095, 4096, 4097 and 1,048,577 bytes.
- `sparse/8m-hole`: 8 MiB, with one byte at the end and a hole before it.
- `clones/`: `original` (192 KiB), `clone` made with `cp -c`, and `diverged`, a second clone whose middle 64 KiB were rewritten.
- `links/a/file` and `links/b/file`: one inode, two links.
- `symlinks/`: `relative`, `absolute`, `dangling`, and `long` with a 1,000-character target.
- `special/fifo`.
- `xattrs/small` with `user.small` (1 byte) and `xattrs/big` with `user.big` (8 KiB).
- `rsrc/file` with a 5,000-byte resource fork.
- `bigdir/`: 5,000 empty files.
- `deep/`: 60 nested directories with a file at the bottom.
- `empty/`.
- `names/`: two names of 255 bytes, one ASCII and one mostly `é`.
- `unicode/nfc/café` (U+00E9) and `unicode/nfd/café` (e, U+0301).
- `modes/0400`, `modes/0644`, `modes/0755`.
- `times/`: two files with modification times set by `touch -t` in UTC, 2000-01-02 03:04:05 and 2040-06-15 00:00:00.

The small matrix has the same kinds with regular files of 0, 1 and 4097 bytes, 200 files in `bigdir/` and 10 levels in `deep/`.

The compression matrix has one directory per algorithm, `aa-zlib`, `aa-lzvn`, `aa-lzfse`, `aa-lzbitmap` and `aa-copy`, each made with `aa extract -afsc <alg> -afsc-all` from an archive of `text-` files at 3 KiB, 200 KiB and 5 MiB and a 3 KiB `random-` file. `aa-copy` also gets `random-200k` and `random-5m`. The other four algorithms leave random data of that size uncompressed, so in their directories those files would only add 21 MiB of plain data that `plain-ci` already covers. A `ditto/` tree was copied from the boot volume with `ditto --hfsCompression`. The decmpfs types that resulted:

| Directory | 3 KiB files | `text-200k`, `text-5m` | `random-200k`, `random-5m` |
|---|---|---|---|
| `aa-zlib` | 3 | 4 | |
| `aa-lzvn` | 7 | 8 | |
| `aa-lzfse` | 11 | 12 | |
| `aa-lzbitmap` | 13 | 14 | |
| `aa-copy` | 9 | 10 | 10 |

In `ditto/`, `text-200k` and `sub/text-64k` have type 8 and `text-3k` was left uncompressed. The odd types hold the data inline in the `com.apple.decmpfs` attribute; the even types keep it in the resource fork.

Every volume also holds what macOS adds on its own: a `com.apple.provenance` attribute on each file and directory it created, and, depending on timing, a `.fseventsd` directory (in this set, only on `enc-new`). The manifests list both.

## Manifests

`out/<image>.manifest.json` has the image name, the macOS version, `container_offset` (bytes before the container superblock), the volume (`name`, `uuid`, `case_sensitive`, `encrypted`, `passphrase`) and one entry per path, one per line, sorted by path. The volume root itself has no entry.

- `path` is relative to the volume root, spelled as `os.listdir` returns it and written with `ensure_ascii`, so NFC and NFD names stay distinct.
- `type` is `file`, `dir`, `symlink` or `fifo`.
- `mode` is the permission bits; `uid`, `gid`, `nlink`, `inode`, `flags` (BSD flags, `st_flags`) and the times `mtime_ns`, `atime_ns`, `ctime_ns` and `btime_ns` (creation) come from `lstat`, the times read from `struct stat` itself because Python gives the creation time only as a float.
- `size` is the data length of a file or the target length of a symlink, and `null` for directories and FIFOs.
- `sha256` is of a file's content as read through macOS, so decompressed; `null` for anything but files.
- `symlink_target` is the link text.
- `decmpfs_type` is the `compression_type` field of `com.apple.decmpfs`, read with `getxattr` and `XATTR_SHOWCOMPRESSION`, or `null`.
- `other_case` and `other_form` record what macOS finds when the entry's name is looked up in its directory spelled another way: in upper case (lower case if it is upper case already), and in NFD (NFC if it is NFD already). Each is `{"name": <that spelling>, "found": <the stored name it finds, or null>}`, or `null` when the spelling is the name itself. `russet-model` computes the same spellings.
- `xattrs` maps each attribute that `listxattr` shows to its size and SHA-256. `com.apple.decmpfs` is never listed, and neither is the resource fork of a compressed file; any other resource fork appears as `com.apple.ResourceFork`.

`rewalk.sh all | <name>...` writes the manifests of the committed images again with the current `manifest.py`, attaching each image read-only, so the images do not change. It stops if any field the old manifest had would change.

The live volume of `snapshots` and `enc-snap` has the manifest `<image>.manifest.json`, and each snapshot has `<image>.<snapshot>.manifest.json`, walked through a read-only `mount_apfs -s` mount, whose header adds `"snapshot": "<name>"`. `multi` has one manifest per volume: `multi.ci`, `multi.cs` and `multi.enc`.

## Snapshots

`snapshots` holds the small matrix as tree A in `a/`, then:

1. `snap-a`.
2. Edit step 1 (`content.py edits-1`): rewrite the first 4 KiB of `a/files/size-4097`, delete `a/files/size-0` and all of `a/bigdir`, append to `a/files/size-1`, chmod `a/modes/0644` to 0600, rename `a/symlinks/relative` to `a/symlinks/renamed`. Then the small matrix again as tree B in `b/`.
3. `snap-b`.
4. Edit step 2: rewrite the first 4 KiB of `a/files/size-4097` again, delete `b/deep`, add `c/new` (10,000 bytes).

So `a/files/size-4097` has a different first block in `snap-a`, `snap-b` and the live volume.

`enc-snap` holds the small matrix and `marker.txt` in `a/`, then `snap-1`, then edit step 1.

### Why they are not made yet

`sudo fixtures/make-root.sh snapshots enc-snap` on macOS 27.2.1 (26B131) built and filled the first image, then failed at `snap-a` and detached everything:

```
fs_snapshot_create snap-a: Operation not permitted
Attempting creation of snapshot snap-a on volume: /tmp/russet-fixtures.1N7Jb7/mnt/rw
fs_snapshot_create: Operation not permitted
fs_snapshot_create failed on /tmp/russet-fixtures.1N7Jb7/mnt/rw
```

`fs_snapshot_create(2)` needs root and an entitlement. Apple grants the public one, `com.apple.developer.vfs.snapshot`, only on request through Developer Technical Support, and so far only to backup apps. Its tools with the private `com.apple.private.vfs.snapshot` (`apfs.util`, `fsck_apfs`, `asr`) have no verb that creates a snapshot. `apfs_systemsnapshot` has a snapshot entitlement, but its usage says "ARV must be disabled before this tool can be used" (the authenticated root volume), and it fails as shown, as root and as a user. `tmutil localsnapshot` is ruled out on this Mac, because it snapshots the Mac's own volumes.

Routes, none of them tried:

- **A throwaway macOS VM on main-mac with SIP and ARV off.** Create a VM, boot it into recoveryOS, run `csrutil disable` and `csrutil authenticated-root disable`, then copy `fixtures/` in and run `sudo fixtures/make-root.sh snapshots enc-snap`, so that `apfs_systemsnapshot` can take over, and copy `out/` back. This needs a VMPal VM that can boot into recoveryOS, and someone to type the admin password there, about an hour in all. It would give snapshots made by Apple's own driver. Whether `apfs_systemsnapshot` accepts a volume other than the system volume once ARV is off is unconfirmed. If it does not, the same VM can also run an ad-hoc signed helper with the entitlement after `nvram boot-args="amfi_get_out_of_my_way=1"`, which is also unconfirmed.
- **The entitlement from Apple.** Ask Developer Technical Support to grant `com.apple.developer.vfs.snapshot` to Juan's team, then sign a small helper that calls `fs_snapshot_create`. It needs no system changes, but Apple reviews each request closely and approves backup apps, so a refusal is likely, and the wait is days to weeks.
- **Linux on spider.** Build the linux-apfs-rw kernel module and apfsprogs there, as programs only and without reading their files (AGENTS.md allows this on spider), and have apfsprogs take the snapshots of an image made and filled on the Mac. Then check the result with `fsck_apfs` on the Mac and write the manifests there. No person is needed, as `sudo` on spider asks no password. Whether both build for kernel 7.3 is unknown, and the snapshots would be written by another implementation rather than by Apple's, which makes them a weaker reference.

Every route still needs `mount_apfs -s` on a Mac to walk the snapshots for their manifests. That step has not run yet either, and `mount_apfs` carries no snapshot entitlement, so it may need the VM as well.

## multi

`multi` is a sparse raw file of 1,288,699,904 bytes (`truncate -s 1229m`), attached with `-imagekey diskimage-class=CRawDiskImage` and formatted with `newfs_apfs`. A container takes one volume per 512 MiB, rounded up, so this is the smallest size that takes three; a fourth `addVolume` fails with -69493. It is 2.9 MB gzipped, but tests that unpack it should write the zeros as holes.

## Large deletes in progress

`large-delete-26` and `large-delete-27` are checkpoints macOS 26.6.2 and 27.2.1 wrote partway through deleting a 39 MB file of about 6,300 extents on a 128 MiB volume: the file's inode is under the private directory as `0x<inode>-dead`, with its size intact and 4,376 of its 6,376 extents left (`large-delete-26`) or none (`large-delete-27`). `harness/experiments/large-delete/run.sh` made them (the `small` layout, `LARGE_DELETE_KEEP=1`), and [docs/format/large-delete.md](../docs/format/large-delete.md) describes the state. They have no manifest; `crates/russet-core/tests/check.rs` checks that the checker accepts them.

`queue-past-limit-27` and `queue-past-limit-26` come from later runs of the same layout on macOS 27.2.1 and 26.6.2. Each is a checkpoint from the middle of the delete whose main free queue has more nodes than its `sfq_tree_node_limit` of 8: 14 and 11. `fsck_apfs -n -W` passed both. `crates/russet-core/tests/check.rs` checks that the checker accepts them with a note, and `crates/russet-write/tests/eligibility.rs` that the writer still refuses to start on one.

## Specimens we lack

Investigated on macOS 27.2.1 (26B131), Apple silicon, 2026-11-23, without `sudo` and without touching the Mac's own disks.

### A volume with a personal recovery key

No route works without a person and hardware.

- **A verb for external volumes: none.** `diskutil apfs` has no verb that adds a recovery user. `addVolume -passphrase` and `encryptVolume -user disk` add only the disk user. `listUsers` describes personal and iCloud recovery keys, and `encryptVolume` mentions a Recovery user only as a preflight for disks that contain macOS. `fdesetup changerecovery -personal` acts on the FileVault boot volume. Its manual offers `-device` for status commands but not for `changerecovery`.
- **dfvfs `apfs_encrypted.dmg`: no recovery record.** It is under Apache-2.0 (the dfvfs repository licence), 4,194,304 bytes, a GPT image with the container at byte 20480 despite its name. `russet info` lists one volume, `SingleVolume`, last modified by `apfs_kext (945.200.129)`, with a single unlock record: the disk user, 180,920 PBKDF2 iterations. A search found no other public APFS image with a published recovery key.
- **FileVault on a macOS installation on an external disk: needs a person.** Startup disks of Apple silicon Macs and of macOS VMs are bound to a Secure Enclave. Whether the records an Apple silicon Mac writes for an external startup disk can be unwrapped elsewhere is unconfirmed, so the safe source is an Intel Mac without a T2 chip.

Steps for someone with such a Mac and an external SSD of at least 64 GB that may be erased (about an hour):

1. Erase the SSD in Disk Utility as APFS, GUID partition map.
2. Install macOS from the Install macOS app onto the SSD and boot from it.
3. In Setup Assistant, create the local account `russet` with password `test-passphrase-5`; skip the Apple Account.
4. System Settings › Privacy & Security › FileVault › Turn On. Choose "Create a recovery key and do not use my iCloud account", and write down the key.
5. Wait until `fdesetup status` says encryption is finished, then shut down.
6. On another Mac, find the SSD's APFS partition with `diskutil list`, and copy it without mounting: `sudo dd if=/dev/rdiskNs2 of=recovery-key.img bs=4m`.
7. The copy is tens of gigabytes and holds an Apple installation, so it does not go in the repository. Keep it on spider under `/srv/russet/images` with a note giving the password and recovery key.

### A sealed system volume

Sealed volumes made by Apple are readable, but none of them is a macOS system volume.

- **Cryptex images: sealed, unencrypted, readable.** Xcode's Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`) is a 907 MB zlib UDIF image under `/System/Library/AssetsV2/com_apple_MobileAsset_MetalToolchain/`. It has a GPT and one `Apple_APFS` partition of 3,296,722,944 bytes, holding `MetalToolchainCryptex`. `diskutil` reports it "Sealed: Yes", "FileVault: No". `russet info` on a raw copy reports the volume sealed and unencrypted, 393 files, 0 snapshots, incompatible features 0x21, last modified by `apfs_sealvolume (2773.0.0.0.4)`. The iOS 26.4 Simulator runtime (8.5 GB, under `com_apple_MobileAsset_iOSSimulatorRuntime`) is also "Sealed: Yes", "FileVault: No"; it was not copied. Both are Apple software under Xcode's licence, so they are not committed. To make the copy, run `hdiutil attach -readonly -nomount -nobrowse <dmg>`, then `dd if=/dev/rdiskNs1 of=cryptex.img bs=4m`, then `hdiutil detach diskN`. `russet info` on `/dev/diskNs1` itself fails on macOS with "no NXSB magic at byte 32", although the magic is there, so read the copy.
- **They differ from a macOS system volume:** no System role, no volume group, and the seal is on the live volume rather than on a sealed snapshot. The boot volume here shows "Snapshot Sealed: Yes".
- **macOS restore images: encrypted.** In `UniversalMac_26.6.2_25G83_Restore.ipsw`, the system image is `094-96884-092.dmg.aea` (10.3 GB), an Apple Encrypted Archive whose key comes from Apple's key service. Not tried.
- **macOS VM disks: needs a throwaway VM.** VMPal stores VM disks as ASIF (`disk.asif`), not raw. Reading one means attaching a VM's disk, which was not done to the VMs on this Mac. Steps: create a new macOS VM from the base OS, finish setup without FileVault and shut it down. Attach its disk with `diskutil image attach --readOnly --noMount disk.asif`, copy the APFS partition with `dd` as above, detach, and run `russet info` on the copy. Its System volume should be sealed. Whether its Data volume can be read without the VM's Secure Enclave (kept in `aux.img`) is what this would show.

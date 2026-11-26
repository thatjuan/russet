# Allocation zones

`sm_datazone` starts 344 bytes into the version 1 space-manager object. It has eight 136-byte records for the main device, then eight for the Fusion tier-2 device. Apple gives the field layout on pp. 160–162 of the [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf).

| Offset within a record | Bytes | Field |
|---:|---:|---|
| 0 | 16 | Current bounds, two little-endian 64-bit block addresses |
| 16 | 112 | Seven pairs of previous bounds, in physical slot order |
| 128 | 2 | Zone ID |
| 130 | 2 | Previous-boundary index |
| 132 | 4 | Reserved |

A pair describes a half-open block range. `(0, 0)` is the uninitialized pair. An all-zero record is an unused slot. A record can also have a nonzero ID with no current or previous bounds, as the USB drive does immediately after format.

## USB SSD

The specimen is a single-volume, software-encrypted APFS container on a 1 TB USB SSD, last written by `apfs_kext (3288.41.1)`. It has 244,139,436 blocks of 4,096 bytes, 7,451 chunks of up to 32,768 blocks, 60 directly listed chunk-info blocks and a one-block internal-pool bitmap. The space manager has flags 1, version 1 and fixed size 2,520. `russet info` and `probe` opened the partition read-only on Linux. The checkpoint probe found 58 complete checkpoints and the space-manager copy in each matched that checkpoint's xid.

| Main slot | Zone ID | Current bounds at xids 3–58 | Previous slots 0–6 | Previous index | Reserved |
|---:|---:|---|---|---:|---:|
| 0 | 1 | [2,326,528, 2,359,296) | All (0, 0) | 0 | 0 |
| 1 | 2 | [2,359,296, 2,392,064) | All (0, 0) | 0 | 0 |
| 2 | 3 | [2,392,064, 2,424,832) | All (0, 0) | 0 | 0 |
| 3 | 4 | [2,424,832, 2,457,600) | All (0, 0) | 0 | 0 |

Main slots 4–7 and every tier-2 slot are entirely zero at every xid. At xids 1 and 2, slots 0–3 already have their IDs and the remaining fields are zero. The bounds first appear at xid 3. Each active range is one 128 MiB chunk. They cover chunks 71–74 and stay byte-for-byte identical through xid 58.

A read-only catalog walk at xid 58 counted physical file-extent blocks in each chunk. A separate checker walk counted reachable metadata outside the fixed areas.

| Chunk | Zone ID | Blocks in file extents | Largest file extent starting here, blocks | Reachable metadata blocks |
|---:|---:|---:|---:|---:|
| 1 | | 0 | | 57 |
| 35 | | 0 | | 12 |
| 70 | | 6,678 | 4,317 | 0 |
| 71 | 1 | 70 | 1 | 2 |
| 72 | 2 | 5 | 2 | 0 |
| 73 | 3 | 7 | 3 | 0 |
| 74 | 4 | 711 | 4 | 0 |
| 75 | | 11,270 | 5,207 | 0 |

The matching extent sizes and zone IDs suggest the zones group small allocations by request size in blocks. Most file-extent blocks and metadata blocks on this specimen are outside the zones.

## Disk images and validation

In [experiment #51](space-manager-scale.md#allocation-zones), macOS 27 left all records zero on sparse images from 1 GiB through 8 TiB. In a separate run on macOS 27.2.1 (26B131), `diskutil eraseDisk APFS … GPT` on a raw disk image with a container of exactly 244,139,436 blocks again left the records zero, including after a mount, a 1 MiB write and clean unmount. The result held for a software-encrypted volume on an otherwise equivalent image. Linux reports the USB specimen as nonrotational. Disk Utility reports the test images as virtual and does not expose a solid-state flag for them. Size and software encryption alone did not reproduce the zones.

On the same macOS release, a fresh 24 GiB disposable APFS image was cloned for each test below. The test changed only the zone table and recomputed its space-manager checksum. `fsck_apfs -n -W` checked the result before any mount. The unchanged control and the copy with the four USB drive ranges both passed. A native mount, a 1 MiB write and a clean unmount preserved the latter table.

| Edited field | `fsck_apfs -n -W` |
|---|---|
| Current or previous bounds with `start <= end <= block_count`, where `start` and `end - start` are below `block_count` | Pass |
| Reversed bounds, a nonzero start with zero end, a range covering the entire device, or a start at the device's end | Fail |
| Zero start, unaligned bounds, or overlap between current ranges | Pass |
| IDs 1 through 4, including ID 2 in slot 0 | Pass |
| IDs 5–8, or a duplicate nonzero ID on the same device | Fail |
| The same ID on both devices | Pass |
| ID zero with nonzero bounds or index | Fail |
| Previous index 0, 1, 2 or 6, including when the indexed slot is empty | Pass |
| Previous index 7 | Fail |
| Nonzero reserved word, including in a slot with ID zero and every other field zero | Pass |

The bounds history on the USB specimen does not show any rotations. The image tests establish which fields macOS validates and that native writes preserve an injected table. They leave the mapping from IDs to allocation classes, the media conditions that enable zones and the rule for rotating boundaries open.

A placement test started from identical clones of the 24 GiB image. It compared the original zero table, IDs 1–4 with empty bounds, four contiguous one-chunk ranges covering the control's file writes, and four zones spanning the entire container. On every clone, macOS placed three synced files of 4 KiB, 1 MiB and 64 MiB at blocks 195,010, 195,011 and 195,267 respectively, measured with `F_LOG2PHYS_EXT`. The longest file crossed from the first injected chunk into the second. Every table remained intact after unmount and each copy passed `fsck_apfs -n -W`. This image setup accepts zone metadata but does not exercise zoned allocation. [Format question #220](https://github.com/thatjuan/russet/issues/220)

## Static placement in russet

A request for one to four blocks first looks for a contiguous run in the current range whose ID matches the request size. If that range has no fit, or if there is no matching range, russet searches outside the union of all current zones. A scattered write looks for a fit for the entire request in its zone before taking any fragments from outside the zones. All searches use the committed bitmap and respect pending reservations.

Each commit carries the table forward byte for byte, including previous bounds, the history indices and the reserved words. The delta checker requires the candidate table to equal the committed one.

## Compatibility test

A disposable APFS image with software encryption used the USB specimen's exact container size, chunk size and allocation-zone table. The source SSD stayed read-only. The russet writer committed five files of one through five blocks, each in its own transaction. The first four data extents landed in chunks 71, 72, 73 and 74 respectively. The five-block extent landed in chunk 1. `russet check` reported zero findings and the 2,176-byte table was unchanged.

Both VM round trips ran under the harness locks. Each ran `fsck_apfs -n -W` after russet's commits, mounted the image read-write, synced a new file using `F_FULLFSYNC`, unmounted and ran fsck again. Both fsck passes, the checks of all five russet file hashes and the readback of the native file succeeded on each release. The zone table remained unchanged.

| Release | After russet | After native write | Outside-zone control |
|---|---|---|---|
| macOS 27.2.1 (26B131) | Pass at xid 13 | Pass at xid 17 | Pass at xid 9 |
| macOS 26.6.2 (25G83) | Pass at xid 13 | Pass at xid 17 | Pass at xid 9 |

For the placement control, russet wrote a four-block file before the zone table was seeded. Its extent landed in chunk 1. After seeding, the bitmap confirmed that all 32,768 blocks in zone 4 were free. Both releases accepted the extent outside the zones. The macOS 27.2.1 host separately passed the same checks and native write.

# `crypto_id` and extent flag 0x01 on encrypted volumes

On a one-key software-encrypted volume, every file extent with data that macOS writes has `crypto_id` equal to its first physical block and flag 0x01 in the top byte of `len_and_flags`, as research note 04 found on all 75 such extents in the fixtures. This page records which other values macOS 27.2.1 (26B131) and macOS 26.6.2 (25G83) accept, from patched copies of the fixture `enc-new`, and states the rule a writer follows. Both releases gave identical results.

The scripts are in [harness/experiments/encrypted-extents/](../../harness/experiments/encrypted-extents/), with each VM's results in its `results/` folder.

## Method

`run.sh` makes each variant from `fixtures/out/enc-new.img.gz` with `encpatch`, a tool in the experiment's folder built on russet's reader. It unlocks the volume, finds the catalog leaf that holds the extent record, decrypts the leaf, changes the record, recomputes the checksum over the plaintext and encrypts the leaf again with its own block as the tweak. For B and B4 it also re-encrypts the extent's two data blocks for the new tweak. Before any VM ran, `russet verify` read B back as the manifest says and A with one wrong file, which checks the tool.

In the VM, `guest.sh` attaches each variant, unlocks the volume, runs `fsck_apfs -n -W -l`, mounts it read-only and walks it with the fixtures' manifest walker. It then mounts it read-write, writes a new 5,000-byte file, overwrites the first 4 bytes of the patched file in place, unmounts, and checks and walks again. `analyze.py` compares both walks with the fixture's manifest and reads the extents macOS left with `encpatch`.

## Results

The patched file is `/files/size-4097` (2 blocks at block 184) unless the row says otherwise.

| Variant | Patch | `fsck_apfs` | Mounts | Data read | After macOS wrote |
|---|---|---|---|---|---|
| base | none | OK | yes | correct | OK; overwrite in place keeps block 184 and `crypto_id` 184 |
| A | `crypto_id` 1184, data left as is | OK | yes | the file reads as other bytes, with no error | OK; overwrite in place, `crypto_id` kept at 1184, file still wrong |
| B | `crypto_id` 1184, data re-encrypted for it | OK | yes | correct | OK; overwrite in place, `crypto_id` kept at 1184, file correct |
| B4 | `crypto_id` 4 (`CRYPTO_SW_ID`), data re-encrypted for it | OK | yes | correct | OK; as B, `crypto_id` kept at 4 |
| C | flag 0x01 cleared on `/files/size-1` | error: "file extent (id 20): extent crypto flag missing on encrypted volume"; "fsroot tree is invalid" | yes | correct | the same error; macOS overwrote in place and left the flag clear |
| D | flag 0x01 set on the 8 MiB hole of `/sparse/8m-hole` | OK | yes | correct | OK; the write into the hole made new extents (blocks 454 and 456–458, `crypto_id` equal to the block, flag set), and macOS rewrote the rest of the hole with the flag clear |
| E | the unchanged container moved 1 MiB into a GPT disk, so device and container block numbers differ by 256 | OK | yes | correct | OK; the new file's extent has block 442 and `crypto_id` 442, counted from the container's start |

In every variant the new file macOS wrote got one extent with `crypto_id` equal to its first block (442) and flag 0x01.

## The rule

- `crypto_id` is the tweak and nothing else. The unit number of the 512-byte unit u of block i of an extent is (`crypto_id` + i) × 8 + u for 4 KiB blocks; the extent's physical address plays no part. macOS reads any value correctly as long as the data was encrypted for it (B, B4), and `fsck_apfs` accepts any non-zero value (A, B, B4). Neither checks it against the block, so a wrong tweak passes both and reads as garbage (A).
- Block numbers in that sense are counted from the container's start, whatever the partition's offset on the disk (E).
- macOS writes `crypto_id` equal to the first physical block for every extent it creates, and keeps an existing extent's `crypto_id` when it overwrites the extent in place. It was never seen writing any other value for a new extent.
- Flag 0x01 is required on every extent with data on an encrypted volume. `fsck_apfs` reports its absence as an error and the volume as invalid. The kernel ignores it when reading: C reads correctly. As far as the evidence goes, the flag marks an extent whose blocks are encrypted, for `fsck_apfs`'s consistency checks; the decryption itself uses `crypto_id` alone.
- A hole carries no flag in what macOS writes. A flag on a hole passed `fsck_apfs` (D), although its binary holds the message "extent crypto flag set on sparse extent"; a writer should not rely on that.

The reference is wrong twice here. Its page 37 says every extent's `crypto_id` is `CRYPTO_SW_ID` on a software-encrypted volume, which macOS never writes, although it accepts such an extent when the data matches (B4). Its page 104 says file extents have no flags.

## What this means for WRITE-DESIGN.md "Encrypted volumes"

The design's rule stands as written and needs no correction: a new extent stores its first physical block as `crypto_id`, is encrypted with the tweak counted from that block, sets flag 0x01, and holes carry neither. It is the only pattern macOS itself writes, and the experiment shows it is also what `fsck_apfs` requires of the flag. Three points are now settled by evidence:

- A writer could relocate ciphertext without re-encrypting it by keeping its `crypto_id`, as macOS does for clones. The design's choice to decrypt and re-encrypt relocated data, storing the new block as `crypto_id`, remains a choice, made because it keeps every extent in the pattern macOS writes.
- The pre-commit check that decrypts every new extent with its recorded `crypto_id` is necessary: variant A shows that neither `fsck_apfs` nor a mount notices a wrong tweak.
- macOS overwrites encrypted extents in place with their recorded `crypto_id`, so an extent russet writes with any valid `crypto_id` stays readable after macOS modifies it.

## A harness fix found on the way

`harness/guest/fsck.sh` used to add `-F` when a volume was unlocked. On both releases `-F` makes `fsck_apfs` check the container's device as if it were the volume, read the encrypted catalog without its key and report the unmodified `enc-new` corrupt. Without `-F`, an unlocked volume is checked with the key the kernel holds; a locked one fails with "failed to enable crypto I/O mode". `fsck.sh` no longer adds `-F`, and `check.sh` unlocks an encrypted volume before checking it. Unmounting relocks an encrypted volume, so `guest.sh` unlocks before every check and mount.

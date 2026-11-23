# Test images

Raw APFS images made on macOS 27.2.1 (26B131), each with a manifest of what it holds and the output of `fsck_apfs -n`. Every reader test compares an image in `out/` against its manifest.

| Image | Size | Container starts at | Volume | Passphrase | Content |
|---|---|---|---|---|---|
| `plain-ci` | 100 MiB | 0 | `PlainCI`, case-insensitive | | full matrix |
| `plain-cs` | 40 MiB | 0 | `PlainCS`, case-sensitive | | small matrix, plus `Case.txt` and `case.txt` |
| `gpt` | 40 MB | 20480 (GPT, LBA 40) | `Gpt`, case-insensitive | | small matrix |
| `enc-new` | 40 MiB | 0 | `EncNew`, encrypted when created | `test-passphrase-1` (hint `hint`) | small matrix, plus `marker.txt` |
| `enc-rolled` | 40 MiB | 0 | `EncRolled`, encrypted after it was filled | `test-passphrase-2` | small matrix, plus `marker.txt` |
| `compressed` | 100 MiB | 0 | `Compressed`, case-insensitive | | compression matrix |

Both encrypted volumes unlock as the "disk" user: `diskutil apfs unlockVolume <volume> -user disk -passphrase <passphrase>`.

## Regenerating

```sh
fixtures/make.sh all            # all six
fixtures/make.sh enc-new gpt    # some of them
```

It runs on a Mac as the normal user, without `sudo`, and needs only the tools macOS ships (`hdiutil`, `diskutil`, `aa`, `ditto`, `fsck_apfs`, Python 3). All six take about half a minute. Working files go to a temporary directory under `$TMPDIR`, and every image it attaches is detached on exit, also after a failure.

For each image `make.sh` creates the image, fills it with `content.py`, and detaches it. It then checks the raw file: `NXSB` must sit at byte 32 (20512 for `gpt`), and on the encrypted images the plaintext of `marker.txt` must appear zero times. Last, it reattaches the image read-only with the `owners` mount option, so the walk sees stored owners and changes nothing, saves `fsck_apfs -n -l` output (and stops unless both the container and the volume are reported OK), writes the manifest with `manifest.py`, detaches, and gzips the image.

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
- `mode` is the permission bits; `uid`, `gid`, `nlink`, `inode` and `mtime_ns` come from `lstat`.
- `size` is the data length of a file or the target length of a symlink, and `null` for directories and FIFOs.
- `sha256` is of a file's content as read through macOS, so decompressed; `null` for anything but files.
- `symlink_target` is the link text.
- `decmpfs_type` is the `compression_type` field of `com.apple.decmpfs`, read with `getxattr` and `XATTR_SHOWCOMPRESSION`, or `null`.
- `xattrs` maps each attribute that `listxattr` shows to its size and SHA-256. `com.apple.decmpfs` is never listed, and neither is the resource fork of a compressed file; any other resource fork appears as `com.apple.ResourceFork`.

Images that need root (snapshots, several volumes, volume groups) are not here; see issue #10.

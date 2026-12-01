# russet(1)

## Name

russet - mount APFS volumes on Linux, and write new files to plain ones

## Synopsis

```
russet info <DEVICE> [--json] [--recover-block0]
russet mount <DEVICE> <MOUNTPOINT> [OPTIONS]
russet unmount <MOUNTPOINT>
russet verify <DEVICE> --manifest <FILE> [OPTIONS]
russet census <BEFORE> <AFTER> [--json] [--compare <FILE>] [OPTIONS]
russet check <DEVICE> [--json] [OPTIONS]
russet repair-block0 <IMAGE> [--write]
russet rollback <DEVICE>
russet --version
```

## Description

russet reads Apple File System containers from a block device, a partition, a whole disk with a GUID partition table, or a raw image file. `info` describes a container, `mount` serves one of its volumes over FUSE, read-only unless asked to write, `unmount` ends a read-write mount, `verify` reads a whole volume and compares it with a fixture manifest, `census` lists what changed between two states of one volume, and `check` checks every invariant of a container's metadata.

`<DEVICE>` is the image file or device. A device node normally belongs to root, so reading one needs root or membership of the group that owns it.

## russet info

Lists the container (UUID, block size, block count, size, transaction id) and the details and mount eligibility of each volume. An encrypted volume shows as locked because `info` uses no password. On Linux block devices, `writable: yes` means the current user and volume qualify for writing once the mount flags and acknowledgement are supplied. The text output shows device warnings beneath the container. JSON on a Linux block device includes a `device_warnings` array.

| Option | Meaning |
|---|---|
| `--json` | Print one JSON object with a `container` and a `volumes` array instead of text. |
| `--recover-block0` | Find the checkpoint ring if the container's block 0 is damaged. See [Recovery](#russet-repair-block0). |

## russet mount

Mounts one volume, or one snapshot of it, on `<MOUNTPOINT>`, an existing directory. Linux only.

The mount is `ro` (`rw` with `--read-write` on a volume that may be written), `nosuid`, `nodev` and `default_permissions`, with the device as its source. Root mounts of block devices use `fuseblk.russet` and hold the device in the kernel until unmount. Image mounts and unprivileged mounts use plain FUSE. Usage, unlock and format errors are checked before the mount is made. Without `--foreground` the command returns once the mount is ready and the server keeps running in the background until the volume is unmounted.

With no secret option, an encrypted volume's password or personal recovery key is read from the terminal. Every unlock record of the volume is tried, unless `--user` names one.

| Option | Meaning |
|---|---|
| `--volume <NAME\|N>` | The volume, by name or by index in the container. Required when the container has more than one. |
| `--snapshot <NAME\|XID>` | Mount this snapshot of the volume, by name or by transaction id. |
| `--passphrase-fd <N>` | Read the password or recovery key from file descriptor N, up to the first newline. |
| `--passphrase-file <PATH>` | Read the password or recovery key from this file, up to the first newline. |
| `--key-file <PATH>` | Read the raw 32-byte volume key from this file. Meant for tests. |
| `--user <UUID>` | Try only the unlock record with this UUID, as `info` lists it. |
| `--owner <mounter\|disk>` | `mounter` (the default) shows every file as owned by the user who mounted, which under `sudo` is the user who ran it (`SUDO_UID` and `SUDO_GID`); `disk` shows the user and group ids stored on disk, and a read-write mount stores the creator's ids on new files and the ids `chown` gives. |
| `--allow-other` | Let other users see the mount. Unprivileged users need `user_allow_other` in `/etc/fuse.conf`. |
| `--threads <N>` | FUSE worker threads. Default: one per CPU, at most 16. |
| `--cache-mb <N>` | MiB of cache for decoded metadata and per-file state, at least 16. Default: 320. |
| `--foreground` | Stay attached to the terminal and log to standard error. |
| `--no-sandbox` | Keep the capabilities and skip the Landlock rules after mounting. For debugging. |
| `--recover-block0` | Find the checkpoint ring if the container's block 0 is damaged. The mount is read-only. |
| `--read-write`, `--read-write=require` | Ask for a writable mount. The volume must pass the tests in [Writing](#writing). Russet mounts a refused volume read-only and prints the reasons. With `=require` the command fails with exit code 6. Incompatible with `--snapshot` and `--recover-block0`. |
| `--i-have-a-backup` | Acknowledge a backup before writing to a block device. Requires `--read-write` to enable writes. |
| `--yes-i-typed-it=<VOLUME>` | Supply the exact volume name without a prompt. Required for block-device writes when standard input is outside a terminal. |
| `--allow-untested-macos` | With `--read-write`, write to a volume last written by a macOS release russet has not been tested against. Every other refusal stands. For testing by hand: russet has not checked what that release writes, and the volume could be damaged. |

At most one of `--passphrase-fd`, `--passphrase-file` and `--key-file` may be given.

After mounting, as root, the server raises the mount's read-ahead window to 4 MiB. An unprivileged mount cannot, and prints the command that does it.

### The server and its sandbox

A mount runs as two processes. The server reads the device and answers the kernel. Once the mount exists and before it serves the first request, it sets `no_new_privs`, drops every capability if it runs as root, and applies a Landlock rule set that allows no file-system access and, on Linux 6.7 and later, no TCP bind or connect. It keeps the descriptors it already holds: the device, `/dev/fuse` and standard error. If the kernel has no Landlock, the server logs one warning and runs without it.

A server confined that way cannot unmount, so its parent, the keeper, stays unconfined and holds nothing but the mount point. The keeper unmounts lazily when the server asks, when it gets a signal itself, and when the server dies, and it exits with the server's exit code.

### Signals

`SIGTERM`, `SIGINT` and `SIGHUP`, sent to either process, unmount the volume lazily: open files stay readable until they are closed, then both processes exit. `SIGUSR1` makes the server log its request and cache counters. `fusermount3 -u <MOUNTPOINT>`, or `umount` for a mount made by root, also ends both processes.

### Writing

A writable mount supports these operations when the volume passes the [write design's eligibility checks](../WRITE-DESIGN.md#what-a-read-write-mount-accepts).

- New files, directories and symlinks, anywhere a directory does not keep statistics, with names whose case folding russet can reproduce. They are stored with owner and group 99, macOS's unknown owner, which macOS shows as whoever looks; `chown` is accepted and leaves the stored ids alone. Under `--owner=disk` a new file stores its creator's ids and `chown` stores the ids it is given.
- Hard links to regular files, with the sibling records macOS writes.
- On eligible entries, including those from before the mount: rename, within a directory, across directories and over another entry, `chmod`, `touch`, and setting and removing user attributes. A value above 3,804 bytes is stored in a data stream, as macOS stores it. A file replacing an entry with a document identifier takes that identifier. Renaming one tracked directory over another, or replacing a tracked file that keeps another name when both files have identifiers, returns `EOPNOTSUPP`.
- It can write, append to and truncate regular files from before the mount. Every changed block is written to a new allocation, and a write to a clone gives it its own data stream, leaving the files it shared data with unchanged. The first nonempty write or size-changing truncate of a compressed file rewrites it as an ordinary file with the change applied, in one commit, and a truncate to zero drops the compressed storage without decoding it; a writable open, an empty write or a truncate to its own size leaves it compressed, and one whose ordinary form does not fit returns `ENOSPC` and stays compressed. A file with space allocated past its rounded end, a compressed clone, or a clone in a layout russet has not verified, returns `EOPNOTSUPP`.
- It can unlink regular files, symlinks, FIFOs, sockets and device nodes and remove empty directories, including entries from before the mount. Deletion under directory statistics and deletion of dataless or purgeable objects return `EPERM`. When cleanup would exceed one checkpoint, deletion returns `ENOSPC` and leaves the name in place.
- FIFOs, sockets and character and block device nodes. A device number macOS's `dev_t` cannot hold, with a major above 255 or a minor above 2^24 - 1, returns `EINVAL`.
- `fallocate` returns `EOPNOTSUPP` and `copy_file_range` falls back to an ordinary copy, as on Linux filesystems without them. A rename with `RENAME_EXCHANGE` or `RENAME_WHITEOUT` returns `EINVAL`.

A volume encrypted in software with one key ("APFS (Encrypted)") is written once it is unlocked, with the same secret options as a read-only mount. New data and catalog nodes are encrypted as macOS encrypts them, and the keybags and crypto fields stay intact. Russet refuses other kinds of encryption, containers of more than one volume, volumes with snapshots, a role or a seal, and volumes last written by an untested macOS release. `russet info` gives the reasons. The device or image must be available to hold exclusively.

Writes go to the device as they arrive. The records that make them visible are committed at `fsync` or `fsyncdir`, which return once the commit is on the device; five seconds after the first uncommitted change; one second after writing goes idle; and at unmount. Before the first commit the server saves what it will overwrite to `<image>.russet-rollback`.

Before the main free queue's bound or the free-space floor would refuse a commit, the mount commits what it has, and once not even one more change fits it becomes read-only with nothing lost: `fsync` still succeeds, every change answers `EROFS`, and a `write` that meets the floor first answers `ENOSPC`. A writable macOS session with enough transactions or allocation pressure can drain the queue. A commit that fails otherwise also makes the mount read-only, and what was not yet committed is lost.

An open descriptor remains readable after the file loses its last name. The last close reclaims its data. If an interrupted session leaves a file awaiting cleanup in the APFS private directory, mount the volume read-write on macOS to recover it.

Use `russet unmount` to wait for the last commit of a read-write image mount. A plain `umount` or `fusermount3 -u` of an image mount can return before the commit finishes. A lazy unmount (`umount -l`) also returns without waiting for the server, including on `fuseblk`.

### Writing to a block device

Run `russet mount` as root with `--read-write --i-have-a-backup`. When standard input is a terminal, russet warns that write support is new and a defect could damage the volume, and asks you to type its exact name. Use `--yes-i-typed-it=<VOLUME>` to supply the name in a script. The keeper checks for exclusive access before mounting and the `fuseblk` mount holds the device until unmount. A holder such as device-mapper or a mounted partition can prevent the claim. The kernel must allow raw writes to mounted block devices.

Russet prints one warning each for a reported write-through or absent write cache, a rotational device, and a USB device. Linux skips cache flushes in write-through mode, so a power cut can lose a commit. The USB warning includes the bridge vendor and product IDs. `russet info` prints the same device warnings.

Before the first write, russet saves block 0, both checkpoint rings, the internal pool and its bitmap ring in `/var/lib/russet/rollback/<container-uuid>.bin` and prints the path. It adds the original bytes of ordinary blocks before writing them. Device mounts use the same free-queue release policy as image mounts. An I/O error stops the server with exit code 1 and logs the last known durable checkpoint.

Run `umount` and wait for it to return before unplugging.

## russet unmount

Commits what a read-write mount has staged, writes block 0, unmounts, and returns once the server has exited, asking it over a socket in the user's runtime directory. Linux only. It exits 0 when the last commit succeeded, 1 when it failed (the image then holds the commit before it), and 2 when the mount point has no read-write russet mount of this user. It takes no options.

## russet verify

Opens the volume as `mount` does, without FUSE, reads every path, and compares each with the fixture manifest given by `--manifest`: type, mode, owner, size, SHA-256 of the content, link count, inode number, the four times, BSD flags, symlink target, extended attributes, compression type, and what a lookup of the name in its other case and normalisation form finds. A `null` inode number or time in the manifest, as in one written from the writer's model, matches anything. It prints a summary and exits 1 if anything differs. It never prompts, so an encrypted volume needs a secret option. It builds and runs on macOS too.

| Option | Meaning |
|---|---|
| `--manifest <FILE>` | The fixture manifest to compare with. Required. |
| `--recover-block0` | As for `mount`. |
| `--volume <NAME\|N>` | As for `mount`. |
| `--snapshot <NAME\|XID>` | As for `mount`. |
| `--passphrase-fd <N>` | As for `mount`. |
| `--passphrase-file <PATH>` | As for `mount`. |
| `--key-file <PATH>` | As for `mount`. |
| `--user <UUID>` | As for `mount`. |

## russet census

Opens the same volume in two images, `<BEFORE>` and `<AFTER>`, and lists every record added, removed or changed between them, with each field that differs. It covers the container superblock, the head of the space manager, the container's and the volume's object maps, the volume superblock, every catalog record and the extent-reference tree. Fields are named as in the on-disk structures; values are decimal, names are quoted, and other bytes are hex. It ends with the number of records that differ, and exits 0.

With `--compare`, it reads a census of the same change written earlier with `--json`, takes out of both every block address, xid, checksum and time, and the changes left with nothing else, and prints what each has that the other lacks. It exits 1 if anything is left. This compares russet's writer with macOS: run the same operation on copies of one image, take the census of macOS's result with `--json`, and compare russet's against it.

| Option | Meaning |
|---|---|
| `--json` | Print JSON instead of a table: `{"changes": [{"section", "change", "record", "fields": [{"name", "before", "after"}]}]}`; with `--compare`, `{"only_here", "only_there"}`. |
| `--compare <FILE>` | The census to compare with. |
| `--recover-block0` | As for `mount`, in both images. |
| `--volume <NAME\|N>` | As for `mount`, in both images. |
| `--snapshot <NAME\|XID>` | As for `mount`. |
| `--passphrase-fd <N>` | As for `mount`; the same secret opens both images. |
| `--passphrase-file <PATH>` | As for `mount`. |
| `--key-file <PATH>` | As for `mount`. |
| `--user <UUID>` | As for `mount`. |

## russet check

Checks every invariant of the container's metadata, as the writer does before a commit: objects and their checksums, types, identifiers and xids; that the blocks referenced equal the blocks allocated; the free counts; every object-map mapping; B-tree order and counts; directory entries, names, hashes, child and link counts; data streams and volume counters; the free queues; and the encryption pattern of extents. Each finding is printed with its invariant's number and name, the block or object concerned, and what is wrong, followed by notes on what could not be checked. It exits 1 if anything is found. An encrypted volume without its secret is checked as far as its plaintext structures go, and a note says so.

| Option | Meaning |
|---|---|
| `--json` | Print `{"findings": [{"invariant", "name", "block", "object", "message"}], "notes": [...]}` instead of text. |
| `--recover-block0` | As for `mount`. |
| `--volume <NAME\|N>` | The encrypted volume the secret unlocks. Without it, the secret goes to the container's only encrypted volume. |
| `--passphrase-fd <N>` | As for `mount`. |
| `--passphrase-file <PATH>` | As for `mount`. |
| `--key-file <PATH>` | As for `mount`. |
| `--user <UUID>` | As for `mount`. |

## russet repair-block0

Finds the newest valid checkpoint in the descriptor ring of a raw APFS or GPT image file when block 0 is unreadable or its checksum fails. The dry run prints the selected checkpoint and image byte offset. If block 0 already verifies, the command exits successfully without a repair. A GPT partition must start on a 4 KiB boundary for this command.

Recovery searches the first 16 MiB of the container for a checkpoint superblock and then reads its entire descriptor ring. It verifies the ring's geometry, checkpoint maps and mapped ephemeral objects. Repair refuses a ring with conflicting geometry or unreadable descriptor slots, or one where a normal open would choose a different checkpoint. Use `--recover-block0` for read-only access before applying the repair.

| Option | Meaning |
|---|---|
| `--write` | Lock the image, copy the verified checkpoint superblock to block 0 and flush the change. |

## russet rollback

Restores an image byte for byte from its `<image>.russet-rollback` file. On Linux, run as root to restore a block device from `/var/lib/russet/rollback/<container-uuid>.bin`. Unmount the volume before running rollback. Russet holds the target exclusively and verifies that its newest checkpoint belongs to the saved russet session. A checkpoint written by another session or by macOS causes rollback to refuse. After the restored checkpoint verifies, russet removes the rollback file.

## Environment

`RUST_LOG` sets the log level of a `--foreground` server. A background server sends fatal device I/O errors to the system log, or to its original standard error when the system log socket is unavailable.

## Exit status

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | An I/O error, a corrupt volume, a failed mount or rollback, a difference found by `verify` or `census --compare`, or a finding of `check`. |
| 2 | A usage error, including a volume or snapshot that does not exist and a mount point that cannot be used. |
| 3 | A volume russet cannot read: not APFS, a Fusion drive, per-file keys, encryption in progress, an unknown feature, and the other refusals `info` reports. |
| 4 | A wrong or missing password, recovery key or key file. |
| 5 | A volume whose keys are held by the Secure Enclave of the Mac that made it. |
| 6 | `mount --read-write=require` on a volume that would be mounted read-only. |

Errors go to standard error on one line, starting with `russet:`.

## See also

`fusermount3`(1), `mount.fuse3`(8), `getfattr`(1), and the project's [README](../../README.md) and [DESIGN.md](../../DESIGN.md).

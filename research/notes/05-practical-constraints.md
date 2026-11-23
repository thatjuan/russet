# Practical constraints

Labels used below: "Sources say" paragraphs report what a cited source states; "Conclusion" paragraphs are our inference. Commands marked "verified" were run on macOS 27.2.1 (build 26B131), Apple silicon, on 2026-11-23; commands marked "not run" were not. "Unconfirmed" marks anything we could not check today.

## 1. Kernel compatibility and delivery

### Kernels in the field today

| Where | Kernel | Source |
|---|---|---|
| Mainline | 7.4-rc4 (2026-11-22) | [kernel.org][kernelorg] |
| Stable | 7.3.6; 7.2.15 is end-of-life | [kernel.org][kernelorg] |
| Longterm | 6.18.65 and 6.12.119 (EOL Dec 2028), 6.6.163 and 6.1.193 (Dec 2027), 5.15.226 and 5.10.275 (Dec 2026) | [kernel.org releases][kreleases] |
| Debian 13 stable | 6.12.117-1; backports 7.3.4; oldstable 6.1.176 | [Debian tracker][deblinux] |
| Ubuntu 26.04 LTS | 7.0 (24.04 LTS shipped 6.8) | [Canonical][ubuntu2604] |
| Ubuntu 26.10 | 7.3, per press reports; Canonical's release-notes page still showed a placeholder | [Phoronix][ubuntu2610] |
| Fedora 43, 44, 45 | 7.3.4 (7.3.5 in testing); Rawhide 7.4-rc3 | [Fedora packages][fedkernel] |
| RHEL 9.9 / 10.3 | 5.14.0-741 / 6.12.0-264, both released 2026-11-10 | [Red Hat][rhel] |
| Arch | 7.3.5.arch1-1 | [Arch][archlinux] |
| Fedora Asahi Remix 44 | released 2026-04-28; kernel version Unconfirmed | [Fedora Magazine][asahi44] |

AlmaLinux rebuilds RHEL; its kernels were not checked separately.

Conclusion: a module has to build on 5.14 with Red Hat backports, on 6.12, and on whatever was released last month. A userspace driver has to run on the FUSE protocol of 5.14.

### How out-of-tree modules are delivered

| Route | State for the existing APFS module | Friction |
|---|---|---|
| DKMS (Debian, Ubuntu, Arch) | Debian `apfs-dkms`: 0.3.13 in stable, 0.3.22 in testing ([tracker][debapfs]); Arch `linux-apfs-rw-dkms` 1:0.3.22-1 in `extra` ([Arch][archapfs]); Ubuntu 24.04 carries 0.3.2 ([search result][ubuntuapfs]) | Compiler and headers on every machine; rebuild on every kernel update; stable-distro packages lag upstream by a year or more |
| Fedora | Kernel-module packages have been barred from Fedora's own repositories since 2007; RPM Fusion (kmod/akmods) and Copr are the usual homes ([Fedora list][fedkmod], [announcement][fedkmod2007]) | A third-party repository is required |
| RHEL/Alma | No package found. The module's source carries `RHEL_VERSION_GE(9, x)` checks beside its version checks because Red Hat backports VFS changes into 5.14 (verified in source, [linux-apfs-rw][lar]) | Kernel version alone does not identify the API |
| NixOS | `pkgs/os-specific/linux/apfs` builds 0.3.22 per kernel, `gpl2Only`, no `broken` bounds ([nixpkgs][nixapfs]) | Low |
| Image-based distros | KDE Linux added linux-apfs-rw to its image in March 2026 ([The Register][reg-kde]) | The distro must ship it; users cannot add modules |

Secure Boot. Sources say: DKMS generates a self-signed key in `/var/lib/dkms` on first run and signs each module; the user enrols it with `mokutil --import /var/lib/dkms/mok.pub` and confirms at the next boot ([DKMS][dkms]). Ubuntu automates key creation, but enrolment still needs a password typed into MokManager at boot, unsigned modules fail to load, and a MOK kept on a root-readable disk "effectively eliminates the security boundary between root and kernel mode" ([Ubuntu][ubuntusb]).

Conclusion: on a Secure Boot machine a kernel module cannot be installed without a reboot and a firmware-level prompt. A FUSE driver needs neither.

### VFS API churn a filesystem module tracks

linux-apfs-rw (last commit 2026-11-19, version 0.3.22) contains 216 `LINUX_VERSION_CODE` checks. The table lists what those checks guard from 5.12 on, read from the source today ([linux-apfs-rw][lar]). The version is the one at which the driver had to change. The last column quotes the kernel's porting guide where it has a matching entry; the guide gives no versions, so the pairing is ours ([porting.rst][porting]).

| Kernel | Change the driver adapts to | Porting note |
|---|---|---|
| 5.12 | inode operations gain a `user_namespace` argument (idmapped mounts) | |
| 5.15 | `bd_bdi` moves to `bd_disk->bdi` | |
| 5.18 | `->dirty_folio`, `->invalidate_folio` replace page callbacks; `alloc_inode_sb()` | |
| 5.19 | `->read_folio` replaces `->readpage`; `write_begin` loses `flags` | |
| 6.0 | `submit_bh()` signature | |
| 6.3 | `struct mnt_idmap` replaces `user_namespace` everywhere | |
| 6.5 | `blkdev_get_by_path()` gains holder ops; `blk_mode_t`; `filemap_splice_read` | |
| 6.6 | ctime accessors (`inode_set_ctime_current`); `generic_fillattr` signature | |
| 6.7 | mtime/atime accessors (`inode_set_mtime_to_ts`) | |
| 6.8 | `bdev_open_by_path()` returns a `bdev_handle` | |
| 6.9 | `bdev_file_open_by_path()` returns a `struct file`; `SLAB_MEM_SPREAD` gone | |
| 6.10 | `bd_inode` gone (`bd_mapping`); `set_blocksize()` takes the file | "set_blocksize() takes opened struct file" |
| 6.11 | buffer helpers take folios (`try_to_free_buffers(folio)`, `folio_mkclean`) | |
| 6.12 | `write_begin`/`write_end` take a folio | |
| 6.14 | `d_revalidate` gains parent inode and name | "gets two extra arguments" |
| 6.15 | `->mkdir` returns a `struct dentry *` | "mkdir() now returns a dentry" |
| 6.16 | `page->index` no longer usable | |
| 6.17 | `write_begin`/`write_end` take a `kiocb`; `set_default_d_op()`; `fileattr` renamed `file_kattr` | |
| 6.19 | `i_state` accessors | |
| 7.0 | `->update_time` signature; driver moves from `->mount`/`remount_fs` to `fs_context` | "->get_sb() and ->mount() are gone" |
| 7.2 | `bh_submit()` with an end-I/O argument replaces `submit_bh()` | |
| 7.3 | `->create` loses `excl` | "no longer receives the 'excl' arg" |
| 7.4 | `mnt_idmap` pointers const; `bh->b_folio` replaces `b_page`; `page_buffers()` gone | "All struct mnt_idmap pointers … are const now" |

The driver uses buffer heads; it has no `->writepage` and no iomap code, so those two migrations are not visible in it. The kernel version that removed `->writepage` is Unconfirmed.

How the driver copes. Sources say: the README promises "all kernel versions since 4.12, but testing is focused on 5.18 and above" ([README][lar]). Tags arrive about every two months ([tags][lartags]); v0.3.17 is dated 2025-11-26 and Linux 6.18 was released 2025-11-30 ([kernel.org releases][kreleases]). The tree already has checks for 7.4, which is at rc4. The README warns that write support may corrupt a container "especially if your kernel doesn't use 4 KiB pages", which matters on Apple silicon kernels (their page size was not re-checked today).

Conclusion: nine of the 23 rows concern writes, the page cache or buffer heads. A read-only driver on iomap and folios would skip most of those and still track the idmap, timestamp, block-device, mount API and inode-operation changes. Since 6.3 nearly every kernel release has broken the build somewhere.

### Mainline prospects

Sources say:

- In February 2025 a contributor proposed upstreaming linux-apfs-rw, aiming for staging by June 2025 and `fs/` by the end of 2025, and called buffer heads the biggest barrier ([RFC][apfs-rfc0]). Theodore Ts'o replied that buffer heads are not "a fundamental barrier to the mainline kernel; certainly not for staging", and advised removing the version ifdefs and running fstests first ([reply][apfs-tso]).
- A staging series followed in mid-March 2025; v2 of 19 March had 8 patches and about 27,000 lines, read-write, under `drivers/staging/apfs` ([cover letter][apfs-rfc2]). Greg Kroah-Hartman would wait for an ACK from filesystem developers, and Christian Brauner did not want new filesystems going through generic staging ([Brauner][apfs-brauner]). The driver's author advised sending changes to the out-of-tree repository, wrote that he is "no longer confident that filesystem compatibility is a reasonable goal", and offered to prepare a series if maintainers want one ([Fernández][apfs-eafer]).
- A May 2025 question about the remaining obstacles is the last message we found ([thread][apfs-li]). Mainline today has no `fs/apfs` and no `drivers/staging/apfs` (tree listing checked today, [torvalds/linux][linux-fs]).
- bcachefs was marked "externally maintained" in 6.17 and removed in 6.18; Torvalds: "It's now a DKMS module, making the in-kernel code stale" ([LWN][lwn-bcachefs]). It now ships through DKMS ([The Register][reg-kde]).
- A rewritten `ntfs` driver was merged for 7.1 beside ntfs3. It uses iomap and folios, drops buffer heads, and passes 326 xfstests against ntfs3's 273 ([The Register][reg-ntfs], [search summary of the pull request][ntfs-pull]).
- Since 7.2 the kernel documents its requirements: justify why FUSE is insufficient; folios and iomap, not buffer heads; an `mkfs` expected and `fsck` recommended; fstests or another credible test story; at least one and preferably two maintainers; a user base; "handle corrupted input without corrupting memory, hanging, or crashing the kernel" ([Adding New Filesystems][newfs]). At LSFMM 2026 Brauner said "the bar should be quite high", and Ts'o noted that read-only filesystems need different test standards, citing EROFS ([LWN][lwn-newfs]).

Conclusion: a read-only APFS driver could meet the technical requirements, since it would be written for iomap, folios and `fs_context` from the start. The harder requirements are social: two named maintainers, a multi-year commitment, and an answer to "why not FUSE" for a foreign format whose author doubts the goal. Mainline is a possible outcome after a few years out of tree; delivery has to work without it.

### Rust for Linux

Sources say: mainline `rust/kernel/fs` holds two files, `file.rs` and `kiocb.rs` (checked today, [torvalds/linux][linux-rustfs]); the superblock, inode and dentry abstractions from the 2024 read-only VFS series, which targeted tarfs, PuzzleFS and ext2, are not there ([series][rust-vfs]). PuzzleFS is listed as outside mainline; "Rust internal APIs can be changed at any time"; abstractions that only serve out-of-tree users cannot be merged; the minimum compiler is Rust 1.85 since 7.1 ([Rust for Linux][r4l]). An out-of-tree Rust module must be built with the same `rustc` that built the kernel, and the distribution must ship the kernel's Rust build artefacts; Proxmox added them in August 2026 so that bcachefs's DKMS module would build ([Proxmox list][pve-rust]).

Conclusion: an out-of-tree Rust filesystem would carry its own VFS bindings, track C and Rust API churn together, and depend on each distribution's `CONFIG_RUST` and toolchain. Not practical through DKMS today. Rust remains a good fit for a userspace driver and a shared parsing library.

### Userspace route

Sources say: libfuse 3.18.3 is current; 3.18.0 added FUSE-over-io_uring and 3.17.1 added passthrough and raised the SO version from 3 to 4 ([libfuse][libfuse]). Passthrough requires `CAP_SYS_ADMIN` and redirects I/O for a FUSE file to one backing file ([kernel docs][fuse-pt]). Unprivileged mounts go through the setuid-root `fusermount` helper, which forces `nosuid,nodev`; `allow_other` is root-only unless `user_allow_other` is set; permissions are unchecked unless `default_permissions` is given ([kernel docs][fuse-doc]). The Rust `fuser` crate (MIT) calls libfuse only to mount and unmount, and that call is optional on Linux ([fuser][fuser]).

Conclusion: a static binary is feasible; it still depends on the distribution's `fusermount3` for unprivileged mounts. Passthrough does not fit a parser reading extents from a block device. Root mounting through udisks needs `allow_other` so the desktop user can read the mount.

### Desktop integration and multi-volume containers

Sources say:

- libblkid recognises `NXSB` at offset 32, verifies the Fletcher-64 checksum, accepts only a 4096-byte block size, and sets `TYPE=apfs` with the container UUID. It sets no label and knows nothing of volumes ([apfs.c][blkid-apfs]).
- `mount -t TYPE` runs `/sbin/mount.TYPE` if it exists; types may carry a subtype such as `fuse.sshfs` ([mount(8)][mount8]).
- udisks tries the drivers listed in `<fs>_drivers` in order (for example `ntfs_drivers=ntfs3,ntfs`), refuses any option missing from `<fs>_allow`, always adds `nodev,nosuid`, and honours `UDISKS_MOUNT_OPTIONS_*` udev properties ([udisks][udisks-mo]). Whether udisks ships built-in entries for `apfs` is Unconfirmed.
- linux-apfs-rw selects with `vol=N` (default 0), `snap=<label>` and `tier2=<path>`, and allows several mounts of one device ([README][lar]). apfs-fuse uses `-v N`, `snap=<xid>` and `pass=` ([apfs-fuse][apfs-fuse]).

Conclusion: the desktop sees one unnamed filesystem per container, and a click mounts volume 0. On a macOS system disk that is rarely the volume the user wants. Two designs avoid this: a `mount.apfs` helper plus udev rules, or a FUSE mount that presents the container as a directory of volumes and snapshots. Passphrase prompts for encrypted volumes have no existing udisks path (Unconfirmed) and would need our own helper.

## 2. Licensing

| Code | Licence | Checked in |
|---|---|---|
| Linux kernel | GPL-2.0-only; files may be dual-licensed, e.g. `GPL-2.0 OR MIT` | [licence rules][klic] |
| linux-apfs-rw | `GPL-2.0-only` on 22 files; bundled lzfse and LZVN decoder `BSD-3-Clause`; `libzbitmap.c` `GPL-2.0+ OR MIT` | SPDX tags, [repo][lar] |
| apfsprogs | GPL v2 `LICENSE` file | [repo][apfsprogs] |
| apfs-fuse | GPL-2.0-or-later (file headers) | [repo][apfs-fuse] |
| libfsapfs | LGPL-3.0-or-later (file headers) | [repo][libfsapfs] |
| Paragon APFS SDK CE | BSD-style with two additions: modifications must "not implement and/or enable APFS write functionality", and "no express or implied licenses to any party's patent rights" | [LICENSE.txt][paragon] |
| Apple lzfse (includes LZVN) | BSD-3-Clause, © Apple 2015–2016 | [LICENSE][lzfse] |
| LZBITMAP | decoder ported from libzbitmap, `GPL-2.0+ OR MIT` | [repo][lar] |
| The Sleuth Kit APFS code | Common Public License 1.0 per file headers (Unconfirmed against the licence file) | [search result][tsk] |
| libblkid APFS probe | LGPL | [apfs.c][blkid-apfs] |

Sources say: the FSF matrix answers "NO" both to copying LGPLv3 code into a GPLv2-only project and to using an LGPLv3 library from one; GPLv2-or-later code may be copied in under GPLv2 terms ([FSF][gplfaq]). `MODULE_LICENSE` accepts "GPL", "Dual MIT/GPL" and "Dual BSD/GPL"; a "Proprietary" module taints the kernel and cannot use `EXPORT_SYMBOL_GPL` symbols ([licence rules][klic]).

The Apple File System Reference (2020-06-22, 181 pages) is a copyrighted document, not an open specification. Its notice reads: "No part of this publication may be reproduced … without prior written permission of Apple Inc.", with an exception to "store documentation on a single computer or device for personal use"; "No licenses, express or implied, are granted with respect to any of the technology described in this document"; "This document is intended to assist application developers to develop applications only for Apple-branded products" ([Apple][apfs-ref]). It describes software encryption only. linux-apfs-rw describes itself as "the result of reverse engineering" ([README][lar]).

Patents. Two web searches found no list of Apple patents covering APFS features; that is an absence of search results, not of patents (Unconfirmed). The Apple reference and Paragon's licence both disclaim patent licences, and BSD-3-Clause contains no patent grant.

Trademark. "APFS" and "Apple File System" are not on Apple's trademark list; "Apple" is, and the list says absence "does not constitute a waiver" ([Apple list][appletm]). Apple's guidelines bar its marks from third-party product names and allow referential phrases such as "compatible with" ([guidelines][appleguide]).

Conclusion:

- Kernel module: `GPL-2.0-only`, or `GPL-2.0-only OR MIT` if the same files are to be reused elsewhere.
- Userspace daemon: free choice, limited by whatever it links.
- Shared parsing library used by both: it must be GPL-2.0-compatible, and `GPL-2.0-only OR MIT` follows kernel precedent. A dual licence can only cover code we wrote, so nothing from linux-apfs-rw's GPL-2.0-only files, apfs-fuse or libfsapfs can be copied into it. lzfse (BSD) and libzbitmap (the MIT option) can.
- libfsapfs code cannot go into a kernel module. Paragon's SDK carries a restriction beyond the GPL and is best left unread.
- Clean-room: developers who read GPL sources and then write permissively licensed code for the same structures invite a derivative-work argument. Either licence our code compatibly with what we consult, or separate reading (producing format notes) from implementing.

For the owner or a lawyer: whether building from Apple's reference is acceptable given its "only for Apple-branded products" sentence; patent freedom to operate; whether "APFS" may appear in the project name; how strict a clean-room process to run.

## 3. Testing strategy

Sources say:

- fstests is "the gold standard for file system testing in Linux" ([Ts'o][apfs-tso]); the linux-apfs organisation keeps `apfstests`, an xfstests fork last updated in July 2021 ([org][lapfs-org]).
- syzkaller mounts images through the `syz_mount_image` pseudo-syscall and does not know how to build valid filesystems ([syzkaller list][syz-mount]).
- The kernel CNA rejected CVE-2025-0927 under this rule: "Filesystem bugs due to corrupt images are not considered a CVE for any filesystem that is only mountable by CAP_SYS_ADMIN in the initial user namespace. That includes delegated mounting." ([Kroah-Hartman][cve-hfs]). Brauner's policy treats bugs from corrupted images as non-security issues ([LWN][lwn-newfs]). Dave Chinner, commenting as dgc: "there is no practical difference between the actions of a fuzzer like syzbot and a malicious attacker"; the same discussion points to unprivileged FUSE, as ChromeOS uses for removable media ([LWN][lwn-untrusted]). Ts'o at LSFMM 2026: interest in FUSE has grown over 12 to 18 months because of security concerns with in-kernel filesystems ([LWN][lwn-newfs]).
- linux-apfs-rw verifies metadata-node checksums only with `cknodes`, which has a "severe performance cost" ([README][lar]).
- virtme-ng boots a chosen kernel over the host filesystem (`vng -r v6.6 -- cmd` fetches a prebuilt mainline kernel); KVM on GitHub needs larger runners, otherwise QEMU emulates ([virtme-ng][vng]). KUnit runs C unit tests inside the kernel, built in or as a module, under UML or QEMU ([KUnit][kunit]).
- GitHub-hosted macOS runners: `macos-15` and `macos-26` on arm64 (3 CPUs, 7 GB), passwordless `sudo`, "free and unlimited on public repositories", no nested virtualisation, no `macos-27` label yet ([GitHub][gh-runners]).

Conclusion:

- Auto-mounting an APFS stick with a kernel driver puts attacker-controlled metadata in front of ring-0 code, and upstream will not treat the resulting bugs as security issues. In a userspace driver the same bug is a crashed, sandboxable process. If desktop auto-mount is a goal, this is the strongest argument for the userspace route.
- Put the parser in a library that builds in userspace, and fuzz it there (libFuzzer or AFL++, seeded with the images from section 4, with a mutator that repairs Fletcher-64 checksums so inputs get past the first check). For a kernel build, add syzkaller with those images as seeds.
- fstests mostly creates filesystems and writes to them, so a read-only driver can reuse little of it. Golden images fit better: generate on macOS, record a manifest (paths, modes, sizes, SHA-256, xattrs, resource forks, decmpfs type), and compare the Linux mount against it.
- Oracles: `fsck_apfs -n` on every generated image (verified: `fsck_apfs -n -l /dev/diskN` ran unprivileged on our attached image and reported the volume and container OK); `apfsck`, which its README calls "for now only useful for testers" ([apfsprogs][apfsprogs]); other readers for cross-checks, each with gaps: apfs-fuse lists LZFSE as unsupported and its changelog ends in 2020 ([apfs-fuse][apfs-fuse]); TSK 4.8.0 added "limited APFS support" ([search result][tsk]); linux-apfs-rw has no encryption ([README][lar]).
- CI options, described only, none added: library tests and fuzz smoke tests on Linux runners; a module build matrix against distro headers in containers; module load-and-read tests under virtme-ng or QEMU with distro cloud images; a macOS job that regenerates images and runs `fsck_apfs`. The macOS job is optional: the recipes need no third-party tools, and a 100 MB image holding the content matrix gzips to 1.7 MB, so fixtures can be generated locally and committed.

## 4. Test images

### Verified on macOS 27.2.1, Apple silicon, 2026-11-23

On this release every `hdiutil create`, `attach` and `detach` prints a deprecation warning pointing at `diskutil image create`, `diskutil image attach` and `diskutil eject`; the `hdiutil` forms still work. `C` is the synthesised container disk and `CsN` a volume, taken from the attach output.

| Goal | Command | Observed |
|---|---|---|
| Bare container | `hdiutil create -size 20m -fs APFS -volname T -layout NONE -type UDIF a.dmg` | File is exactly 20,971,520 bytes with no trailer; `NXSB` at offset 32; `file` reports "Apple File System (APFS), blocksize 4096". `-size 1m` also mounts |
| GPT + container | same with `-layout GPTSPUD`, or `diskutil image create blank --format RAW --size 20m --volumeName T --fs APFS a.img` | `NXSB` at offset 20512 (LBA 40) |
| Attach quietly | `hdiutil attach -nobrowse -mountroot <dir> a.dmg`; `-nomount` to skip mounting | Mounted "nobrowse, noowners, mounted by user" |
| Case-sensitive volume | `diskutil apfs addVolume C APFSX name -nomount` | "Name: … (Case-sensitive)" |
| Encrypted at creation | `diskutil apfs addVolume C APFS name -passphrase test-passphrase-1 -passphraseHint x -nomount` | "FileVault: Yes (Locked)"; `listUsers` shows one "Disk User" whose UUID equals the volume UUID |
| Unlock | `diskutil apfs unlockVolume CsN -user disk -passphrase … -mountpoint <dir>` | "Unlocked and mounted"; `diskutil info -plist`: `Encryption`, `FileVault`, `EncryptionThisVolumeProper` all true |
| Encrypt existing volume | `diskutil apfs encryptVolume CsN -user disk -passphrase test-passphrase-2` | "Starting background encryption"; "FileVault: Yes (Unlocked)" |
| Role | `diskutil apfs addVolume C APFS name -role S -nomount` | "(System)" |
| Clone, sparse, links | `cp -c a b`; `dd if=/dev/zero of=s bs=1 count=1 seek=8388607`; `ln`; `ln -s`; `mkfifo` | Sparse file: 8 MiB long, 32 blocks; hard links share an inode, `nlink=2` |
| Xattrs, resource fork | `xattr -w user.small v f`; an 8 KB value; `head -c 5000 /dev/urandom > f/..namedfork/rsrc` | Fork appears as `com.apple.ResourceFork`; the file must exist first |
| Each compression type | `aa archive -d src -o s.aar`, then `aa extract -i s.aar -d dst -afsc ALG -afsc-all` | `zlib` → decmpfs types 3 and 4; `lzvn` → 7 and 8; `lzfse` → 11 and 12; `lzbitmap` → 13 and 14; `copy` → 9 and 10. The odd type stores a 3 KB file inline in the xattr; the even type stores a 200 KB file in the resource fork |
| Compression, other tools | `ditto --hfsCompression src dst` across volumes; `tar -x --hfsCompression` | ditto: type 8, small files left alone. tar: types 3 and 4. ditto within one volume clones and compresses nothing |
| Large directory, deep tree | 5,000 empty files; 60 nested directories | Created; fsck clean |
| Unicode | Python `open()` with NFC and NFD names | Bytes stored as given (U+00E9 kept, U+0301 kept); the NFC and NFD spellings of one name collide; `Case`/`case` collide on a case-insensitive volume |

Compression types were read from the `com.apple.decmpfs` header (magic `fpmc`) with `getxattr(…, XATTR_SHOWCOMPRESSION)`; `xattr(1)` hides that attribute. `afsctool` and `applesauce` are not needed and were not run.

APFS-level versus image-level encryption, verified. A 540 KB marker file was written to a bare-container image; the detached raw file contained the marker 20,000 times. After `diskutil apfs encryptVolume` (about 15 seconds) and detach it contained it 0 times, `NXSB` was still at offset 32 and `file` still reported APFS. Re-attached with `-nomount`, the volume showed "FileVault: Yes (Locked)" and unlocked with the passphrase. By contrast `hdiutil create … -encryption AES-256 -stdinpass` produced a file beginning `encrcdsa` with no `NXSB` anywhere: that is disk-image encryption, useless as an APFS fixture. `hdiutil create -fs` offers only "APFS" and "Case-sensitive APFS"; there is no encrypted APFS personality.

`diskutil` does not say whether encryption is hardware or software; it reports "Protocol: Disk Image". Apple's reference states that "Software encryption is used for external storage" ([Apple][apfs-ref]). Decrypting these images on Linux is Unconfirmed.

Limits found, all verified:

- Volume count. A 100 MB container refused a second volume and a 629 MB container a third: "Error: -69493: You can't add any more APFS Volumes to its APFS Container". That is consistent with one volume per 512 MiB of container, rounded up (our inference from these two sizes). Multi-volume fixtures therefore have to be sparse; ours was a `-type SPARSE` image of 3 GB virtual size occupying 14 MB, which held four volumes and is not raw.
- Snapshots. `fs_snapshot_create()` on our own volume returned EPERM without root. `tmutil localsnapshot <mountpoint>` ignores its argument and snapshots the boot volumes; the manual says it covers "all APFS volumes included in the Time Machine backup". Do not use it for this.
- Volume groups. `addVolume C APFS name -role D -groupWith CsN` failed three ways with "Error: -69624" as a normal user. Afterwards `storagekitd` (root) kept a user client open on the container, and the image refused to detach ("Resource busy"), `hdiutil detach -force` included. Run group experiments in a throwaway VM.
- Fusion. `diskutil apfs createContainer -main A -secondary B` answered "Fusion drives are deprecated, Please specify a single physical disk."

### Not run

- Raw multi-volume image: `hdiutil convert x.sparseimage -format UDRW -o x.dmg`, or building on a sparse raw file.
- Snapshots and volume groups with `sudo`.
- Personal recovery key: `diskutil apfs` lists no verb that adds one to a data volume. The likely route is FileVault on a macOS VM's boot disk, which also supplies a sealed system volume, a volume group and real snapshots. The licence permits such VMs on Apple hardware (below).
- Fusion: an older macOS, or `mkapfs -F`.
- `hdiutil create -fs "Case-sensitive APFS"`.

### Without a Mac

- `mkapfs` (apfsprogs 0.2.1) creates one volume, with `-s` case-sensitive, `-z` normalisation-sensitive, label and UUID options, and `-F tier2` for fusion. It has no encryption option. `apfs-snap` takes a snapshot through linux-apfs-rw's experimental write support ([apfsprogs][apfsprogs]). Images made this way test agreement with linux-apfs-rw, not with macOS.
- Public images: dfvfs ships `apfs.raw` and `apfs_encrypted.dmg` ([dfvfs][dfvfs]); their licence and contents were not checked. A search found no APFS set in Digital Corpora or NIST CFReDS (Unconfirmed).
- macOS in a VM: the licence allows "up to two (2) additional copies or instances … within virtual operating system environments on each Apple-branded computer you own or control", for development and testing among other purposes, as quoted from the macOS 27 agreement in an Apple forum thread ([Apple forum][sla]). It grants nothing for non-Apple hardware. The same thread says Virtualization enforces the two-VM cap.
- Cloud: GitHub's hosted macOS runners ([GitHub][gh-runners]); other Mac hosts were not examined.

### Real-world coverage

Conclusion: generated images share one writer, macOS 27. Volumes written by 10.13 to 26, Time Machine destinations and long-lived system disks differ in ways small fixtures do not show. Plan for a second tier of large images that stay out of the repository: disks of macOS VMs at several versions, and donated images. Which macOS versions can run as VMs on the owner's hardware is Unconfirmed.

## 5. Decisions only the owner can make

- Licence: `GPL-2.0-only`, permissive, or dual; this also settles which existing code developers may read.
- Whether to take legal advice on Apple's reference terms, patents and the use of "APFS" in the name.
- Upstream ambition: aim at mainline eventually (two maintainers, years of upkeep) or stay out of tree.
- Whether depending on DKMS and MOK enrolment is acceptable, or the userspace route is the default.
- Which distributions are supported: at least whether RHEL 9's 5.14 and image-based distros count.
- Whether desktop auto-mount of untrusted media is a goal.
- Whether macOS CI is acceptable, or fixtures are generated locally and committed.
- Whether large real-world images may be collected, and where they are kept.

## Sources

All accessed 2026-11-23.

- [The Linux Kernel Archives](https://www.kernel.org/)
- [Active kernel releases](https://www.kernel.org/category/releases.html)
- [Debian tracker: linux](https://tracker.debian.org/pkg/linux)
- [Debian tracker: linux-apfs-rw / apfs-dkms](https://tracker.debian.org/pkg/apfs-dkms)
- [Canonical releases Ubuntu 26.04 LTS](https://canonical.com/blog/canonical-releases-ubuntu-26-04-lts-resolute-raccoon)
- [Ubuntu 26.10 released with Linux 7.3](https://phoronix.com/news/Ubuntu-26.10-Released)
- [apfs-dkms in Ubuntu noble](https://www.ubuntuupdates.org/package/core/noble/universe/updates/apfs-dkms)
- [Fedora packages: kernel](https://packages.fedoraproject.org/pkgs/kernel/kernel/)
- [Fedora devel: out-of-tree kernel modules](https://lists.fedoraproject.org/archives/list/devel@lists.fedoraproject.org/thread/PXDL6NMPSH4NMI3SFBBYXC3AGCONUKWC/)
- [Policy change: kernel module packages no longer permitted](https://listman.redhat.com/archives/fedora-devel-list/2007-September/067006.html)
- [Red Hat Enterprise Linux release dates](https://access.redhat.com/articles/3078)
- [Arch: linux](https://archlinux.org/packages/core/x86_64/linux/)
- [Arch: linux-apfs-rw-dkms](https://archlinux.org/packages/extra/any/linux-apfs-rw-dkms)
- [Fedora Asahi Remix 44](https://fedoramagazine.org/fedora-asahi-remix-44-is-now-available/)
- [nixpkgs: apfs module](https://raw.githubusercontent.com/NixOS/nixpkgs/master/pkgs/os-specific/linux/apfs/default.nix)
- [The Register: bcachefs and APFS news](https://www.theregister.com/2026/03/17/bcachefs_and_apfs_news/)
- [DKMS README](https://github.com/dell/dkms)
- [Ubuntu: UEFI Secure Boot](https://documentation.ubuntu.com/security/security-features/platform-protections/secure-boot/)
- [linux-apfs-rw (shallow clone of master at 6cf6de8, read only)](https://github.com/linux-apfs/linux-apfs-rw)
- [linux-apfs-rw tags](https://github.com/linux-apfs/linux-apfs-rw/tags)
- [linux-apfs organisation](https://github.com/orgs/linux-apfs/repositories)
- [apfsprogs (shallow clone of master at b9c4cb4, read only)](https://github.com/linux-apfs/apfsprogs)
- [Kernel: changes since 2.5.0 (VFS porting)](https://docs.kernel.org/filesystems/porting.html)
- [[RFC] apfs: thoughts on upstreaming an out-of-tree module](https://lkml.iu.edu/2502.3/09458.html)
- [Reply quoting Theodore Ts'o](https://lkml.indiana.edu/2503.0/00254.html)
- [[RFC PATCH v2 0/8] staging: apfs](https://lwn.net/Articles/1014948/)
- [Christian Brauner on staging](https://lkml.rescloud.iu.edu/2503.1/10183.html)
- [Ernesto A. Fernández on the RFC](https://lkml.indiana.edu/hypermail/linux/kernel/2503.1/10507.html)
- [May 2025 follow-up](https://lkml.rescloud.iu.edu/2505.2/04159.html)
- [torvalds/linux: fs/ (and drivers/staging/)](https://github.com/torvalds/linux/tree/master/fs)
- [torvalds/linux: rust/kernel/fs](https://github.com/torvalds/linux/tree/master/rust/kernel/fs)
- [LWN: bcachefs removed](https://lwn.net/Articles/1040120)
- [The Register: Linux 7.1 new NTFS driver](https://www.theregister.com/2026/04/20/linux_71_new_ntfs/)
- [[GIT PULL] ntfs updates for 7.1-rc1](https://lkml.iu.edu/2604.2/00845.html)
- [Kernel: Adding New Filesystems](https://docs.kernel.org/7.3/filesystems/adding-new-filesystems.html)
- [LWN: Policies for merging new filesystems](https://lwn.net/Articles/1074557/)
- [[RFC PATCH v2 00/30] Rust abstractions for VFS](https://lore.kernel.org/rust-for-linux/20240514131711.379322-7-wedsonaf@gmail.com/T/)
- [Rust for Linux](https://rust-for-linux.com/print)
- [pve-devel: ship Rust artifacts for external modules](https://lore.proxmox.com/pve-devel/aoyEw9yu7pq7B5q-@shelob/)
- [libfuse releases](https://github.com/libfuse/libfuse/releases)
- [Kernel: FUSE passthrough](https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html)
- [Kernel: FUSE](https://docs.kernel.org/filesystems/fuse/fuse.html)
- [fuser](https://github.com/cberner/fuser)
- [util-linux: libblkid apfs.c](https://raw.githubusercontent.com/util-linux/util-linux/master/libblkid/src/superblocks/apfs.c)
- [mount(8)](https://man7.org/linux/man-pages/man8/mount.8.html)
- [UDisks: mount options](https://storaged.org/doc/udisks2-api/latest/mount_options.html)
- [apfs-fuse](https://github.com/sgan81/apfs-fuse)
- [libfsapfs](https://github.com/libyal/libfsapfs)
- [Paragon APFS SDK CE licence](https://raw.githubusercontent.com/Paragon-Software-Group/paragon_apfs_sdk_ce/master/LICENSE.txt)
- [lzfse licence](https://raw.githubusercontent.com/lzfse/lzfse/master/LICENSE)
- [The Sleuth Kit history](https://sleuthkit.org/sleuthkit/history.php)
- [Kernel licensing rules](https://docs.kernel.org/process/license-rules.html)
- [FSF: licence compatibility matrix](https://www.gnu.org/licenses/gpl-faq.html#AllCompatibility)
- [Apple File System Reference, 2020-06-22](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf)
- [Apple trademark list](https://www.apple.com/legal/intellectual-property/trademark/appletmlist.html)
- [Apple: guidelines for using trademarks](https://www.apple.com/legal/intellectual-property/guidelinesfor3rdparties.html)
- [syzkaller list: generating filesystem images](https://groups.google.com/g/syzkaller/c/b6b58jLCRUk)
- [REJECTED: CVE-2025-0927](https://lkml.indiana.edu/hypermail/linux/kernel/2505.1/01977.html)
- [LWN: mounting images inside a user namespace](https://lwn.net/Articles/934176/)
- [virtme-ng](https://github.com/arighi/virtme-ng)
- [KUnit](https://docs.kernel.org/dev-tools/kunit/index.html)
- [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
- [dfvfs test data](https://github.com/log2timeline/dfvfs/tree/main/test_data)
- [Apple Developer Forums: macOS 27 EULA and VMs](https://developer.apple.com/forums/thread/845455)

[kernelorg]: https://www.kernel.org/
[kreleases]: https://www.kernel.org/category/releases.html
[deblinux]: https://tracker.debian.org/pkg/linux
[debapfs]: https://tracker.debian.org/pkg/apfs-dkms
[ubuntu2604]: https://canonical.com/blog/canonical-releases-ubuntu-26-04-lts-resolute-raccoon
[ubuntu2610]: https://phoronix.com/news/Ubuntu-26.10-Released
[ubuntuapfs]: https://www.ubuntuupdates.org/package/core/noble/universe/updates/apfs-dkms
[fedkernel]: https://packages.fedoraproject.org/pkgs/kernel/kernel/
[fedkmod]: https://lists.fedoraproject.org/archives/list/devel@lists.fedoraproject.org/thread/PXDL6NMPSH4NMI3SFBBYXC3AGCONUKWC/
[fedkmod2007]: https://listman.redhat.com/archives/fedora-devel-list/2007-September/067006.html
[rhel]: https://access.redhat.com/articles/3078
[archlinux]: https://archlinux.org/packages/core/x86_64/linux/
[archapfs]: https://archlinux.org/packages/extra/any/linux-apfs-rw-dkms
[asahi44]: https://fedoramagazine.org/fedora-asahi-remix-44-is-now-available/
[nixapfs]: https://raw.githubusercontent.com/NixOS/nixpkgs/master/pkgs/os-specific/linux/apfs/default.nix
[reg-kde]: https://www.theregister.com/2026/03/17/bcachefs_and_apfs_news/
[dkms]: https://github.com/dell/dkms
[ubuntusb]: https://documentation.ubuntu.com/security/security-features/platform-protections/secure-boot/
[lar]: https://github.com/linux-apfs/linux-apfs-rw
[lartags]: https://github.com/linux-apfs/linux-apfs-rw/tags
[lapfs-org]: https://github.com/orgs/linux-apfs/repositories
[apfsprogs]: https://github.com/linux-apfs/apfsprogs
[porting]: https://docs.kernel.org/filesystems/porting.html
[apfs-rfc0]: https://lkml.iu.edu/2502.3/09458.html
[apfs-tso]: https://lkml.indiana.edu/2503.0/00254.html
[apfs-rfc2]: https://lwn.net/Articles/1014948/
[apfs-brauner]: https://lkml.rescloud.iu.edu/2503.1/10183.html
[apfs-eafer]: https://lkml.indiana.edu/hypermail/linux/kernel/2503.1/10507.html
[apfs-li]: https://lkml.rescloud.iu.edu/2505.2/04159.html
[linux-fs]: https://github.com/torvalds/linux/tree/master/fs
[linux-rustfs]: https://github.com/torvalds/linux/tree/master/rust/kernel/fs
[lwn-bcachefs]: https://lwn.net/Articles/1040120
[reg-ntfs]: https://www.theregister.com/2026/04/20/linux_71_new_ntfs/
[ntfs-pull]: https://lkml.iu.edu/2604.2/00845.html
[newfs]: https://docs.kernel.org/7.3/filesystems/adding-new-filesystems.html
[lwn-newfs]: https://lwn.net/Articles/1074557/
[rust-vfs]: https://lore.kernel.org/rust-for-linux/20240514131711.379322-7-wedsonaf@gmail.com/T/
[r4l]: https://rust-for-linux.com/print
[pve-rust]: https://lore.proxmox.com/pve-devel/aoyEw9yu7pq7B5q-@shelob/
[libfuse]: https://github.com/libfuse/libfuse/releases
[fuse-pt]: https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html
[fuse-doc]: https://docs.kernel.org/filesystems/fuse/fuse.html
[fuser]: https://github.com/cberner/fuser
[blkid-apfs]: https://raw.githubusercontent.com/util-linux/util-linux/master/libblkid/src/superblocks/apfs.c
[mount8]: https://man7.org/linux/man-pages/man8/mount.8.html
[udisks-mo]: https://storaged.org/doc/udisks2-api/latest/mount_options.html
[apfs-fuse]: https://github.com/sgan81/apfs-fuse
[libfsapfs]: https://github.com/libyal/libfsapfs
[paragon]: https://raw.githubusercontent.com/Paragon-Software-Group/paragon_apfs_sdk_ce/master/LICENSE.txt
[lzfse]: https://raw.githubusercontent.com/lzfse/lzfse/master/LICENSE
[tsk]: https://sleuthkit.org/sleuthkit/history.php
[klic]: https://docs.kernel.org/process/license-rules.html
[gplfaq]: https://www.gnu.org/licenses/gpl-faq.html#AllCompatibility
[apfs-ref]: https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
[appletm]: https://www.apple.com/legal/intellectual-property/trademark/appletmlist.html
[appleguide]: https://www.apple.com/legal/intellectual-property/guidelinesfor3rdparties.html
[syz-mount]: https://groups.google.com/g/syzkaller/c/b6b58jLCRUk
[cve-hfs]: https://lkml.indiana.edu/hypermail/linux/kernel/2505.1/01977.html
[lwn-untrusted]: https://lwn.net/Articles/934176/
[vng]: https://github.com/arighi/virtme-ng
[kunit]: https://docs.kernel.org/dev-tools/kunit/index.html
[gh-runners]: https://docs.github.com/en/actions/reference/runners/github-hosted-runners
[dfvfs]: https://github.com/log2timeline/dfvfs/tree/main/test_data
[sla]: https://developer.apple.com/forums/thread/845455

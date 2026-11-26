# Open files after unlink

A capture from macOS 26.6.2 on a copy of `plain-cs-100` shows what APFS commits when a
file loses its last name while a descriptor is open. The test created a small regular
file, called `F_FULLFSYNC`, and copied the backing image. It then unlinked the file,
read and wrote through the open descriptor, called `F_FULLFSYNC` again, and copied
the backing image before closing the descriptor.

| Record | Change |
|---|---|
| Original directory entry | Removed |
| Original parent inode | Child count falls by one. Modification and change times and write generation advance. |
| Private directory entry | Added under inode 3, named `0x118-dead` for inode 0x118. It has the regular file type and points to the original inode. |
| Private directory inode | Child count rises by one. Modification and change times and write generation advance. |
| File inode | Link count falls to zero. The original parent identifier and name extended field remain, and the change time advances. |
| Volume superblock | File count falls by one at unlink. The retained inode, data stream and extents still participate in allocation accounting. |

The hexadecimal portion of the private name is the inode identifier in lowercase,
without leading zeroes. The link count excludes that private entry. The original
parent and name are historical once the link count is zero, and can be reused.

A tracked file loses its document-id field, `UF_TRACKED` and its index entry in the
checkpoint that adds the private name. The plain and encrypted captures include the
checkpoint before the last close. [Open unlink with a document id](census/docid-unlink-open.md),
[encrypted capture](census/enc-docid-unlink-open.md).

After russet committed an unlink with a descriptor still open, killing its server
and keeper left a checkpoint with the private entry and no original name.
`fsck_apfs -n -W` accepted it on macOS 27.2.1 and 26.6.2. A normal writable
mount on either version removed the private entry and inode, and the container
passed `fsck_apfs -n -W` again after unmount.

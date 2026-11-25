# macOS disk device reads

`/dev/diskN` is a buffered block device. `/dev/rdiskN` is the corresponding
raw character device. Both forms also exist for partitions, such as
`/dev/diskNs1` and `/dev/rdiskNs1`.

On macOS 27.2.1, an attached GPT fixture reported zero for both `fstat` size
and `lseek(SEEK_END)` on both nodes and their partition nodes. The disk ioctls
on those descriptors reported their actual capacity. In the macOS SDK's
`sys/disk.h`, `DKIOCGETBLOCKSIZE` returns the logical sector size as a
`uint32_t` and `DKIOCGETBLOCKCOUNT` returns the sector count as a
`uint64_t`. Multiply them to get capacity in bytes. A partition node reports
its own geometry.

On the 512-byte-sector fixture, an aligned 4 KiB `pread` on both partition
nodes returned `NXSB` at byte 32. A read with an odd offset or length worked
on the buffered node and returned `EINVAL` on the raw node. Both nodes
accepted a 4 KiB read into an unaligned buffer in this test. Russet uses
4 KiB-aligned buffers. Its read offsets and lengths satisfy the raw node's
sector alignment when the logical sector size divides 4 KiB.

Darwin has no `O_DIRECT` open flag. Its `F_NOCACHE` descriptor option
controls caching and is unnecessary for these reads.

- [Apple XNU disk ioctl definitions](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/disk.h)
- [Apple fcntl(2) manual](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fcntl.2.html)

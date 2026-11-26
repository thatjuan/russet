# Census: preallocation lifetime

macOS 26.6.2 (25G83) and macOS 27.2.1 (26B131) both discarded the unwritten portion of a reservation by the next mount. The test used copies of the `plain-cs` and `enc-new` fixtures. The four resulting images passed `fsck_apfs -n`.

On each image, write six bytes to a file, then reserve 256 KiB beyond its physical EOF using `F_PREALLOCATE` with `F_ALLOCATEALL` and `F_PEOFPOSMODE`. Call `F_FULLFSYNC` on the same descriptor and read its size and block count with `fstat`. Close it, unmount, and mount the image again. Append six bytes, then grow to 65,537 bytes and shrink to 4,097 bytes on successive mounts. Read both resized files and compare every byte after the first twelve with zero.

| Point | Logical bytes | Allocated 512-byte blocks |
|---|---:|---:|
| Before reservation | 6 | 8 |
| After reservation and `F_FULLFSYNC`, with descriptor still open | 6 | 520 |
| First open after remount | 6 | 8 |
| Append | 12 | 8 |
| Grow | 65,537 | 8 |
| Shrink | 4,097 | 8 |

This capture establishes the behavior across a clean remount. The writer still needs a persistent reservation fixture before changing a file that has an allocated span beyond its rounded EOF. [Step D reservation rules](../../WRITE-DESIGN.md#write-append-and-truncate). The [scale experiment](../space-manager-scale.md) reserved and then truncated the file to the full reserved size on the same descriptor, which measures a different operation.

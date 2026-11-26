# Census: source writes and clone truncation

Both macOS 26.6.2 (25G83) and macOS 27.2.1 (26B131) produced the transitions below. The [census harness](../../../harness/guest/census-op.sh) used a 40 MiB plain image, 4,096-byte blocks and a 12,401-byte file. It made a clone of the file and, for the two last-sharer cases, removed one name before taking the baseline. Every before and after image passed `fsck_apfs -n`.

| Operation | Stream and extent changes |
|---|---|
| `write-clone-source` | Writing one byte in the second block of the source gave it a fresh private ID. The old stream count fell from two to one. The old extents stayed intact, and the new physical extents belonged to the source inode. |
| `write-last-sharer`, `write-last-clone` | The surviving inode kept its private ID and the count stayed at one. This includes the surviving clone, whose private ID differs from its inode ID. macOS wrote the now-private block in place. |
| `truncate-clone` | Shrink to 8,193 bytes gave the clone a fresh private ID and lowered the old stream count to one. Three logical blocks remained. |
| `truncate-clone-zero` | Shrink to zero gave the clone a fresh private ID and lowered the old stream count to one. macOS kept a stream-id record and a zero-sized data-stream field, with no extents. |
| `truncate-clone-grow` | Growth to 16,401 bytes gave the clone a fresh private ID and lowered the old stream count to one. The final logical block was a hole. |

In each case the changing inode cleared flag `0x10` and kept `0x400`. Growth also set the sparse flag. The volume's `cloneinfo_xid` advanced from 4 to 6 and `cloneinfo_id_epoch` stayed fixed. For this small input macOS copied the retained data when the stream split. Step D preserves untouched data by keeping its physical mappings and accounting for the new stream's references. [Clone-write census](write-cloned.md), [Step D clone rules](../../WRITE-DESIGN.md#break-an-existing-clone).

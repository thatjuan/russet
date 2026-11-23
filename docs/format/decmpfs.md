# decmpfs: transparent compression

A compressed file has an empty data stream. Its content is described by the extended attribute `com.apple.decmpfs`, and for some types stored in its resource fork, the attribute `com.apple.ResourceFork`. macOS hides both from attribute listings; `getxattr` returns them with the option `XATTR_SHOWCOMPRESSION` (0x20).

Everything below was read from files that macOS 27.2 wrote with `aa extract -afsc <alg> -afsc-all` and `ditto --hfsCompression` (the `compressed` fixture image and `fixtures/codecs/sample.sh`), and checked against go-apfs-v2's decmpfs reader. `fixtures/codecs/extract.py` is a working reader of every layout here.

## The attribute header

The attribute begins with 16 bytes, all little-endian:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | Magic `fpmc` (bytes `66 70 6d 63`) |
| 4 | 4 | Compression type, below |
| 8 | 8 | Uncompressed size of the file in bytes |

The file's size is the uncompressed size. A file of 0 bytes is never compressed.

## Types

| Type | Codec | Payload |
|---|---|---|
| 1 | none | inline, the raw bytes with no marker |
| 3 | zlib | inline |
| 4 | zlib | resource fork, zlib layout |
| 7 | LZVN | inline |
| 8 | LZVN | resource fork, offset table |
| 9 | none | inline, behind the marker `0xCC` |
| 10 | none | resource fork, offset table, each chunk behind `0xCC` |
| 11 | LZFSE | inline |
| 12 | LZFSE | resource fork, offset table |
| 13 | LZBITMAP | inline |
| 14 | LZBITMAP | resource fork, offset table |

Odd types hold the payload inline; even types keep it in the resource fork, and their attribute is exactly the 16-byte header. Type 5 is not a compression type (go-apfs-v2 describes it as a reference into a de-duplication store) and gives no way to read the content. Types 1 and 5 did not appear in our fixtures.

## Chunks

The uncompressed file is cut into chunks of 64 KiB (65,536 bytes); only the last may be shorter. Each chunk is compressed on its own, so chunk `i` decodes to bytes `i × 65536` up to `(i + 1) × 65536` of the file, and any chunk can be read without the ones before it. An inline payload is a single chunk of any length (3 KiB in our fixtures; go-apfs-v2 caps the whole attribute at 3,802 bytes).

Each chunk is one complete stream of its codec:

| Codec | Stream |
|---|---|
| zlib | A zlib stream (RFC 1950: two-byte header, deflate data, Adler-32), first bytes `78 5e` in our fixtures |
| LZVN | A raw LZVN opcode stream ending with the end-of-stream opcode `06` and seven zero bytes, without the LZFSE block container |
| LZFSE | An LZFSE stream: one or more blocks (`bvx2`, `bvx1`, `bvxn` or `bvx-`) ending with `bvx$` |
| LZBITMAP | An LZBITMAP stream beginning with `ZBM\x09` and ending with a chunk whose header gives an output length of 0 |

No chunk in our fixtures had bytes after the end of its stream.

## Stored chunks

When a codec does not shrink a chunk, macOS stores it uncompressed behind one marker byte, inline or in the fork. The chunk is then one byte longer than its data (65,537 bytes for a full chunk).

| Codec | Marker |
|---|---|
| zlib | `0xFF` |
| LZVN | `0x06` |
| LZFSE | `0xFF` |
| LZBITMAP | `0xFF` |
| none (types 9, 10) | `0xCC` |

No valid stream of the codec begins with its marker: `0xFF` names the reserved compression method 15 in a zlib header and is neither `b` nor `Z`, and `0x06` alone would be an empty LZVN stream, which no chunk holds. Within one file, compressed and stored chunks are mixed freely (`fixtures/codecs/sample.sh` makes such a file). go-apfs-v2 reads an LZFSE chunk as stored whenever it does not begin with `b`; macOS wrote `0xFF` in every case we saw.

## Resource fork: offset table (types 8, 10, 12, 14)

The fork begins with a table of `n + 1` little-endian 32-bit offsets for a file of `n` chunks, followed by the chunks back to back. Chunk `i` runs from offset `i` to offset `i + 1`. The first offset is therefore the size of the table, `4 × (n + 1)`, and the last is the length of the fork.

A 200 KiB LZVN file (four chunks) begins:

```
14 00 00 00  72 52 00 00  eb a4 00 00  74 f7 00 00  a7 02 01 00
```

That is offsets 20, 21106, 42219, 63348 and 66215, the last being the length of the fork.

## Resource fork: zlib layout (type 4)

A zlib fork is a classic Mac OS resource file holding one resource of type `cmpf`. All Resource Manager fields are big-endian; the block table inside the resource is little-endian.

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | Offset of the resource data, always 256 |
| 4 | 4 | Offset of the resource map |
| 8 | 4 | Length of the resource data |
| 12 | 4 | Length of the resource map, 50 |
| 16 | 240 | Zero |
| 256 | 4 | Length of the `cmpf` resource that follows, big-endian: the data length minus 4 |
| 260 | 4 | Number of chunks `n`, little-endian |
| 264 | 8 × `n` | Per chunk: offset and length, each a little-endian 32-bit integer |
| | | The chunks |
| map offset | 50 | The resource map |

Chunk offsets count from byte 260, the start of the block table, so the first chunk's offset is `4 + 8n`. Chunk `i` occupies `260 + offset` up to `260 + offset + length`. The last chunk ends where the map begins.

The map is the standard Resource Manager map for one resource: 24 bytes of zero (the reserved copy of the header, the next-map handle, file reference number and attributes), the offsets of the type list (28) and the name list (50, the end of the map) as `00 1c 00 32`, one type (`00 00`, the count less one), `cmpf`, one resource of it (`00 00`) whose reference list is 10 bytes into the type list (`00 0a`), and the reference: resource ID 1, no name (`ff ff`), attributes 0, data offset 0 and a zero handle. A reader needs only the four header fields and the block table; the map is fixed.

A 200 KiB zlib file (four chunks) has header `00000100 0000c03f 0000bf3f 00000032`, `00 00 bf 3b` at 256, and at 260 a count of 4 and the entries (36, 15543), (15579, 15586), (31165, 15580), (46745, 2210).

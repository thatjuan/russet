#!/usr/bin/env python3
"""Cut codec test vectors out of files that macOS compressed with decmpfs.

Usage: extract.py OUT SOURCE...

Each SOURCE is a disk image such as compressed.img, attached read-only with hdiutil,
or a directory on an APFS volume. For every compressed file under them, the raw
com.apple.decmpfs attribute and resource fork go to OUT/raw/ with the file's
uncompressed SHA-256 in OUT/raw/manifest.txt. Then, per codec, four chunks are cut
and written as OUT/<codec>-<n>.bin, with their expected length and SHA-256 in
OUT/index.txt:

  compressible  a full 64 KiB chunk the codec compressed
  random        a full 64 KiB chunk stored uncompressed behind its marker byte
  final         the short last chunk of a file
  inline        the compressed payload of an inline type

Each kind comes from the first SOURCE that has one. compressed.img holds no stored
chunk for the four codecs, so the usual run adds a sample.sh directory after it:

  sample.sh /tmp/sample
  extract.py fixtures/codecs fixtures/out/compressed.img /tmp/sample

The layouts are described in docs/format/decmpfs.md. macOS only: it needs
getxattr's XATTR_SHOWCOMPRESSION option, and the kernel decompresses each file so
that the expected hashes come from Apple's own decoder.
"""

import contextlib
import ctypes
import hashlib
import os
import plistlib
import struct
import subprocess
import sys
from pathlib import Path

XATTR_NOFOLLOW = 0x01
XATTR_SHOWCOMPRESSION = 0x20
CHUNK = 0x10000
ZLIB_TABLE = 260  # start of the zlib block table, after the Resource Manager headers

# decmpfs type -> (codec, inline)
TYPES = {
    3: ("zlib", True), 4: ("zlib", False),
    7: ("lzvn", True), 8: ("lzvn", False),
    11: ("lzfse", True), 12: ("lzfse", False),
    13: ("lzbitmap", True), 14: ("lzbitmap", False),
}
# First byte of a chunk that was stored uncompressed.
RAW_MARKER = {"zlib": 0xFF, "lzvn": 0x06, "lzfse": 0xFF, "lzbitmap": 0xFF}
KINDS = ["compressible", "random", "final", "inline"]

libc = ctypes.CDLL(None, use_errno=True)
libc.getxattr.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p,
                          ctypes.c_size_t, ctypes.c_uint32, ctypes.c_int]
libc.getxattr.restype = ctypes.c_ssize_t


def getxattr(path, name):
    """Returns the attribute's raw bytes, or None when the file has none."""
    opts = XATTR_NOFOLLOW | XATTR_SHOWCOMPRESSION
    size = libc.getxattr(os.fsencode(path), name.encode(), None, 0, 0, opts)
    if size < 0:
        return None
    buf = ctypes.create_string_buffer(size)
    got = libc.getxattr(os.fsencode(path), name.encode(), buf, size, 0, opts)
    if got != size:
        raise OSError(ctypes.get_errno(), f"getxattr {name} on {path}")
    return buf.raw


def fork_chunks(codec, fork):
    """Splits a resource fork into its compressed chunks."""
    if codec == "zlib":
        (count,) = struct.unpack_from("<I", fork, ZLIB_TABLE)
        entries = [struct.unpack_from("<II", fork, ZLIB_TABLE + 4 + 8 * i) for i in range(count)]
        return [fork[ZLIB_TABLE + off:ZLIB_TABLE + off + size] for off, size in entries]
    (first,) = struct.unpack_from("<I", fork, 0)
    offsets = struct.unpack_from(f"<{first // 4}I", fork, 0)
    return [fork[a:b] for a, b in zip(offsets, offsets[1:])]


def compressed_files(root):
    """Yields (path, decmpfs attribute) for every compressed regular file under root."""
    for dirpath, dirs, names in os.walk(root):
        dirs.sort()
        for name in sorted(names):
            path = Path(dirpath, name)
            if path.is_symlink() or not path.is_file():
                continue
            header = getxattr(path, "com.apple.decmpfs")
            if header and header[:4] == b"fpmc":
                yield path, header


def extract(roots, out):
    """roots: (label, directory) pairs, searched in order."""
    raw = out / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    manifest = []
    found = {}  # (codec, kind) -> (chunk bytes, expected bytes, origin)
    for (label, root), (path, header) in ((r, f) for r in roots for f in compressed_files(r[1])):
        dtype, size = struct.unpack_from("<IQ", header, 4)
        content = path.read_bytes()  # decompressed by the kernel
        assert len(content) == size, path
        rel = f"{label}:{path.relative_to(root)}"
        stem = rel.replace("/", "__").replace(":", "__")
        (raw / f"{stem}.decmpfs").write_bytes(header)
        fork = getxattr(path, "com.apple.ResourceFork")
        if fork is not None:
            (raw / f"{stem}.rsrc").write_bytes(fork)
        manifest.append(f"{rel}\t{dtype}\t{size}\t{hashlib.sha256(content).hexdigest()}")

        if dtype not in TYPES:
            continue
        codec, inline = TYPES[dtype]
        if inline:
            if header[16] == RAW_MARKER[codec]:
                continue  # stored, so it would not exercise the decoder
            found.setdefault((codec, "inline"), (header[16:], content, f"{rel}"))
            continue
        chunks = fork_chunks(codec, fork)
        for i, chunk in enumerate(chunks):
            expected = content[i * CHUNK:(i + 1) * CHUNK]
            if len(expected) < CHUNK:
                kind = "final"
            elif chunk[0] == RAW_MARKER[codec]:
                kind = "random"
            else:
                kind = "compressible"
            found.setdefault((codec, kind), (chunk, expected, f"{rel}#{i}"))

    (raw / "manifest.txt").write_text("".join(f"{line}\n" for line in manifest))

    index = ["# vector  expected-length  expected-sha256  kind  origin"]
    for codec in RAW_MARKER:
        for n, kind in enumerate(KINDS, 1):
            if (codec, kind) not in found:
                print(f"missing: {codec} {kind}", file=sys.stderr)
                continue
            chunk, expected, origin = found[(codec, kind)]
            name = f"{codec}-{n}.bin"
            (out / name).write_bytes(chunk)
            sha = hashlib.sha256(expected).hexdigest()
            index.append(f"{name} {len(expected)} {sha} {kind} {origin}")
    (out / "index.txt").write_text("".join(f"{line}\n" for line in index))


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    out = Path(sys.argv[1])
    with contextlib.ExitStack() as stack:
        roots = []
        for source in map(Path, sys.argv[2:]):
            if source.is_dir():
                roots.append((source.name, source))
            else:
                roots += [(source.name, m) for m in attach(source, stack)]
        extract(roots, out)


def attach(image, stack):
    """Attaches an image read-only until the stack closes; returns its mount points."""
    info = plistlib.loads(subprocess.run(
        ["hdiutil", "attach", "-readonly", "-nobrowse", "-plist", str(image)],
        check=True, capture_output=True).stdout)
    device = info["system-entities"][0]["dev-entry"]
    stack.callback(subprocess.run, ["hdiutil", "detach", device], check=True, capture_output=True)
    return [Path(e["mount-point"]) for e in info["system-entities"] if "mount-point" in e]


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Fill a mounted volume with one of the fixture content matrices.

    content.py full|small|compression|edits-1|edits-2 <root> [--case-pair] [--marker] [--tracked]

Every file's bytes come from random.Random(<seed string>), so a rerun writes the
same data. Standard library only; macOS only (uses setxattr, cp -c, aa, ditto).
"""

import argparse
import ctypes
import os
import random
import shutil
import subprocess
import tempfile

KIB = 1024
MIB = 1024 * KIB

# A fixed string that must never appear in the raw bytes of an encrypted image.
MARKER = b"RUSSET-PLAINTEXT-MARKER-0123456789\n"

WORDS = (
    "apfs container volume object map btree node extent inode record snapshot "
    "keybag checksum fletcher superblock checkpoint omap fsroot xattr decmpfs "
    "the of and to in is it that for on with as was at by"
).split()

_libc = ctypes.CDLL(None, use_errno=True)
_libc.setxattr.argtypes = [
    ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t,
    ctypes.c_uint32, ctypes.c_int,
]


def setxattr(path, name, value):
    """Set an extended attribute, as xattr -w does."""
    if _libc.setxattr(os.fsencode(path), name.encode(), value, len(value), 0, 0) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err), path)


def random_bytes(seed, size):
    return random.Random(seed).randbytes(size)


def text_bytes(seed, size):
    """Compressible, text-like bytes: seeded words with spaces and newlines."""
    rng = random.Random(seed)
    parts, length = [], 0
    while length < size:
        line = " ".join(rng.choices(WORDS, k=rng.randint(4, 14))) + "\n"
        parts.append(line)
        length += len(line)
    return "".join(parts).encode()[:size]


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def regular_files(root, sizes):
    for size in sizes:
        write(f"{root}/files/size-{size}", random_bytes(f"files/{size}", size))


def sparse_file(root):
    """8 MiB long, with one byte at the end and a hole before it."""
    os.makedirs(f"{root}/sparse", exist_ok=True)
    with open(f"{root}/sparse/8m-hole", "wb") as f:
        f.seek(8 * MIB - 1)
        f.write(b"\x01")


def clones(root):
    """original, a clone of it, and a clone whose middle block is rewritten."""
    original = f"{root}/clones/original"
    write(original, random_bytes("clones/original", 192 * KIB))
    subprocess.run(["cp", "-c", original, f"{root}/clones/clone"], check=True)
    subprocess.run(["cp", "-c", original, f"{root}/clones/diverged"], check=True)
    with open(f"{root}/clones/diverged", "r+b") as f:
        f.seek(64 * KIB)
        f.write(random_bytes("clones/diverged", 64 * KIB))


def hard_links(root):
    write(f"{root}/links/a/file", random_bytes("links/file", 100))
    os.makedirs(f"{root}/links/b", exist_ok=True)
    os.link(f"{root}/links/a/file", f"{root}/links/b/file")


def symlinks(root):
    d = f"{root}/symlinks"
    os.makedirs(d, exist_ok=True)
    long_target = ("x" * 99 + "/") * 9 + "x" * 100
    assert len(long_target) == 1000
    os.symlink("../files/size-1", f"{d}/relative")
    os.symlink("/usr/share/dict/words", f"{d}/absolute")
    os.symlink("does-not-exist", f"{d}/dangling")
    os.symlink(long_target, f"{d}/long")


def fifo(root):
    os.makedirs(f"{root}/special", exist_ok=True)
    os.mkfifo(f"{root}/special/fifo")


def xattrs(root):
    write(f"{root}/xattrs/small", b"has a small attribute\n")
    setxattr(f"{root}/xattrs/small", "user.small", b"s")
    write(f"{root}/xattrs/big", b"has an 8 KiB attribute\n")
    setxattr(f"{root}/xattrs/big", "user.big", random_bytes("xattrs/big", 8 * KIB))


def resource_fork(root):
    path = f"{root}/rsrc/file"
    write(path, b"data fork\n")
    with open(f"{path}/..namedfork/rsrc", "wb") as f:
        f.write(random_bytes("rsrc/file", 5000))


def big_dir(root, count):
    d = f"{root}/bigdir"
    os.makedirs(d, exist_ok=True)
    for i in range(count):
        open(f"{d}/f{i:04d}", "wb").close()


def deep_tree(root, depth):
    path = os.path.join(root, "deep", *(f"d{i:02d}" for i in range(depth)))
    write(f"{path}/leaf", b"bottom\n")


def names(root):
    os.makedirs(f"{root}/empty", exist_ok=True)
    ascii_name = "n" * 255
    utf8_name = "é" * 127 + "n"  # 254 + 1 bytes in UTF-8
    assert len(utf8_name.encode()) == 255
    for name in (ascii_name, utf8_name):
        write(f"{root}/names/{name}", name.encode())
    # The same name in two normal forms; they collide in one directory.
    write(f"{root}/unicode/nfc/café", b"nfc\n")
    write(f"{root}/unicode/nfd/café", b"nfd\n")


def modes(root):
    for mode in (0o400, 0o644, 0o755):
        path = f"{root}/modes/{mode:04o}"
        write(path, b"mode\n")
        os.chmod(path, mode)


def mtimes(root):
    """Fixed modification times, set with touch -t in UTC. Runs last."""
    for stamp in ("200001020304.05", "204006150000.00"):
        path = f"{root}/times/{stamp}"
        write(path, b"time\n")
        subprocess.run(["touch", "-t", stamp, path], check=True, env={**os.environ, "TZ": "UTC"})


def matrix(root, small):
    sizes = (0, 1, 4097) if small else (0, 1, 4095, 4096, 4097, 1 * MIB + 1)
    regular_files(root, sizes)
    sparse_file(root)
    clones(root)
    hard_links(root)
    symlinks(root)
    fifo(root)
    xattrs(root)
    resource_fork(root)
    big_dir(root, 200 if small else 5000)
    deep_tree(root, 10 if small else 60)
    names(root)
    modes(root)
    mtimes(root)


COMPRESSION_ALGS = ("zlib", "lzvn", "lzfse", "lzbitmap", "copy")
COMPRESSION_SIZES = {"3k": 3 * KIB, "200k": 200 * KIB, "5m": 5 * MIB}


def compression(root):
    """Each algorithm through aa, plus one ditto --hfsCompression tree.

    The sources are written to a temporary directory on the boot volume, so that
    ditto copies across volumes (within one volume it clones and compresses nothing).
    """
    with tempfile.TemporaryDirectory() as tmp:
        # zlib, lzvn, lzfse and lzbitmap leave random data of 200 KiB and more
        # uncompressed, so those files would only add 21 MiB of plain data to the
        # image. Only copy gets them; it stores them compressed (decmpfs type 10).
        for label, size in COMPRESSION_SIZES.items():
            write(f"{tmp}/src/text-{label}", text_bytes(f"compression/text-{label}", size))
            big = "copy-only" if size > 3 * KIB else "src"
            write(f"{tmp}/{big}/random-{label}", random_bytes(f"compression/random-{label}", size))
        for src in ("src", "copy-only"):
            subprocess.run(["aa", "archive", "-d", f"{tmp}/{src}", "-o", f"{tmp}/{src}.aar"], check=True)
        for alg in COMPRESSION_ALGS:
            dst = f"{root}/aa-{alg}"
            os.makedirs(dst)
            for src in ("src", "copy-only") if alg == "copy" else ("src",):
                subprocess.run(
                    ["aa", "extract", "-i", f"{tmp}/{src}.aar", "-d", dst, "-afsc", alg, "-afsc-all"],
                    check=True,
                )

        tree = f"{tmp}/ditto"
        write(f"{tree}/text-200k", text_bytes("ditto/text-200k", 200 * KIB))
        write(f"{tree}/text-3k", text_bytes("ditto/text-3k", 3 * KIB))
        write(f"{tree}/sub/text-64k", text_bytes("ditto/sub/text-64k", 64 * KIB))
        subprocess.run(["ditto", "--hfsCompression", tree, f"{root}/ditto"], check=True)


def edits(root, step):
    """Changes made between snapshots, to a small matrix written to <root>/a.

    Step 1 (between snap-a and snap-b) deletes, rewrites, appends, renames and
    changes a mode. Step 2 (after snap-b) rewrites a/files/size-4097 a second time,
    so that it has a different first block in snap-a, snap-b and the live volume.
    """
    a = f"{root}/a"
    with open(f"{a}/files/size-4097", "r+b") as f:
        f.write(random_bytes(f"edits-{step}/size-4097", 4096))
    if step == 1:
        os.remove(f"{a}/files/size-0")
        shutil.rmtree(f"{a}/bigdir")
        with open(f"{a}/files/size-1", "ab") as f:
            f.write(b"appended\n")
        os.chmod(f"{a}/modes/0644", 0o600)
        os.rename(f"{a}/symlinks/relative", f"{a}/symlinks/renamed")
    else:
        shutil.rmtree(f"{root}/b/deep")
        write(f"{root}/c/new", random_bytes("edits-2/new", 10000))


# Files --tracked gives a document id with chflags UF_TRACKED, as an app tracking documents
# would: plain files, one with an attribute, and the hard-linked links/a/file.
TRACKED = ("files/size-0", "files/size-1", "files/size-4097", "modes/0644", "xattrs/small",
           "links/a/file")
UF_TRACKED = 0x40


def tracked(root):
    for path in TRACKED:
        full = f"{root}/{path}"
        os.chflags(full, os.stat(full).st_flags | UF_TRACKED)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("matrix", choices=("full", "small", "compression", "edits-1", "edits-2"))
    parser.add_argument("root", help="mount point of the volume to fill")
    parser.add_argument("--case-pair", action="store_true", help="add Case.txt and case.txt")
    parser.add_argument("--marker", action="store_true", help=f"add marker.txt ({MARKER!r} repeated)")
    parser.add_argument("--tracked", action="store_true", help="give some files document ids")
    args = parser.parse_args()

    if args.matrix == "compression":
        compression(args.root)
    elif args.matrix.startswith("edits-"):
        edits(args.root, int(args.matrix[-1]))
    else:
        matrix(args.root, small=args.matrix == "small")
    if args.case_pair:
        write(f"{args.root}/Case.txt", b"upper\n")
        write(f"{args.root}/case.txt", b"lower\n")
    if args.marker:
        write(f"{args.root}/marker.txt", MARKER * 16384)
    if args.tracked:
        tracked(args.root)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""dmlog.py <recorded.jsonl> <log device or file>: compare what a RecordingDevice saw with
what reached the kernel through dm-log-writes, for harness/crash-dmlog.sh.

The recording is `opfuzz device-log` output: one JSON object per line, {"w": offset,
"data": hex} for a write and {"f": true} for a flush. The log is a dm-log-writes log
device: a super block in sector 0 (magic, version, entry count as little-endian u64,
then the sector size as a u32), then each entry as one sector-size block (target sector,
sector count, flags and data length as little-endian u64) followed by its data, padded
to whole log sectors. A write's data is its sector count of 512-byte sectors, and its
data length is 0; only a mark has a length of its own. Flags: 1 flush, 2 FUA, 4 discard,
8 mark, which carries no I/O and is skipped. These are the bytes spider's kernel 7.3 writes. Both sides are reduced
to the same form before comparing: flushes in place, and between them each run of
writes that continue one another merged into one. Exits 1 on a difference.
"""
import json
import struct
import sys

MAGIC = 0x6A736677736872
FLUSH, FUA, DISCARD, MARK = 1, 2, 4, 8


def kernel(path):
    with open(path, "rb") as f:
        raw = f.read()
    magic, version, entries, size = struct.unpack_from("<QQQI", raw, 0)
    if magic != MAGIC:
        sys.exit(f"{path}: not a dm-log-writes log")
    out = []
    at = size
    for _ in range(entries):
        sector, count, flags, data_len = struct.unpack_from("<QQQQ", raw, at)
        at += size
        length = count * 512 if count and not flags & (DISCARD | MARK) else data_len
        data = raw[at : at + length]
        at += -(-length // size) * size
        # A mark is an annotation in the log, not I/O to the device.
        if flags & MARK:
            continue
        if flags & DISCARD:
            out.append(("other", flags))
            continue
        if flags & FLUSH:
            out.append(("f",))
        if count:
            out.append(("w", sector * 512, data[: count * 512]))
        if flags & FUA:
            out.append(("f",))
    return out


def recorded(path):
    out = []
    with open(path) as f:
        for line in f:
            op = json.loads(line)
            if "f" in op:
                out.append(("f",))
            else:
                out.append(("w", op["w"], bytes.fromhex(op["data"])))
    return out


def reduce(ops):
    out = []
    for op in ops:
        last = out[-1] if out else None
        if op[0] == "w" and last and last[0] == "w" and last[1] + len(last[2]) == op[1]:
            out[-1] = ("w", last[1], last[2] + op[2])
        else:
            out.append(op)
    return out


def show(op):
    return f"write {op[1]}+{len(op[2])}" if op[0] == "w" else ("flush" if op[0] == "f" else str(op))


def main():
    want = reduce(recorded(sys.argv[1]))
    have = reduce(kernel(sys.argv[2]))
    writes = sum(op[0] == "w" for op in want)
    flushes = sum(op[0] == "f" for op in want)
    for i, (a, b) in enumerate(zip(want, have)):
        if a != b:
            sys.exit(f"entry {i}: recorded {show(a)}, kernel {show(b)}")
    if len(want) != len(have):
        extra = have[len(want) :] if len(have) > len(want) else want[len(have) :]
        sys.exit(f"recorded {len(want)} entries, kernel {len(have)}; the rest: {[show(op) for op in extra]}")
    print(f"agree: {writes} writes, {flushes} flushes")


main()

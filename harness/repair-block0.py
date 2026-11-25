#!/usr/bin/env python3
"""Replay the torn-block-0 states from an opfuzz crash-sample bundle.

    python3 harness/repair-block0.py <russet> <sample dir> <container offset> <output dir>

Checks russet before and after repair, then saves a bundle of repaired states for
guest/crash-states.py. The output directory must be new.
"""

import json
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile

BLOCK = 4096


def states(path):
    with path.open("rb") as f:
        if f.read(4) != b"RCS1":
            raise ValueError("expected an opfuzz crash-sample bundle")
        while header := f.read(8):
            sid, count = struct.unpack("<II", header)
            blocks = {}
            for _ in range(count):
                (offset,) = struct.unpack("<Q", f.read(8))
                data = f.read(BLOCK)
                if len(data) != BLOCK or offset in blocks:
                    raise ValueError(f"invalid block in state {sid}")
                blocks[offset] = data
            yield sid, blocks


def run(russet, *args):
    result = subprocess.run([russet, *args], capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"russet {args[0]} exited {result.returncode}\n{result.stdout}{result.stderr}")
    return result.stdout


def repair(russet, template, image, blocks, offset, expected):
    before = bytearray(template)
    for at, block in blocks.items():
        before[at:at + BLOCK] = block
    image.write_bytes(before)
    dry = run(russet, "repair-block0", image)
    match = re.fullmatch(
        r"Would repair block 0 at byte (\d+) from checkpoint block (\d+) \(xid (\d+)\)\.\n", dry
    )
    if match is None:
        raise ValueError(f"unexpected dry run: {dry.strip()}")
    at, checkpoint, xid = map(int, match.groups())
    if at != offset:
        raise ValueError(f"wrong container offset: {at} != {offset}")
    run(russet, "check", "--recover-block0", image)
    run(russet, "verify", "--recover-block0", image, "--manifest", expected)
    if image.read_bytes() != before:
        raise ValueError("read-only recovery or dry run changed the image")
    run(russet, "repair-block0", "--write", image)
    replacement = before[offset + checkpoint * BLOCK:offset + (checkpoint + 1) * BLOCK]
    before[offset:offset + BLOCK] = replacement
    if image.read_bytes() != before:
        raise ValueError("repair changed bytes outside block 0 or wrote the wrong superblock")
    run(russet, "check", image)
    run(russet, "verify", image, "--manifest", expected)
    info = json.loads(run(russet, "info", "--json", image))
    if info["container"]["xid"] != xid:
        raise ValueError("normal open selected a different checkpoint")
    again = run(russet, "repair-block0", "--write", image)
    if again != "Block 0 already has a valid superblock.\n" or image.read_bytes() != before:
        raise ValueError("repeating the repair changed a valid block 0")
    return replacement


def main():
    russet, sample, offset, output = sys.argv[1:]
    sample, offset, output = Path(sample).resolve(), int(offset), Path(output)
    selected = {
        s["id"]: s for s in map(json.loads, (sample / "states.jsonl").read_text().splitlines())
        if s.get("torn") == "block 0" and s.get("garbage")
    }
    if not selected:
        sys.exit("sample contains no torn-block-0 states with a garbage tail")
    output.mkdir()
    (output / "expected").symlink_to(sample / "expected", target_is_directory=True)
    template = (sample / "template.img").read_bytes()
    seen = set()
    with (
        tempfile.TemporaryDirectory(dir=output) as tmp,
        (output / "states.bin").open("wb") as bundle,
        (output / "states.jsonl").open("w") as metadata,
    ):
        bundle.write(b"RCS1")
        for sid, blocks in states(sample / "states.bin"):
            state = selected.get(sid)
            if state is None:
                continue
            if sid in seen or offset not in blocks:
                raise ValueError(f"bad torn-block-0 state {sid}")
            seen.add(sid)
            expected = sample / "expected" / f"{state['workload']}-{state['piece']}-after.json"
            blocks[offset] = repair(russet, template, Path(tmp) / "work.img", blocks, offset, expected)
            bundle.write(struct.pack("<II", sid, len(blocks)))
            for at, data in blocks.items():
                bundle.write(struct.pack("<Q", at))
                bundle.write(data)
            print(json.dumps(state), file=metadata)
            print(f"Repaired state {sid}", flush=True)
    if seen != selected.keys():
        sys.exit(f"missing states: {sorted(selected.keys() - seen)}")
    print(f"Repaired and verified {len(seen)} states")


if __name__ == "__main__":
    main()

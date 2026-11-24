#!/usr/bin/env python3
"""analyze.py <run dir> <output prefix>: summarize the scale experiment's copies.

Reads them with `probe` and `russet` (target/debug/) and writes <output prefix>.json and
<output prefix>.txt:

- for each formatted size: the checkpoint rings, the internal pool and its bitmap ring, the
  space manager's geometry and size, chunk-info and address blocks, the free-queue node
  limits, non-zero allocation-zone records, and the ephemeral objects;
- for the 20 GiB, 4 GiB and 8 TiB runs, copy by copy: which chunk-info and address blocks
  and which chunks carry the copy's xid (the commit rewrote them), the free count, the zone
  records, and for the 4 GiB fill where the copy's new data and metadata blocks lie;
- for every copy: whether `russet info` opens it, and whether a read-only `russet mount`
  reads its files back with the content the guest wrote.
"""
import glob
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
PROBE = os.path.join(ROOT, "target/debug/probe")
RUSSET = os.path.join(ROOT, "target/debug/russet")
MIB = 1 << 20
# What guest.py wrote: name -> (length, byte)
FILES = {"small": (5000, 0x5a), "a": (5000, 0x5a), "b": (MIB, 0x5a), "tail": (MIB, 0x5a)}


def probe(*args):
    return json.loads(subprocess.run([PROBE, *args], check=True, capture_output=True,
                                     text=True).stdout)


def info(img):
    p = subprocess.run([RUSSET, "info", img], capture_output=True, text=True)
    return "ok" if p.returncode == 0 else p.stderr.strip()


def read_back(img):
    """Mounts img read-only and checks the files guest.py wrote; {name: "ok" | problem}."""
    mnt = tempfile.mkdtemp(prefix="russet-scale-")
    try:
        p = subprocess.run([RUSSET, "mount", img, mnt], capture_output=True, text=True)
        if p.returncode != 0:
            return {"mount": p.stderr.strip()}
        for _ in range(50):
            if os.path.ismount(mnt):
                break
            time.sleep(0.1)
        out = {}
        for name in sorted(os.listdir(mnt)):
            if name not in FILES:
                continue
            length, byte = FILES[name]
            with open(os.path.join(mnt, name), "rb") as f:
                data = f.read()
            out[name] = "ok" if data == bytes([byte]) * length else \
                f"wrong: {len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()[:16]}"
        return out
    finally:
        subprocess.run(["fusermount3", "-u", mnt], capture_output=True)
        os.rmdir(mnt)


def geometry(img):
    cp = probe("checkpoints", img)
    sm = probe("spaceman", img)
    dev = sm["devices"][0]
    return {
        "blocks": dev["block_count"],
        "desc_blocks": cp["desc_blocks"], "data_blocks": cp["data_blocks"],
        "desc_base": cp["desc_base"], "data_base": cp["data_base"],
        "ip_blocks": sm["ip_block_count"], "ip_base": sm["ip_base"],
        "ip_bm_blocks": sm["ip_bm_block_count"], "ip_bm_size": sm["ip_bm_size_in_blocks"],
        "ip_bm_base": sm["ip_bm_base"],
        "blocks_per_chunk": sm["blocks_per_chunk"], "chunks_per_cib": sm["chunks_per_cib"],
        "cibs_per_cab": sm["cibs_per_cab"], "chunks": dev["chunk_count"],
        "cibs": dev["cib_count"], "cabs": dev["cab_count"],
        "spaceman_size": sm["spaceman"]["size"], "struct_size": sm["struct_size"],
        "node_limits": [q["node_limit"] for q in sm["queues"]],
        "zones": sm["zones"], "ephemeral": [(e["type"], e["size"]) for e in sm["ephemeral"]],
        "map_blocks": len(next(c for c in cp["checkpoints"]
                               if c["xid"] == cp["newest_complete_xid"])["map_blocks"]),
        "free": dev["free_count"], "flags": sm["flags"],
    }


def rewritten(img):
    """The space-manager blocks and chunks that carry the newest checkpoint's xid."""
    sm = probe("spaceman", img)
    x = sm["xid"]
    cibs = [(c["index"], c["addr"]) for c in sm["cibs"] if c["header"].get("xid") == x]
    chunks = [(c["index"], i, ch["addr"]) for c in sm["cibs"]
              for i, ch in enumerate(c["chunks"]) if ch["xid"] == x]
    cabs = [(c["index"], c["addr"]) for c in sm["cabs"] if c["header"].get("xid") == x]
    bitmapped = sum(1 for c in sm["cibs"] for ch in c["chunks"] if ch["bitmap_addr"])
    return {"xid": x, "free": sm["devices"][0]["free_count"], "cibs_rewritten": cibs,
            "cabs_rewritten": cabs, "cabs": len(sm["cabs"]),
            "chunks_rewritten": [(c, i) for c, i, _ in chunks],
            "chunk_addrs": [a for _, _, a in chunks],
            "chunks_with_bitmap": bitmapped, "zones": sm["zones"],
            "queues": [(q["name"], q["count"]) for q in sm["queues"][:2]]}


def landed(old, new):
    """Where the blocks that changed between two copies lie: data (raw) and objects."""
    changed = probe("diff", old, new)["changed"]
    data = [c["block"] for c in changed if c["new"]["kind"] == "raw"]
    objs = [c["block"] for c in changed if c["new"]["kind"] == "object"
            and c["area"] == "main"]
    span = lambda bs: [min(bs), max(bs), len(bs)] if bs else None
    return {"data": span(data), "objects": span(objs)}


def main():
    run, prefix = sys.argv[1], sys.argv[2]
    copy = lambda name: os.path.join(run, f"{name}.img")
    result = {"formats": {}, "cibs": [], "fill": [], "end": [], "read": {}}
    for img in sorted(glob.glob(os.path.join(run, "fmt-*.img")),
                      key=lambda p: os.path.getsize(p)):
        size = os.path.basename(img)[4:-4]
        result["formats"][size] = geometry(img)
    for n in range(5):
        if os.path.exists(copy(f"cib-{n}")):
            result["cibs"].append({"copy": f"cib-{n}", **rewritten(copy(f"cib-{n}"))})
    fills = sorted(os.path.basename(p)[:-4] for p in glob.glob(os.path.join(run, "fill-*.img")))
    order = [f for f in fills if f[5:].isdigit()] + [f for f in ("fill-del", "fill-end") if f in fills]
    prev = None
    for f in order:
        row = {"copy": f, **rewritten(copy(f))}
        if prev:
            row["landed"] = landed(copy(prev), copy(f))
        result["fill"].append(row)
        prev = f
    for n in (1, 2, 3):
        if os.path.exists(copy(f"end-{n}")):
            result["end"].append({"copy": f"end-{n}", **rewritten(copy(f"end-{n}"))})
    if os.path.exists(copy("end-1")):
        result["end_geometry"] = geometry(copy("end-1"))
    for img in sorted(glob.glob(os.path.join(run, "*.img"))):
        name = os.path.basename(img)[:-4]
        result["read"][name] = {"info": info(img), "files": read_back(img)}
    result["steps"] = open(os.path.join(run, "steps.tsv")).read().splitlines()
    json.dump(result, open(prefix + ".json", "w"), indent=1)

    out = ["Formatted sizes", ""]
    keys = ["blocks", "desc_blocks", "data_blocks", "ip_blocks", "ip_bm_blocks", "ip_bm_size",
            "chunks", "cibs", "cabs", "spaceman_size", "map_blocks", "node_limits", "ephemeral",
            "zones", "flags"]
    for size, g in result["formats"].items():
        out.append(f"{size}: " + ", ".join(f"{k} {g[k]}" for k in keys))
    out.append(f"geometry: blocks_per_chunk {g['blocks_per_chunk']}, chunks_per_cib "
               f"{g['chunks_per_cib']}, cibs_per_cab {g['cibs_per_cab']}")
    for title, rows in (("20 GiB, two chunk-info blocks", result["cibs"]),
                        ("4 GiB fill", result["fill"]), ("8 TiB, near the end", result["end"])):
        out += ["", title, ""]
        for r in rows:
            out.append(f"{r['copy']}: xid {r['xid']}, free {r['free']}, cibs rewritten "
                       f"{r['cibs_rewritten']}, cabs rewritten {r['cabs_rewritten']} of {r['cabs']}, "
                       f"chunks rewritten {r['chunks_rewritten'][:12]}"
                       f"{' ...' if len(r['chunks_rewritten']) > 12 else ''} "
                       f"({len(r['chunks_rewritten'])}), chunks with a bitmap {r['chunks_with_bitmap']}, "
                       f"queues {r['queues']}, zones {r['zones'] or 'all zero'}"
                       + (f", landed {r['landed']}" if "landed" in r else ""))
    out += ["", "Reader", ""]
    for name, r in result["read"].items():
        out.append(f"{name}: info {r['info']}, files {r['files']}")
    out += ["", "Steps (job, step, seconds, error, note)", ""] + result["steps"]
    open(prefix + ".txt", "w").write("\n".join(out) + "\n")
    print("\n".join(out))


main()

#!/usr/bin/env python3
"""analyze.py <run dir> <output prefix>: summarize one run of guest.py.

Reads the step copies in <run dir> with russet's probe and `russet info` (both built in
target/debug/), and writes <output prefix>.json (everything) and <output prefix>.txt (the
tables the report quotes):

- per step: the newest complete checkpoint's xid and ring positions, block 0's xid, the
  xids in the descriptor ring and any checkpoint in it that is incomplete or whose space
  manager names reused chunk-info blocks, and whether `russet info` opens the copy;
- per step: every block that changed since the previous copy, by area and by what it holds;
- with a trace: the container device's writes, trims and the backing file's flushes inside
  each step, in order, each written block named by what the step's copy holds there (from
  the step's changed blocks; "unchanged" when the write left the bytes as they were).
"""
import json
import os
import re
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
PROBE = os.path.join(ROOT, "target/debug/probe")
RUSSET = os.path.join(ROOT, "target/debug/russet")


def probe(*args):
    return json.loads(subprocess.run([PROBE, *args], check=True, capture_output=True,
                                     text=True).stdout)


def russet_info(img):
    p = subprocess.run([RUSSET, "info", "--json", img], capture_output=True, text=True)
    if p.returncode != 0:
        return {"ok": False, "error": p.stderr.strip()}
    vols = json.loads(p.stdout).get("volumes", [])
    return {"ok": True, "volumes": [v.get("name") for v in vols]}


def regions(sm, cps):
    """Named block ranges of the container: (name, first, count)."""
    return [
        ("block0", 0, 1),
        ("desc", cps["desc_base"], cps["desc_blocks"]),
        ("data", cps["data_base"], cps["data_blocks"]),
        ("ip-bitmap", sm["ip_bm_base"], sm["ip_bm_block_count"]),
        ("pool", sm["ip_base"], sm["ip_block_count"]),
    ]


def region(regs, block):
    for name, first, count in regs:
        if first <= block < first + count:
            return name if name == "block0" else f"{name}[{block - first}]"
    return "main"


def what(desc):
    """A short name for what a block holds, from probe's description."""
    if desc["kind"] != "object":
        return desc["kind"]
    t = desc["type"]
    if desc["subtype"] not in ("other", t):
        t += "/" + desc["subtype"]
    return f"{t}@{desc['xid']}"


def runs(items):
    """Groups consecutive (block, label) pairs with the same label into runs."""
    out = []
    for block, label in items:
        if out and out[-1][2] == label and out[-1][0] + out[-1][1] == block:
            out[-1][1] += 1
        else:
            out.append([block, 1, label])
    return out


def fmt_run(r):
    b, n, label = r
    return f"{b}{'' if n == 1 else f'+{n}'} {label}"


def read_steps(run):
    steps = []
    with open(os.path.join(run, "steps.tsv")) as f:
        for line in f:
            name, begin, end, copied = line.rstrip("\n").split("\t")
            steps.append({"name": name, "begin": begin, "end": end, "copied": copied})
    return steps


TRACE = re.compile(r"^(\d\d:\d\d:\d\d\.\d+)\s+(\S+(?: \S+)?)\s+(.*?)\s+([\d.]+)\s+W?\s*(\S+)$")


def read_trace(run, info):
    """Events that matter, in order: writes and trims on the container device, and the
    backing file's flushes by the disk-image helper."""
    path = os.path.join(run, "trace.txt")
    if not os.path.exists(path):
        return None
    # File data goes through the volume's device, metadata through the container's; both
    # count blocks from the container's start.
    devs = {"/dev/" + info["container"], "/dev/" + info["volume"]}
    events = []
    for line in open(path, errors="replace"):
        line = line.rstrip()
        m = re.match(r"^(\d\d:\d\d:\d\d\.\d+)\s+(\S+)\s+(.*)$", line)
        if not m:
            continue
        t, call, rest = m.groups()
        proc = line.split()[-1]
        if devs & set(rest.split()):
            d = re.search(r"D=0x([0-9a-f]+)", rest)
            b = re.search(r"B=0x([0-9a-f]+)", rest)
            if d and b:
                events.append({"t": t, "op": call, "block": int(d.group(1), 16),
                               "bytes": int(b.group(1), 16), "proc": proc})
        elif call == "fcntl" and "FULLFSYNC" in rest and proc.startswith("diskimages-helpe"):
            events.append({"t": t, "op": "FLUSH", "proc": proc})
        elif call == "fcntl" and "BARRIERFSYNC" in rest and proc.startswith("diskimages-helpe"):
            events.append({"t": t, "op": "BARRIER", "proc": proc})
    return events


def main():
    run, prefix = sys.argv[1], sys.argv[2]
    info = json.load(open(os.path.join(run, "info.json")))
    steps = read_steps(run)
    trace = read_trace(run, info)
    imgs = [os.path.join(run, f"step-{s['name']}.img") for s in steps]

    last = imgs[-1]
    sm = probe("spaceman", last)
    cps_last = probe("checkpoints", last)
    regs = regions(sm, cps_last)
    data_blocks = cps_last["data_blocks"]

    rows, lines = [], []
    prev_img = None
    for s, img in zip(steps, imgs):
        cps = probe("checkpoints", img)
        newest = next(c for c in cps["checkpoints"] if c["xid"] == cps["newest_complete_xid"])
        f = newest["fields"]
        row = {
            "step": s["name"],
            "xid": newest["xid"],
            "block0_xid": cps["block0"]["fields"]["xid"],
            "block0_differs": cps["block0"]["differs_from_newest"],
            "desc": [f["desc_index"], f["desc_len"]],
            "data": [f["data_index"], f["data_len"]],
            "wraps": f["data_index"] + f["data_len"] > data_blocks,
            "ring_xids": [c["xid"] for c in cps["checkpoints"]],
            "incomplete": {c["xid"]: c["problems"] for c in cps["checkpoints"] if c["problems"]},
            "stale": {c["xid"]: c["stale_space_manager"] for c in cps["checkpoints"]
                      if c["stale_space_manager"]},
            "map_blocks": len(newest["map_blocks"]),
            "mappings": len(newest["mappings"]),
            "info": russet_info(img),
        }
        if prev_img:
            changed = probe("diff", prev_img, img)["changed"]
            row["changed"] = [[c["block"], region(regs, c["block"]), what(c["new"])]
                              for c in changed]
        rows.append(row)
        prev_img = img

    # Trace events inside each step's window, each block named by what that step's copy holds.
    if trace is not None:
        for s, row in zip(steps, rows):
            # Up to the end of the copy: fs_usage stamps a call when it completes, and the
            # last flush completes just after the guest's own clock says the step ended.
            evs = [e for e in trace if s["begin"] <= e["t"] <= s["copied"]]
            named = []
            for e in evs:
                if e["op"] in ("FLUSH", "BARRIER"):
                    named.append(e["op"])
                    continue
                n = max(1, e["bytes"] // cps_last["block_size"])
                first = e["block"]
                held = {b: w for b, _, w in row.get("changed", [])}
                label = ",".join(sorted({held.get(b, "unchanged") for b in range(first, first + n)}))
                if not e["op"].startswith("Wr"):
                    label = ""
                named.append(f"{e['op']} {first}{'' if n == 1 else f'+{n}'} "
                             f"{region(regs, first)} {label}".rstrip())
            row["trace"] = named

    json.dump({"info": info, "spaceman_last": {k: sm[k] for k in (
        "ip_base", "ip_block_count", "ip_bm_base", "ip_bm_block_count")},
        "desc_blocks": cps_last["desc_blocks"], "data_blocks": data_blocks, "steps": rows},
        open(prefix + ".json", "w"), indent=1)

    out = [f"run {run}: container {info['container']}, desc ring {cps_last['desc_blocks']} "
           f"blocks at {cps_last['desc_base']}, data ring {data_blocks} blocks at "
           f"{cps_last['data_base']}, pool {sm['ip_block_count']} blocks at {sm['ip_base']}, "
           f"pool bitmap ring {sm['ip_bm_block_count']} at {sm['ip_bm_base']}", ""]
    out.append("step     xid  b0  desc   data      wrap maps  ring            incomplete/stale  info")
    for r in rows:
        bad = ",".join(f"{x}i" for x in r["incomplete"]) + ",".join(f"{x}s" for x in r["stale"])
        out.append(f"{r['step']:<8} {r['xid']:>3} {r['block0_xid']:>3}  {r['desc'][0]}+{r['desc'][1]}"
                   f"    {r['data'][0]:>3}+{r['data'][1]}  {'yes' if r['wraps'] else '-':>4}"
                   f"  {r['map_blocks']}/{r['mappings']}   {str(r['ring_xids']):<15} {bad or '-':<17} "
                   f"{'ok' if r['info']['ok'] else 'FAIL ' + r['info']['error']}")
    out.append("")
    for r in rows[1:]:
        out.append(f"{r['step']}: " + "; ".join(
            fmt_run(x) for x in runs((b, f"{reg.split('[')[0]} {w}") for b, reg, w in r["changed"])))
    if trace is not None:
        out.append("")
        for r in rows:
            out.append(f"{r['step']} trace: " + " | ".join(r.get("trace", [])))
    open(prefix + ".txt", "w").write("\n".join(out) + "\n")
    print("\n".join(out[:len(rows) + 3]))


main()

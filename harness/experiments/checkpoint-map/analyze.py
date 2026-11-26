#!/usr/bin/env python3
"""analyze.py <run dir> <out prefix>: summarize one VM's checkpoint-map run, as guest.py
left it, into <out prefix>.json and a readable <out prefix>.txt: the timeline, then one row
per checkpoint with its descriptor range, map blocks (count and flags of each), ephemeral
objects, main-queue size and the verdicts of `russet check` and fsck_apfs."""
import json
import os
import sys


def row(r):
    cp = r.get("checkpoint", {})
    main = next((q for q in r.get("queues", []) if q["name"] == "main"), {})
    check = r.get("check")
    return {
        "xid": r.get("xid"),
        "desc": cp.get("desc"), "data": cp.get("data"),
        "map_blocks": cp.get("map_blocks"), "map_heads": cp.get("map_heads"),
        "mappings": cp.get("mappings"),
        "types": sorted(set(cp.get("types", []))),
        "main_queue": {k: main.get(k) for k in ("entries", "blocks", "nodes", "node_limit")},
        "incomplete": r.get("incomplete"),
        "findings": check.get("findings") if isinstance(check, dict) else check,
        "notes": check.get("notes") if isinstance(check, dict) else None,
        "fsck_exit": r.get("fsck_exit"),
        "fsck_tail": None if r.get("fsck_exit") == "0" else r.get("fsck", "")[-1500:],
        "rings": r.get("rings"),
    }


def main():
    path, prefix = sys.argv[1], sys.argv[2]
    steps = json.load(open(os.path.join(path, "steps.json")))
    xids = sorted(int(n[4:-5]) for n in os.listdir(path) if n.startswith("xid-") and n.endswith(".json"))
    rows = [row(json.load(open(os.path.join(path, f"xid-{x}.json")))) for x in xids]
    rec = os.path.join(path, "recovered.json")
    recovered = row(json.load(open(rec))) | {"from": json.load(open(rec)).get("from")} if os.path.exists(rec) else None
    with open(prefix + ".json", "w") as f:
        json.dump({"steps": steps, "checkpoints": rows, "recovered": recovered}, f, indent=1)
    out = []
    t0 = steps[0]["t"] if steps else 0
    for s in steps:
        extra = {k: v for k, v in s.items() if k not in ("t", "step", "phase", "xid")}
        out.append(f"{s['t'] - t0:8.2f}s {s['step']:10} phase={s['phase']:7} xid={s['xid']} {json.dumps(extra) if extra else ''}")
    if rows:
        out.append(f"\nrings: {rows[0]['rings']}")
    for r in rows + ([recovered] if recovered else []):
        tag = f"recovered from {r['from']}" if r is recovered else ""
        q = r["main_queue"]
        out.append(f"\nxid {r['xid']} {tag}: desc {r['desc']} data {r['data']}; map blocks {r['map_blocks']} "
                   f"{r['map_heads']}; {r['mappings']} ephemeral {r['types']}; main queue {q['entries']} entries, "
                   f"{q['blocks']} blocks, {q['nodes']}/{q['node_limit']} nodes; findings {len(r['findings'] or [])}; "
                   f"notes {r['notes']}; fsck exit {r['fsck_exit']}")
        if r["incomplete"]:
            out.append(f"  incomplete checkpoints in the ring: {r['incomplete']}")
        if r["findings"]:
            out.append(f"  findings: {json.dumps(r['findings'])[:1500]}")
        if r["fsck_tail"]:
            out.append("  fsck: " + r["fsck_tail"].replace("\n", "\n    "))
    with open(prefix + ".txt", "w") as f:
        f.write("\n".join(out) + "\n")


main()

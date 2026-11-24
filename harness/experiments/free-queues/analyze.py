#!/usr/bin/env python3
"""analyze.py <run dir> <output prefix>: summarize one run of guest.py.

Reads every copy in <run dir> with `probe spaceman --ranges` (target/debug/probe) and writes
<output prefix>.json.gz (the series and every release) and <output prefix>.txt (the tables the
report quotes):

- per copy: xid, the space manager's free count, bits set in the chunk bitmaps, statfs's
  free blocks, and for each free queue its entry count, oldest xid, tree node count and
  blocks; whether every queued block still has its bitmap bit set; the reaper's ids;
- every block that left a queue between two copies: the queue, the xid it was queued under,
  and the xid of the copy where it was first missing. Where copies are not consecutive
  commits, that xid bounds the release from above;
- per queue: the ages (release xid minus queued xid) seen, and the largest count and node
  count reached.
"""
import collections
import gzip
import json
import os
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
PROBE = os.path.join(ROOT, "target/debug/probe")


def spaceman(img):
    return json.loads(subprocess.run([PROBE, "spaceman", "--ranges", img], check=True,
                                     capture_output=True, text=True).stdout)


def allocated(runs):
    """A test for whether a block's bit is set, from the allocated runs."""
    import bisect
    starts = [r[0] for r in runs]

    def test(b):
        i = bisect.bisect_right(starts, b) - 1
        return i >= 0 and b < runs[i][0] + runs[i][1]
    return test


def main():
    run, prefix = sys.argv[1], sys.argv[2]
    steps = [line.rstrip("\n").split("\t") for line in open(os.path.join(run, "steps.tsv"))]
    rows, releases = [], []
    prev = None  # (xid, {queue: {block: queued xid}})
    for name, copied, error, bfree, bavail in steps:
        if copied != "1":
            continue
        d = spaceman(os.path.join(run, f"{name}.img"))
        is_set = allocated(d["allocated_runs"])
        queues = {}
        row = {"step": name, "error": error, "xid": d["xid"],
               "free_count": d["devices"][0]["free_count"], "bits_set": d["bits_set"],
               "statfs_free": int(bfree) if bfree else None,
               "reaper": [d["reaper"]["next_reap_id"], d["reaper"]["completed_id"],
                          d["reaper"]["flags"]],
               "reap_lists": len(d["reap_lists"]), "ephemeral": len(d["ephemeral"])}
        for q in d["queues"][:2]:
            blocks = {}
            for xid, start, count in q.get("entries", []):
                for b in range(start, start + count):
                    blocks[b] = xid
            queues[q["name"]] = blocks
            row[q["name"]] = {"count": q["count"], "oldest": q["oldest_xid"],
                              "nodes": len(q.get("nodes", [])), "entries": len(q.get("entries", [])),
                              "blocks": len(blocks), "limit": q["node_limit"],
                              "unset_bits": sum(1 for b in blocks if not is_set(b))}
        if prev:
            pxid, pq = prev
            for qname, blocks in pq.items():
                now = queues[qname]
                gone = collections.Counter()
                for b, fx in blocks.items():
                    if now.get(b) != fx:
                        gone[fx] += 1
                for fx, n in sorted(gone.items()):
                    releases.append({"queue": qname, "queued_xid": fx, "blocks": n,
                                     "seen_released_at": d["xid"], "previous_copy_xid": pxid,
                                     "free_count": d["devices"][0]["free_count"]})
        prev = (d["xid"], queues)
        rows.append(row)

    summary = {}
    for qname in ("ip", "main"):
        rel = [r for r in releases if r["queue"] == qname]
        ages = collections.Counter()
        for r in rel:
            ages[f"{r['previous_copy_xid'] + 1 - r['queued_xid']}..{r['seen_released_at'] - r['queued_xid']}"] += r["blocks"]
        summary[qname] = {
            "released_blocks": sum(r["blocks"] for r in rel),
            "first_release_xid": min((r["seen_released_at"] for r in rel), default=None),
            "ages": dict(ages),
            "max_count": max(r[qname]["count"] for r in rows),
            "max_nodes": max(r[qname]["nodes"] for r in rows),
            "limit": rows[-1][qname]["limit"],
            "unset_bits_max": max(r[qname]["unset_bits"] for r in rows),
        }
    errors = collections.Counter(r["error"] for r in rows if r["error"])
    with gzip.open(prefix + ".json.gz", "wt") as f:
        json.dump({"rows": rows, "releases": releases, "summary": summary,
                   "errors": dict(errors)}, f, indent=1)

    out = [f"run {run}: {len(rows)} copies, xids {rows[0]['xid']}..{rows[-1]['xid']}",
           f"errors: {dict(errors) or 'none'}", ""]
    for qname, s in summary.items():
        out.append(f"{qname} queue: node limit {s['limit']}, largest count {s['max_count']}, "
                   f"most nodes {s['max_nodes']}, released {s['released_blocks']} blocks, "
                   f"first release seen at xid {s['first_release_xid']}, "
                   f"queued blocks with a clear bit at most {s['unset_bits_max']}")
        out.append(f"  ages (release xid - queued xid, as a range when copies skip commits): "
                   f"{dict(sorted(s['ages'].items(), key=lambda kv: int(kv[0].split('..')[0])))}")
    out.append("")
    out.append("step        xid  free  bits  statfs  ip:count/oldest/nodes  main:count/oldest/nodes/entries  reaper")
    stride = max(1, len(rows) // 60)
    for i, r in enumerate(rows):
        if i % stride and i != len(rows) - 1 and not r["error"] and i > 20:
            continue
        ip, m = r["ip"], r["main"]
        out.append(f"{r['step']:<10} {r['xid']:>4} {r['free_count']:>5} {r['bits_set']:>5} "
                   f"{r['statfs_free'] if r['statfs_free'] is not None else '-':>6}  "
                   f"{ip['count']:>3}/{ip['oldest']:>4}/{ip['nodes']}"
                   f"              {m['count']:>4}/{m['oldest']:>4}/{m['nodes']}/{m['entries']:<4}"
                   f"                 {r['reaper']}{' ' + r['error'] if r['error'] else ''}")
    out.append("")
    out.append("releases (queue, queued xid, blocks, first copy without them):")
    for r in releases[:400]:
        out.append(f"  {r['queue']:<4} queued {r['queued_xid']:>4}  {r['blocks']:>4} blocks  "
                   f"gone at {r['seen_released_at']} (previous copy {r['previous_copy_xid']}), "
                   f"free then {r['free_count']}")
    if len(releases) > 400:
        out.append(f"  ... {len(releases) - 400} more in the JSON")
    open(prefix + ".txt", "w").write("\n".join(out) + "\n")
    print("\n".join(out[:8]))


main()

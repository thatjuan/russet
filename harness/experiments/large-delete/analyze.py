#!/usr/bin/env python3
"""analyze.py <layout dir> <out prefix>: summarize one layout's run of the large-delete
experiment, as guest.py left it, into <out prefix>.json and a readable <out prefix>.txt.

For each case (closed, open) it lists the timeline of named steps and watcher clones, then
one row per distinct checkpoint: the main queue's entries and blocks, the reaper's fields,
the volume's file and allocation counts, what the census found changed since the previous
checkpoint, and the verdicts of `russet check` and fsck_apfs.
"""
import json
import os
import sys

VOLUME_FIELDS = ("num_files", "alloc_count", "total_blocks_freed", "fs_flags")


def volume_fields(census):
    """The volume superblock's interesting fields as 'name before → after'."""
    out = {}
    for c in census.get("detail", []):
        if c["section"] == "volume" and c["change"] == "changed":
            for f in c["fields"]:
                if f["name"] in VOLUME_FIELDS:
                    out[f["name"]] = f"{f['before']} → {f['after']}"
    return out


def records(census):
    """Catalog changes other than extents, one short line each."""
    lines = []
    for c in census.get("detail", []):
        if c["section"] != "catalog":
            continue
        fields = [f for f in c["fields"]
                  if c["change"] != "changed" or f["name"] not in ("change_time", "mod_time")]
        shown = "; ".join(f"{f['name']} {f['before']}→{f['after']}" if c["change"] == "changed"
                          else f"{f['name']}={f['after'] if f['after'] is not None else f['before']}"
                          for f in fields[:8])
        lines.append(f"{c['change']} {c['record']}: {shown}")
    return lines


def case_summary(path):
    steps = json.load(open(os.path.join(path, "steps.json")))
    xids = sorted(int(n[4:-5]) for n in os.listdir(path) if n.startswith("xid-"))
    rows = []
    for xid in xids:
        r = json.load(open(os.path.join(path, f"xid-{xid}.json")))
        main = next((q for q in r.get("queues", []) if q.get("name") == "main"), {})
        census = r.get("census", {})
        check = r.get("check")
        rows.append({
            "xid": xid,
            "steps": [s["step"] for s in steps if s["xid"] == xid],
            "main_queue": {"entries": main.get("entries"), "blocks": main.get("count"),
                           "nodes": len(main.get("nodes") or []), "node_limit": main.get("node_limit")},
            "reaper": r.get("reaper"),
            "reap_lists": r.get("reap_lists"),
            "free": r.get("free"),
            "volume": volume_fields(census),
            "census_counts": census.get("counts", {}),
            "census_ranges": census.get("ranges", {}),
            "catalog": records(census),
            "check": len(check["findings"]) if isinstance(check, dict) else check,
            "check_findings": check.get("findings", [])[:20] if isinstance(check, dict) else None,
            "fsck_exit": r.get("fsck_exit"),
            "fsck_tail": None if r.get("fsck_exit") == "0" else r.get("fsck", "")[-1500:],
        })
    recoveries = []
    for n in sorted(n for n in os.listdir(path) if n.startswith("rec-")):
        r = json.load(open(os.path.join(path, n)))
        census = r.get("census", {})
        check = r.get("check")
        recoveries.append({
            "from": r.get("from"), "xid_after": r.get("xid"), "free": r.get("free"),
            "versus_final": census.get("counts", {}), "volume": volume_fields(census),
            "catalog": records(census),
            "check": len(check["findings"]) if isinstance(check, dict) else check,
            "fsck_exit": r.get("fsck_exit"),
        })
    whole_path = os.path.join(path, "whole.json")
    whole = json.load(open(whole_path)) if os.path.exists(whole_path) else {}
    final_free = rows[-1]["free"] if rows else None
    for r in recoveries:
        r["final_free"] = final_free
    return {"steps": steps, "checkpoints": rows, "recoveries": recoveries,
            "whole": whole.get("counts", whole)}


def text(name, prep, cases):
    out = [f"{name}: {json.dumps(prep)}"]
    for case, s in cases.items():
        out.append(f"\n== {case}")
        t0 = s["steps"][0]["t"] if s["steps"] else 0
        for st in s["steps"]:
            extra = {k: v for k, v in st.items() if k not in ("t", "step", "phase", "xid")}
            out.append(f"  {st['t'] - t0:7.2f}s {st['step']:14} phase={st['phase']:10} "
                       f"xid={st['xid']} {json.dumps(extra) if extra else ''}")
        for r in s["checkpoints"]:
            q = r["main_queue"]
            rp = r["reaper"] or {}
            out.append(f"\n  xid {r['xid']} ({', '.join(r['steps'])}): main queue "
                       f"{q['entries']} entries, {q['blocks']} blocks, {q['nodes']}/{q['node_limit']} nodes; "
                       f"free {r['free']}; reaper next={rp.get('next_reap_id')} "
                       f"completed={rp.get('completed_id')} flags={rp.get('flags')} "
                       f"rlcount={rp.get('rlcount')} head={rp.get('head')} tail={rp.get('tail')}"
                       f" state_buffer_nonzero={rp.get('state_buffer_nonzero')}; "
                       f"reap lists {len(r['reap_lists'] or [])}; "
                       f"check {r['check']}; fsck exit {r['fsck_exit']}")
            if r["volume"]:
                out.append(f"    volume: {r['volume']}")
            if r["census_counts"]:
                out.append(f"    census: {r['census_counts']}")
            if r["census_ranges"]:
                out.append(f"    ranges: {r['census_ranges']}")
            out.extend(f"    {line}" for line in r["catalog"])
            if r["fsck_tail"]:
                out.append("    fsck: " + r["fsck_tail"].replace("\n", "\n      "))
        for r in s["recoveries"]:
            out.append(f"\n  recovery from {r['from']}: now xid {r['xid_after']}, free {r['free']} "
                       f"(final {r['final_free']}); check {r['check']}; fsck exit {r['fsck_exit']}")
            out.append(f"    versus final: {r['versus_final']}")
            if r["volume"]:
                out.append(f"    volume versus final: {r['volume']}")
            out.extend(f"    {line}" for line in r["catalog"])
        out.append(f"\n  whole delete: {s['whole']}")
    return "\n".join(out) + "\n"


def main():
    path, prefix = sys.argv[1], sys.argv[2]
    prep = json.load(open(os.path.join(path, "prepare.json")))
    cases = {c: case_summary(os.path.join(path, c)) for c in ("closed", "open")
             if os.path.isdir(os.path.join(path, c))}
    with open(prefix + ".json", "w") as f:
        json.dump({"prepare": prep, "cases": cases}, f, indent=1)
    with open(prefix + ".txt", "w") as f:
        f.write(text(os.path.basename(prefix), prep, cases))


main()

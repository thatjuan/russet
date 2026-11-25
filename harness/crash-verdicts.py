#!/usr/bin/env python3
"""crash-verdicts.py <sample dir> <results dir>: macOS's verdict on each crash state.

The sample is what `opfuzz crash-sample` wrote: states.jsonl and expected/ with the
manifests of each commit's earlier and later states. The results are what
guest/crash-states.py wrote on one target: results.jsonl and <id>.manifest.json. A state
is accepted when fsck_apfs -n -W passes, its volume mounts, and macOS's manifest matches
the earlier or the later state, compared as compare.py compares. Prints the counts, the
first rejections, and writes verdicts.jsonl into the results dir; exits 1 if any state is
rejected or missing.
"""

import importlib.util
import json
import os
import sys

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("compare", os.path.join(here, "compare.py"))
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)

sample, results = sys.argv[1], sys.argv[2]
with open(os.path.join(results, "results.jsonl")) as f:
    found = {r["id"]: r for r in map(json.loads, f)}
expected = {}


def manifest(workload, piece, side):
    key = (workload, piece, side)
    if key not in expected:
        expected[key] = compare.load(os.path.join(sample, "expected", f"{workload}-{piece}-{side}.json"))
    return expected[key]


counts = {}
rejected = []
with open(os.path.join(sample, "states.jsonl")) as f, open(os.path.join(results, "verdicts.jsonl"), "w") as out:
    for state in map(json.loads, f):
        r = found.get(state["id"])
        why = None
        tree = None
        walked = os.path.join(results, f"{state['id']}.manifest.json")
        if r is not None and r.get("mounted") and os.path.exists(walked):
            have = compare.load(walked)
            sides = [
                side for side in ("before", "after")
                if not any(compare.differences(manifest(state["workload"], state["piece"], side), have))
            ]
            tree = "both" if len(sides) == 2 else (sides[0] if sides else None)
            if tree is None:
                why = next(compare.differences(manifest(state["workload"], state["piece"], "after"), have))
        if r is None:
            verdict = "missing"
        elif r.get("fsck") != 0:
            verdict = "fsck, mounts as " + tree if tree else ("fsck" if not r.get("mounted") else "fsck, tree")
            why = "; ".join(r.get("fsck_errors") or [r.get("fsck_tail") or r.get("error") or ""])
        elif not r.get("mounted"):
            verdict, why = "mount", r.get("error")
        elif "error" in r:
            verdict, why = "walk", r["error"]
        else:
            verdict = tree or "tree"
        kind = "around the superblock" if state["around_superblock"] else "other"
        counts[(kind, verdict)] = counts.get((kind, verdict), 0) + 1
        if verdict not in ("before", "after", "both"):
            rejected.append((state, verdict, why))
        out.write(json.dumps({**state, "verdict": verdict, "why": why}) + "\n")

for (kind, verdict), n in sorted(counts.items()):
    print(f"{kind}: {verdict} {n}")
for state, verdict, why in rejected[:10]:
    print(f"REJECTED {state['id']} (workload {state['workload']}, commit {state['piece']}, {state['point']}): {verdict}: {why}")
sys.exit(1 if rejected else 0)

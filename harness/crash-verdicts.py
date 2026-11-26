#!/usr/bin/env python3
"""crash-verdicts.py <sample dir> <results dir>: macOS's verdict on each crash state.

The sample is what `opfuzz crash-sample` wrote: states.jsonl and expected/ with the
manifests of each commit's earlier and later states. The results are what
guest/crash-states.py wrote on one target: results.jsonl and <id>.manifest.json. A state
is accepted when fsck_apfs -n -W passes, its volume mounts, and macOS's manifest matches
the earlier or the later state, compared as compare.py compares.

Two classes of torn write are hazards the writer shares with macOS, since macOS writes
these blocks the same way (WRITE-DESIGN.md, "Commit"). They are counted apart by their
signature, and only an exact match counts:
- "torn ring superblock": the torn write is a checkpoint superblock in the descriptor
  area; fsck_apfs fails on its checksum alone, and macOS mounts the earlier state.
- "torn block 0, garbage tail": the torn write is block 0 at unmount, the sectors after
  the first are garbage, and macOS does not recognise the container.
- "commit cut before its flush": the crash came before the commit's first flush, so none
  of its checkpoint is durable, and the map blocks it had written into the descriptor
  area (some, or one torn) leave an older checkpoint there with a broken map; fsck_apfs
  fails on that older checkpoint's map or on the descriptor block's checksum alone, and
  macOS mounts the earlier state. macOS's own commits cut the same way fail fsck_apfs the
  same way (docs/format/commit.md, "A commit cut short before its flush").
Anything else that is not accepted is rejected. Prints the counts, the first rejections,
and writes verdicts.jsonl into the results dir; exits 1 if any state is rejected or
missing.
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
        errors = (r or {}).get("fsck_errors") or []
        checksum_only = bool(errors) and all(
            "o_cksum" in e and "(oid 0x1)" in e or "fsck_obj_phys failed" in e
            or "newer than" in e or "overallocation repairs" in e
            for e in errors
        )
        if (state.get("torn") == "ring superblock" and verdict == "fsck, mounts as before"
                and checksum_only):
            verdict = "known: torn ring superblock, mounts as before"
        elif (state.get("before_flush") and verdict == "fsck, mounts as before" and errors
                and all(
                    "cpm: invalid" in e or "checkpoint map is invalid" in e
                    or "fsck_obj_phys failed" in e
                    or ("o_cksum" in e and "is invalid for object" in e)
                    or "newer than" in e or "overallocation repairs" in e
                    for e in errors
                )):
            verdict = "known: commit cut before its flush, older map broken, mounts as before"
        elif (state.get("torn") == "block 0" and state.get("garbage") and verdict == "fsck"
                and r and not r.get("mounted")):
            verdict = "known: torn block 0, garbage tail, not recognised"
        kind = "around the superblock" if state["around_superblock"] else "other"
        counts[(kind, verdict)] = counts.get((kind, verdict), 0) + 1
        if verdict not in ("before", "after", "both") and not verdict.startswith("known: "):
            rejected.append((state, verdict, why))
        out.write(json.dumps({**state, "verdict": verdict, "why": why}) + "\n")

for (kind, verdict), n in sorted(counts.items()):
    print(f"{kind}: {verdict} {n}")
known = sum(n for (_, v), n in counts.items() if v.startswith("known: "))
accepted = sum(n for (_, v), n in counts.items() if v in ("before", "after", "both"))
print(f"accepted {accepted}, known hazards {known}, rejected {len(rejected)}")
for state, verdict, why in rejected[:10]:
    print(f"REJECTED {state['id']} (workload {state['workload']}, commit {state['piece']}, {state['point']}): {verdict}: {why}")
sys.exit(1 if rejected else 0)

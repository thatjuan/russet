#!/usr/bin/env python3
"""Summarize one VM's empty-parent capture: analyze.py <dir> <out prefix>.

Reads <dir>/{base,index,root,pair,single}.trees.json (from `probe trees`) and writes <out>.json and
<out>.txt. For each state and tree it gives the height, the root footer's key and node
counts, the nodes found at each level, the root's children, every index node with a single
child, and every separator that differs from its child's first key. Between states it
gives the nodes that went, those that stayed at the same block, and the surviving leaves
whose key count grew, which only a merge or a move of records would do. For the catalog
it also lists object-map mappings of identifiers no longer in the tree.
"""

import json
import pathlib
import sys

STATES = ["base", "index", "root", "pair", "single"]
# The sessions each image followed from.
STEPS = [("base", "index"), ("index", "root"), ("pair", "single")]
TREES = ["catalog", "extentref", "omap"]


def shape(tree):
    nodes = {n["oid"]: n for n in tree["nodes"]}
    levels = {}
    for n in tree["nodes"]:
        levels[n["level"]] = levels.get(n["level"], 0) + 1
    root = tree["nodes"][0]
    singles = [n["oid"] for n in tree["nodes"] if n["children"] and len(n["children"]) == 1]
    leaves = sum(n["keys"] for n in tree["nodes"] if n["level"] == 0)
    return {
        "height": tree["height"],
        "key_count": tree["key_count"],
        "node_count": tree["node_count"],
        "nodes_found": len(nodes),
        "leaf_keys_found": leaves,
        "nodes_per_level": {str(k): v for k, v in sorted(levels.items(), reverse=True)},
        "root": {"oid": root["oid"], "level": root["level"], "keys": root["keys"]},
        "single_child_index_nodes": singles,
        "empty_nodes": [n["oid"] for n in tree["nodes"] if n["keys"] == 0],
    }


def separators(tree):
    """Index entries whose key is not their child's first key. An index node lists its
    children only, so this compares the node's first key with the child's, the one
    separator `probe trees` records for every entry."""
    nodes = {n["oid"]: n for n in tree["nodes"]}
    bad = []
    for n in tree["nodes"]:
        if n["children"]:
            first = nodes.get(n["children"][0])
            if first is not None and first["first"] != n["first"]:
                bad.append(n["oid"])
    return bad


def change(old, new):
    a = {n["oid"]: n for n in old["nodes"]}
    b = {n["oid"]: n for n in new["nodes"]}
    gone = sorted(set(a) - set(b))
    kept = sorted(set(a) & set(b))
    grew = [o for o in kept if b[o]["level"] == 0 and b[o]["keys"] > a[o]["keys"]]
    return {
        "removed": len(gone),
        "removed_by_level": count_levels(a, gone),
        "added": len(set(b) - set(a)),
        "kept": len(kept),
        "kept_same_block": sum(1 for o in kept if a[o]["addr"] == b[o]["addr"]),
        "leaves_that_grew": grew,
        "level_changes": {str(o): [a[o]["level"], b[o]["level"]]
                          for o in kept if a[o]["level"] != b[o]["level"]},
    }


def count_levels(nodes, oids):
    levels = {}
    for o in oids:
        levels[str(nodes[o]["level"])] = levels.get(str(nodes[o]["level"]), 0) + 1
    return levels


def stale_mappings(state):
    live = {n["oid"] for n in state["catalog"]["nodes"]}
    # Mappings of the volume's other virtual objects (the catalog's are not the only
    # ones) have identifiers outside the catalog's; listing all those not in the tree
    # shows any the delete left behind.
    return sorted({m[0] for m in state["omap_mappings"]} - live)


def main():
    folder, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    states = {s: json.loads((folder / f"{s}.trees.json").read_text()) for s in STATES}
    result = {"version": (folder / "version.txt").read_text().strip()}
    for s in STATES:
        result[s] = {t: shape(states[s][t]) for t in TREES}
        for t in TREES:
            result[s][t]["separators_unlike_first_child"] = separators(states[s][t])
        result[s]["mappings_outside_catalog"] = stale_mappings(states[s])
        result[s]["omap_mappings"] = len(states[s]["omap_mappings"])
    for a, b in STEPS:
        result[f"{a}->{b}"] = {t: change(states[a][t], states[b][t]) for t in TREES}
    out.with_suffix(".json").write_text(json.dumps(result, indent=1) + "\n")
    lines = [f"macOS {result['version']}"]
    for s in STATES:
        lines.append(f"\n{s}: {result[s]['omap_mappings']} object-map mappings, "
                     f"outside the catalog {result[s]['mappings_outside_catalog']}")
        for t in TREES:
            lines.append(f"  {t}: {json.dumps(result[s][t])}")
    for a, b in STEPS:
        lines.append(f"\n{a} -> {b}")
        for t in TREES:
            lines.append(f"  {t}: {json.dumps(result[f'{a}->{b}'][t])}")
    out.with_suffix(".txt").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main()

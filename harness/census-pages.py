#!/usr/bin/env python3
"""Write the census pages, docs/format/census/<op>.md, from census.sh's results.

    harness/census-pages.py [<op>...]

Reads target/harness/census/<vm>/<op>/census.json for russet-macos27 and russet-macos26,
and census-open.json when an open checkpoint was copied. Changes that the noop
census (a mount and an unmount, nothing else) also shows, field for field apart from
addresses, xids and times, are set apart as the cost of mounting. A page keeps the text above its "## What macOS wrote" heading when it exists
already, so the hand-written comparison with the write-path note survives a rerun.

Fields that hold addresses, xids, checksums or times are named without their values,
by the same rules as `russet census --compare` (crates/russet/src/census/mod.rs).
"""

import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
RESULTS = ROOT / "target/harness/census"
PAGES = ROOT / "docs/format/census"
VMS = {"russet-macos27": "macOS 27.2.1 (26B131)", "russet-macos26": "macOS 26.6.2 (25G83)"}
MARK = "## What macOS wrote"

ADDRESSES = {
    "paddr", "phys_block_num", "crypto_id", "omap_oid", "extentref_tree_oid",
    "snap_meta_tree_oid", "tree_oid", "xp_desc_next", "xp_data_next", "xp_desc_index",
    "xp_data_index", "xp_desc_len", "xp_data_len",
}


def ignored(name):
    last = name.rsplit(".", 1)[-1].split("[", 1)[0]
    return (last in ADDRESSES or "xid" in last or last == "checksum"
            or last.endswith("time") or last == "timestamp" or last == "date_added")


def record_name(change):
    """The record without what depends on placement: omap records by oid, physical
    extents by owner."""
    section, record = change["section"], change["record"]
    if section.endswith("omap"):
        return record.split(" xid ")[0]
    if section == "extent refs":
        owner = next((f["after"] or f["before"] for f in change["fields"]
                      if f["name"] == "owning_obj_id"), "?")
        return f"phys of {owner}"
    return record


def show(change, field):
    """A field as the page shows it: its name alone when its value depends on placement
    or time, else its value (added, removed) or its change."""
    name = field["name"]
    if ignored(name) or name == "header.checksum":
        return f"`{name}`"
    if change["change"] == "added":
        return f"`{name}` {field['after']}"
    if change["change"] == "removed":
        return f"`{name}` {field['before']}"
    return f"`{name}` {field['before']} → {field['after']}"


def signature(change):
    """What a change is, apart from placement and time: for comparing ops and releases."""
    fields = []
    for f in change["fields"]:
        if ignored(f["name"]):
            fields.append(f["name"])
        else:
            value = f["before"] if change["change"] == "removed" else f["after"]
            fields.append(f"{f['name']}={value}")
    return (change["section"], change["change"], record_name(change), tuple(fields))


def load(vm, op, checkpoint):
    path = RESULTS / vm / op / f"{checkpoint}.json"
    return json.loads(path.read_text())["changes"] if path.exists() else None


def rows(changes):
    out = ["| Section | Change | Record | Fields |", "|---|---|---|---|"]
    for c in changes:
        fields = "; ".join(show(c, f) for f in c["fields"]) or "none"
        record = record_name(c).replace("|", "\\|")
        fields = fields.replace("|", "\\|")
        out.append(f"| {c['section']} | {c['change']} | {record} | {fields} |")
    return "\n".join(out)


def section_for(vm, changes, noop):
    if changes is None:
        return f"### {VMS[vm]}\n\nNo census: the run failed or was not made.\n"
    noise = {signature(c) for c in (noop or [])}
    own = [c for c in changes if signature(c) not in noise]
    shared = [c for c in changes if signature(c) in noise]
    text = [f"### {VMS[vm]}\n", rows(own) if own else "Nothing beyond what mounting writes.", ""]
    if shared:
        names = ", ".join(sorted({f"{c['section']} {record_name(c)}" for c in shared}))
        text.append(f"Also changed, as by every mount and unmount ([noop](noop.md)): {names}.\n")
    return "\n".join(text)


def releases(a, b):
    if a is None or b is None:
        return ""
    sa, sb = sorted(map(signature, a)), sorted(map(signature, b))
    if sa == sb:
        return "macOS 26 changed the same records and fields, to the same values, as macOS 27.\n"
    only = lambda x, y: [s for s in x if s not in y]
    lines = ["The two releases differ:", ""]
    for s in only(sa, sb):
        lines.append(f"- only macOS 27: {s[0]} {s[1]} {s[2]}: {', '.join(s[3])}")
    for s in only(sb, sa):
        lines.append(f"- only macOS 26: {s[0]} {s[1]} {s[2]}: {', '.join(s[3])}")
    return "\n".join(lines) + "\n"


def capture(op, checkpoint):
    changes = {vm: load(vm, op, checkpoint) for vm in VMS}
    noop = {vm: load(vm, "noop", "census") if op != "noop" else None for vm in VMS}
    return [releases(*changes.values()), *(section_for(vm, changes[vm], noop[vm]) for vm in VMS)]


def describe(op):
    """The op's line from guest/census-op.sh."""
    script = (ROOT / "harness/guest/census-op.sh").read_text()
    m = re.search(rf"^\t\t{re.escape(op)}\s+(.*)$", script, re.M)
    return m.group(1) if m else op


def page(op):
    path = PAGES / f"{op}.md"
    head = None
    if path.exists():
        text = path.read_text()
        if MARK in text:
            head = text.split(MARK)[0].rstrip() + "\n\n"
    if head is None:
        head = (f"# Census: {op}\n\n`{describe(op)}`, on the baseline of "
                "[harness/guest/census-op.sh](../../../harness/guest/census-op.sh), "
                "by `harness/census.sh`.\n\n")
    body = [MARK, "", *capture(op, "census")]
    if any(load(vm, op, "census-open") is not None for vm in VMS):
        body += ["## While the descriptor was open", "", *capture(op, "census-open")]
    path.write_text(head + "\n".join(body).rstrip() + "\n")
    return path


def main():
    PAGES.mkdir(parents=True, exist_ok=True)
    ops = sys.argv[1:] or sorted(p.name for p in (RESULTS / "russet-macos27").iterdir()
                                 if (p / "census.json").exists())
    for op in ops:
        print(page(op).relative_to(ROOT))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Write the census pages, docs/format/census/<op>.md, from census.sh's results.

    harness/census-pages.py [<op>...]

Reads target/harness/census/<vm>/<op>/census.json for russet-macos27, russet-macos26 and
russet-macos15, and census-open.json when an open checkpoint was copied. A release with no
results in this run keeps its section from the page, so one release can be added or
captured again on its own. Each other release is compared with macOS 27 from the tables
as the page shows them; a comparison between two kept sections keeps its paragraph. Changes that the noop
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
VMS = {
    "russet-macos27": "macOS 27.2.1 (26B131)",
    "russet-macos26": "macOS 26.6.2 (25G83)",
    "russet-macos15": "macOS 15.6.1 (24G90)",
}
# The release the others are compared with.
FIRST = "russet-macos27"
MARK = "## What macOS wrote"
OPEN = "## While the descriptor was open"
NO_CENSUS = "No census: the run failed or was not made."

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
    noise = {signature(c) for c in (noop or [])}
    own = [c for c in changes if signature(c) not in noise]
    shared = [c for c in changes if signature(c) in noise]
    text = [f"### {VMS[vm]}\n", rows(own) if own else "Nothing beyond what mounting writes.", ""]
    if shared:
        names = ", ".join(sorted({f"{c['section']} {record_name(c)}" for c in shared}))
        text.append(f"Also changed, as by every mount and unmount ([noop](noop.md)): {names}.\n")
    return "\n".join(text)


def short(vm):
    """macOS 27, for the comparison paragraphs."""
    return VMS[vm].split(".")[0]


def table_signatures(section):
    """What a section's table and its mounting line show, as signature does, for
    comparing a section kept from the page with one made now."""
    out = []
    for line in section.splitlines():
        if line.startswith("Also changed, as by every mount"):
            out += [("mount", name.strip()) for name in line.split(":", 1)[1].rstrip(".").split(", ")]
        if not line.startswith("| ") or line.startswith(("| Section ", "|---")):
            continue
        cells = [c.strip().replace("\\|", "|") for c in re.split(r"(?<!\\)\|", line)[1:-1]]
        fields = []
        for f in cells[3].split("; ") if cells[3] != "none" else []:
            m = re.fullmatch(r"`([^`]+)`(?: (.*?))?", f)
            name, value = (m.group(1), m.group(2)) if m else (f, None)
            fields.append(name if value is None else f"{name}={value.split(' → ')[-1]}")
        out.append((cells[0], cells[1], cells[2], tuple(fields)))
    return sorted(out)


def comparison(vm, first, other):
    """The paragraph that sets another release's section against macOS 27's."""
    sa, sb = table_signatures(first), table_signatures(other)
    if sa == sb:
        return f"{short(vm)} changed the same records and fields, to the same values, as {short(FIRST)}.\n"
    only = lambda x, y: [s for s in x if s not in y]
    lines = [f"{short(vm)} differs from {short(FIRST)}:", ""]
    for who, signatures in ((FIRST, only(sa, sb)), (vm, only(sb, sa))):
        for s in signatures:
            text = f"mounting changed {s[1]}" if s[0] == "mount" else f"{s[0]} {s[1]} {s[2]}: {', '.join(s[3])}"
            lines.append(f"- only {short(who)}: {text}")
    return "\n".join(lines) + "\n"


def old_parts(text):
    """A capture as the page has it: its comparison paragraphs by release, the legacy
    one ("The two releases differ") as macOS 26's, and its sections by VM."""
    head, *rest = re.split(r"(?m)^(?=### )", text)
    labels = {label: vm for vm, label in VMS.items()}
    sections = {}
    for part in rest:
        title = part.splitlines()[0][4:].strip()
        if title in labels:
            sections[labels[title]] = part.rstrip() + "\n"
    paragraphs, current = {}, None
    for block in re.split(r"\n\s*\n", head.strip()):
        if not block:
            continue
        if block.startswith("- ") and current:
            paragraphs[current] += "\n\n" + block
            continue
        current = next((vm for vm in VMS if block.startswith(short(vm) + " ")), None)
        if block.startswith("The two releases differ"):
            current = "russet-macos26"
        if current:
            paragraphs[current] = block
    return {k: v + "\n" for k, v in paragraphs.items()}, sections


def capture(op, checkpoint, old_text):
    changes = {vm: load(vm, op, checkpoint) for vm in VMS}
    noop = {vm: load(vm, "noop", "census") if op != "noop" else None for vm in VMS}
    paragraphs, kept = old_parts(old_text)
    sections = {}
    for vm in VMS:
        if changes[vm] is not None:
            sections[vm] = section_for(vm, changes[vm], noop[vm])
        else:
            sections[vm] = kept.get(vm) or f"### {VMS[vm]}\n\n{NO_CENSUS}\n"
    out = []
    for vm in VMS:
        if vm == FIRST or NO_CENSUS in sections[vm] or NO_CENSUS in sections[FIRST]:
            continue
        fresh = changes[vm] is not None or changes[FIRST] is not None
        out.append(comparison(vm, sections[FIRST], sections[vm]) if fresh or vm not in paragraphs
                   else paragraphs[vm])
    return [*out, *(sections[vm] for vm in VMS)]


def describe(op):
    """The op's line from guest/census-op.sh."""
    script = (ROOT / "harness/guest/census-op.sh").read_text()
    m = re.search(rf"^\t\t{re.escape(op)}\s+(.*)$", script, re.M)
    return m.group(1) if m else op


def page(op):
    path = PAGES / f"{op}.md"
    head, body = None, ""
    if path.exists():
        text = path.read_text()
        if MARK in text:
            head, body = text.split(MARK, 1)
            head = head.rstrip() + "\n\n"
    if head is None:
        head = (f"# Census: {op}\n\n`{describe(op)}`, on the baseline of "
                "[harness/guest/census-op.sh](../../../harness/guest/census-op.sh), "
                "by `harness/census.sh`.\n\n")
    closed, _, opened = body.partition(OPEN)
    out = [MARK, "", *capture(op, "census", closed)]
    if opened or any(load(vm, op, "census-open") is not None for vm in VMS):
        out += [OPEN, "", *capture(op, "census-open", opened)]
    path.write_text(head + "\n".join(out).rstrip() + "\n")
    return path


def main():
    PAGES.mkdir(parents=True, exist_ok=True)
    ops = sys.argv[1:] or sorted({p.parent.name for p in RESULTS.glob("*/*/census.json")})
    for op in ops:
        print(page(op).relative_to(ROOT))


if __name__ == "__main__":
    main()

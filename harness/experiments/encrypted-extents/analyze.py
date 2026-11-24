#!/usr/bin/env python3
"""analyze.py <work dir> <vm> <output prefix>: summarize one VM's run of the encrypted-extent
experiment.

For each variant, from <work dir>/<vm>/<variant>/ (guest.sh's output) and the variant images
in <work dir>/variants/: whether the volume unlocked; fsck_apfs's status and the lines it
printed about extents or crypto, before and after macOS wrote; whether the volume mounted;
which files read back with another hash than the fixture's manifest; what happened when macOS
wrote; and, read with encpatch from the image macOS left, the extents of the patched file and
of the new file. Writes <output prefix>.json and .txt.
"""
import hashlib
import json
import os
import re
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
ENCPATCH = os.path.join(ROOT, "target/debug/encpatch")
PASS = "test-passphrase-1"
EXPECTED = os.path.join(ROOT, "fixtures/out/enc-new.manifest.json")
PATCHED = {"base": "/files/size-4097", "A": "/files/size-4097", "B": "/files/size-4097",
           "B4": "/files/size-4097", "C": "/files/size-1", "D": "/sparse/8m-hole",
           "E": "/files/size-4097"}
NEW = bytes(range(256)) * 19 + bytes(136)


def read(path, default=""):
    try:
        return open(path, errors="replace").read()
    except FileNotFoundError:
        return default


def encpatch(img, *args, text=True):
    p = subprocess.run([ENCPATCH, img, PASS, *args], capture_output=True, text=text)
    return p.stdout if p.returncode == 0 else None


def hashes(manifest):
    return {e["path"]: e["sha256"] for e in manifest["entries"]
            if e["type"] == "file" and not e["path"].startswith(".fseventsd")}


def fsck(d, n):
    text = read(os.path.join(d, f"fsck{n}.txt"))
    status = read(os.path.join(d, f"fsck{n}.status"), "-").strip()
    notes = [l.strip() for l in text.splitlines()
             if re.search(r"warning|error|invalid|crypto|extent|incorrect|Fix", l, re.I)
             and "Checking" not in l]
    verdict = [l.strip() for l in text.splitlines() if "appears to be OK" in l
               or "could not be verified" in l or "found corrupt" in l.lower()]
    return {"status": status, "notes": notes, "verdict": verdict}


def walk(d, n, expected, target, after_write):
    m = os.path.join(d, f"manifest{n}.json")
    if not os.path.exists(m):
        mounted = os.path.exists(os.path.join(d, f"mount{n}.txt")) and \
            "mounted" in read(os.path.join(d, f"mount{n}.txt"))
        return {"mounted": mounted, "walk": "failed",
                "error": read(os.path.join(d, f"manifest{n}.err")).strip()[-400:],
                "target": read(os.path.join(d, f"target{n}.txt")).strip()}
    got = hashes(json.load(open(m)))
    exp = dict(expected)
    if after_write:
        exp["new.txt"] = hashlib.sha256(NEW).hexdigest()
        exp[target.lstrip("/")] = after_write
    wrong = sorted(p for p in exp.keys() | got.keys() if exp.get(p) != got.get(p))
    return {"mounted": True, "walk": "ok", "wrong": wrong,
            "target": read(os.path.join(d, f"target{n}.txt")).strip()}


def extents(img, path):
    out = encpatch(img, "list")
    if out is None:
        return None
    return [{k: r[k] for k in ("logical", "len", "phys", "crypto_id", "flags")}
            for r in json.loads(out) if r["path"] == path]


def main():
    work, vm, prefix = sys.argv[1], sys.argv[2], sys.argv[3]
    expected = hashes(json.load(open(EXPECTED)))
    rows = []
    for v, target in PATCHED.items():
        d = os.path.join(work, vm, v)
        variant_img = os.path.join(work, "variants", f"{v}.img")
        after_img = os.path.join(d, "after.img")
        base = subprocess.run([ENCPATCH, os.path.join(work, "variants", "base.img"), PASS,
                               "cat", target], capture_output=True).stdout
        written = hashlib.sha256(b"RUSS" + base[4:]).hexdigest()
        wrote = read(os.path.join(d, "write.txt")).strip()
        row = {
            "variant": v,
            "target": target,
            "unlock": read(os.path.join(d, "unlock.txt")).strip().splitlines()[-1:],
            "fsck_before": fsck(d, 1),
            "read_before": walk(d, 1, expected, target, None),
            "write": [l for l in wrote.splitlines() if "pwrite" in l or "fail" in l.lower()
                      or "mounted" in l.lower()],
            "fsck_after": fsck(d, 2),
            "read_after": walk(d, 2, expected, target, written if "pwrite 4" in wrote else None),
            "extents_patched": extents(variant_img, target),
            "extents_after": extents(after_img, target) if os.path.exists(after_img) else None,
            "new_after": extents(after_img, "/new.txt") if os.path.exists(after_img) else None,
        }
        rows.append(row)
    json.dump(rows, open(prefix + ".json", "w"), indent=1)

    out = [f"{vm}: encrypted-extent variants of enc-new", ""]
    for r in rows:
        fb, fa = r["fsck_before"], r["fsck_after"]
        rb, ra = r["read_before"], r["read_after"]
        out.append(f"== {r['variant']} ({r['target']})")
        out.append(f"  unlock: {r['unlock']}")
        out.append(f"  fsck before: status {fb['status']} {fb['verdict']}")
        out += [f"    {n}" for n in fb["notes"]]
        out.append(f"  read before: mounted {rb['mounted']}, walk {rb['walk']}, "
                   f"wrong {rb.get('wrong', rb.get('error'))}, target {rb['target'][:80]}")
        out.append(f"  extents as patched: {r['extents_patched']}")
        out.append(f"  macOS wrote: {r['write']}")
        out.append(f"  fsck after: status {fa['status']} {fa['verdict']}")
        out += [f"    {n}" for n in fa["notes"]]
        out.append(f"  read after: mounted {ra['mounted']}, walk {ra['walk']}, "
                   f"wrong {ra.get('wrong', ra.get('error'))}")
        out.append(f"  extents after macOS wrote: {r['extents_after']}")
        out.append(f"  new.txt: {r['new_after']}")
        out.append("")
    open(prefix + ".txt", "w").write("\n".join(out) + "\n")
    print("\n".join(out))


main()

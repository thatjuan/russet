#!/usr/bin/env python3
"""Compare a manifest written in a VM with the expected one.

    compare.py EXPECTED.json ACTUAL.json

Prints every difference and exits 1 if there is any. What macOS adds by itself is not a
difference: the header's image name and macOS version, anything under .fseventsd, and a
com.apple.provenance attribute the expected manifest lacks. As in
harness/roundtrip/src/compare.rs, an expected field that is null (one a manifest written
from russet_model does not predict) matches anything, and an owner or group of 99,
macOS's unknown owner, on either side matches any other: macOS shows a file stored with
99 as owned by whoever looks.
"""

import json
import sys

IGNORED_HEADER = {"image", "macos"}
ALLOWED_XATTRS = ("com.apple.provenance",)
UNKNOWN_OWNER = 99
IGNORED_PREFIXES = (".fseventsd",)


def load(path):
    with open(path) as f:
        manifest = json.load(f)
    entries = {
        e["path"]: e for e in manifest.pop("entries")
        if not e["path"].startswith(IGNORED_PREFIXES)
    }
    header = {k: v for k, v in manifest.items() if k not in IGNORED_HEADER}
    return header, entries


def differences(expected, actual):
    (eh, ee), (ah, ae) = expected, actual
    for key in sorted(eh.keys() | ah.keys()):
        if eh.get(key) != ah.get(key):
            yield f"header {key}: expected {eh.get(key)!r}, got {ah.get(key)!r}"
    for path in sorted(ee.keys() - ae.keys()):
        yield f"missing {path}"
    for path in sorted(ae.keys() - ee.keys()):
        yield f"unexpected {path}"
    for path in sorted(ee.keys() & ae.keys()):
        e, a = ee[path], ae[path]
        for field in sorted(e.keys() | a.keys()):
            want, got = e.get(field), a.get(field)
            if field == "xattrs" and isinstance(got, dict):
                got = {k: v for k, v in got.items() if k in (want or {}) or k not in ALLOWED_XATTRS}
            if field in e and want is None:
                continue
            if field in ("uid", "gid") and UNKNOWN_OWNER in (want, got):
                continue
            if want != got:
                yield f"{path}: {field} expected {want!r}, got {got!r}"


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.strip().splitlines()[2].strip())
    found = list(differences(load(sys.argv[1]), load(sys.argv[2])))
    for line in found:
        print(line)
    sys.exit(1 if found else 0)


if __name__ == "__main__":
    main()

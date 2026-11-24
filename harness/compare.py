#!/usr/bin/env python3
"""Compare a manifest written in a VM with the expected one.

    compare.py EXPECTED.json ACTUAL.json

Prints every difference and exits 1 if there is any. What macOS adds by itself is not a
difference: the header's macOS version, and anything under .fseventsd.
"""

import json
import sys

IGNORED_HEADER = {"macos"}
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
            if e.get(field) != a.get(field):
                yield f"{path}: {field} expected {e.get(field)!r}, got {a.get(field)!r}"


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.strip().splitlines()[2].strip())
    found = list(differences(load(sys.argv[1]), load(sys.argv[2])))
    for line in found:
        print(line)
    sys.exit(1 if found else 0)


if __name__ == "__main__":
    main()

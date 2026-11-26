#!/usr/bin/env python3
"""Draft a pjdfstest expected list from a run: pjdfstest-expected.py <prove.txt> [<prefix>].

Reads prove's verbose output (harness/pjdfstest.sh writes it to prove.txt) and prints, for
each failing assertion, "<test file> <assertion>  <reason>", where the reason traces the
failure to an operation the read-write mount does not offer: the refused operation itself,
a chown that stores no owner (the stat shows the old owner, or the test's other user is
refused access), or, for any later failure in the same test file, the first of those it
follows from. Prints to stderr every failing assertion it cannot trace, and exits 1 if there
is one: those need a person, and a fix or a reason of their own, before they go in a list.
<prefix> is the tests directory prove names (default /opt/pjdfstest/tests/, the suites
image's). TODO assertions, which prove passes, are left out.
"""

import re
import sys

REFUSED = {
    "mkfifo": "creating a FIFO is refused",
    "mknod": "creating a device node is refused",
    "bind": "creating a socket is refused",
    "link": "a hard link is refused",
    "rename": "this rename is refused",
    "chflags": "chflags is refused",
    "lchflags": "chflags is refused",
    "posix_fallocate": "fallocate is refused",
    "chown": "this chown is refused",
    "lchown": "this chown is refused",
    "chmod": "this chmod is refused",
    "unlink": "this unlink is refused",
    "rmdir": "this rmdir is refused",
}


# Test files whose other failures have a reason of their own, checked by hand.
KNOWN = {
    # crates/russet/src/mount/fs.rs: the kernel counts subdirectories itself, and 1 tells
    # tools like find not to rely on the count.
    "rename/24.t": "directories report st_nlink 1",
    # A symlink's target is an embedded attribute below 3,804 bytes until targets can be
    # streamed; the test's target is just under PATH_MAX.
    "symlink/03.t": "symlink targets of 3,804 bytes or more are refused",
}


def main():
    path = sys.argv[1]
    prefix = sys.argv[2] if len(sys.argv) > 2 else "/opt/pjdfstest/tests/"
    current = cause = None
    untraced = 0
    for line in open(path, errors="replace"):
        if line.startswith(prefix) and " .." in line:
            current, cause = line.split(" ", 1)[0][len(prefix):], None
            continue
        m = re.match(r"not ok (\d+)(?: - tried '(.*?)', expected (.*), got (.*))?", line)
        if not (m and current) or "# TODO" in line:
            continue
        n, command, expected, got = m.groups()
        words = (command or "").split()
        other_user = bool(words) and words[0] == "-u"
        while words and words[0] in ("-u", "-g", "-U", "--"):
            words = words[2:] if words[0] != "--" else words[1:]
        op = words[0] if words else ""
        reason = None
        if op in REFUSED and got in ("EPERM", "EOPNOTSUPP"):
            reason = REFUSED[op]
        elif op in ("stat", "lstat") and got and re.search(r"(^|,)0,0$", got) and re.search(
            r"\d+,\d+$", expected or ""
        ):
            reason = "chown stores no owner"
        elif other_user and got == "EACCES" and cause in (None, "chown stores no owner"):
            reason = "chown stores no owner, so the test user may not reach the file"
        if not reason and current in KNOWN:
            reason = KNOWN[current]
        if reason:
            cause = cause or reason
        elif cause:
            reason = f"follows from: {cause}"
        else:
            print(f"untraced: {current} {n}: {line.strip()[:200]}", file=sys.stderr)
            untraced += 1
            continue
        print(f"{current} {n}  {reason}")
    sys.exit(1 if untraced else 0)


if __name__ == "__main__":
    main()

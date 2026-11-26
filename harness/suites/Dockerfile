# The image harness/suites.sh runs the step D gate's external suites in (#87): fsx and the
# generic group of fstests from xfstests, and pjdfstest, each through a read-write russet
# mount. They need root, FUSE and a C toolchain, which the hosts keep out of their own
# systems. russet itself is built in the container from the repository it mounts.
FROM rust:1.98.1-trixie

RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        acl attr autoconf automake bc fuse3 gawk gcc git libacl1-dev libaio-dev libattr1-dev \
        libcap-dev libgdbm-dev libinih-dev libtool libtool-bin liburcu-dev liburing-dev make \
        perl pkg-config procps psmisc python3 sudo uuid-dev uuid-runtime xfsprogs xfslibs-dev \
    && rm -rf /var/lib/apt/lists/*

# xfstests at a fixed release: fsx (ltp/fsx) and the check harness.
ARG XFSTESTS_REV=v2026.11.10
RUN git clone -q https://git.kernel.org/pub/scm/fs/xfs/xfstests-dev.git /opt/xfstests \
    && cd /opt/xfstests && git checkout -q "$XFSTESTS_REV" && make -j"$(nproc)" >/dev/null \
    && useradd -m fsgqa && useradd -m 123456-fsgqa && useradd -m fsgqa2 && groupadd -f fsgqa

# pjdfstest at the revision harness/pjdfstest.sh pins.
ARG PJDFSTEST_REV=85a8aea9e685999ef0540392fd80535f873d7ff7
RUN git clone -q https://github.com/pjd/pjdfstest /opt/pjdfstest \
    && cd /opt/pjdfstest && git checkout -q "$PJDFSTEST_REV" \
    && autoreconf -ifs >/dev/null 2>&1 && ./configure -q && make -s

# fstests mounts with `mount -t fuse.russet <image> <dir>` and unmounts with `umount`,
# which call these helpers; suites/run.sh installs the russet it builds as
# /usr/local/bin/russet.
RUN printf '#!/bin/sh\nexec /usr/local/bin/russet mount --read-write=require --allow-other "$1" "$2" 2>>/tmp/russet-mount.log\n' \
        >/sbin/mount.fuse.russet \
    && printf '#!/bin/sh\nexec /usr/local/bin/russet unmount "$1"\n' >/sbin/umount.fuse.russet \
    && chmod +x /sbin/mount.fuse.russet /sbin/umount.fuse.russet

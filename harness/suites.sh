#!/bin/bash
# suites.sh <suite> <fixture> [<argument>...]: run one of the step D gate's external suites
# (#87) in the suites image, on hare or spider: fsx, pjdfstest or fstests, as
# harness/suites/run.sh describes. Builds the image from harness/suites/Dockerfile the first
# time; the container is privileged, for FUSE and the suites' root, and keeps its cargo
# registry and build in Docker volumes, apart from the host's target/.
#
#   harness/suites.sh fsx plain-ci 3600
#   harness/suites.sh pjdfstest plain-ci harness/pjdfstest-expected.txt
#   harness/suites.sh fstests plain-ci -g generic/quick
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
docker image inspect russet-suites >/dev/null 2>&1 || docker build -q -t russet-suites "$here/suites"
exec docker run --rm --privileged --device /dev/fuse -e HOST_UID="$(id -u)" -e RUSSET_PJD_OWNER \
	-e CARGO_TARGET_DIR=/build -v russet-suites-build:/build -v russet-suites-cargo:/usr/local/cargo/registry \
	-v "$root:$root" -w "$root" russet-suites "$here/suites/run.sh" "$@"

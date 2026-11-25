#!/bin/bash
# attach-bash32.sh: guest/attach.sh with and without -r under macOS's /bin/bash (3.2),
# with a stub hdiutil, so that nothing is attached. Run on a Mac:
#
#   harness/tests/attach-bash32.sh
#
# bash 3.2 calls an empty array unbound under `set -u`, which broke every round trip
# once attach.sh took -r (the -r case had always passed).
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/attach-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
cat >"$work/bin/hdiutil" <<'STUB'
#!/bin/bash
echo "$*" >>"${0%/*}/../calls"
printf '/dev/disk9\t\t\n/dev/disk10\tEF57347C-0000-11AA-AA11-0030654\t\n'
STUB
chmod +x "$work/bin/hdiutil"
: >"$work/image.img"
status=0
for args in "" "-r"; do
    # shellcheck disable=SC2086 # the empty case passes no argument
    got=$(PATH="$work/bin:$PATH" /bin/bash "$here/guest/attach.sh" $args "$work/image.img" 2>&1) || true
    if [[ $got == disk10 ]]; then
        echo "attach.sh ${args:-(no -r)}: ok"
    else
        echo "attach.sh ${args:-(no -r)}: FAIL: $got"
        status=1
    fi
done
grep -q -- '-readonly' "$work/calls" || { echo "FAIL: -r did not attach read-only"; status=1; }
[[ $(grep -c -- '-readonly' "$work/calls") -eq 1 ]] || { echo "FAIL: -readonly passed without -r"; status=1; }
exit $status

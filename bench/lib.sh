# Shared by run.sh and raw.sh: run records, CPU accounting and the result file.
# Each workload run appends one JSON object to $records; finish() wraps them
# with the host description into the --out file.

bench_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
records=$(mktemp)
scratch=$(mktemp -d)
trap 'rm -rf "$records" "$scratch"' EXIT
tick=$(getconf CLK_TCK)

# Prints the error, keeps it in $scratch/error for run.sh, and exits.
die() { echo "FAIL: $*" >&2; echo "$*" >"$scratch/error"; exit 1; }
say() { printf '%s %s\n' "$(date +%T)" "$*" >&2; }

# User and system CPU ticks of the waited-for children of shell $1 (a
# $BASHPID), which include every workload command it has run.
children_cpu() {
  local stat
  stat=$(</proc/"$1"/stat)
  set -- ${stat##*) }  # fields from 3 on; cutime and cstime are fields 16 and 17
  echo "${14} ${15}"
}

# User plus system CPU seconds used so far by process $1.
process_cpu() {
  local stat
  stat=$(</proc/"$1"/stat)
  set -- ${stat##*) }  # utime and stime are fields 14 and 15
  echo $(( ${12} + ${13} ))
}

# Pulls read metrics out of fio's JSON output (one group-reported job).
fio_metrics() {
  python3 -c '
import json, sys
r = json.load(open(sys.argv[1]))["jobs"][0]["read"]
p = r["clat_ns"].get("percentile", {})
print(json.dumps({
    "bytes": r["io_bytes"], "bw_mib_s": r["bw_bytes"] / 2**20, "iops": r["iops"],
    "p50_us": p.get("50.000000", 0) / 1e3, "p99_us": p.get("99.000000", 0) / 1e3,
}))' "$1"
}

# field <json> <name>: the number stored under "name" in a flat JSON object.
field() {
  [[ $1 =~ \"$2\":\ ([0-9.e+-]+) ]] || die "no $2 in $1"
  echo "${BASH_REMATCH[1]}"
}

# record <workload> <run> <wall microseconds> <cpu before> <cpu after> <driver cpu|null> <metrics json>
# CPU arguments are in clock ticks.
record() {
  python3 -c '
import json, sys
hz, w, run, wall, cpu0, cpu1, drv, m = sys.argv[1:]
hz = int(hz)
(u0, s0), (u1, s1) = map(int, cpu0.split()), map(int, cpu1.split())
rec = {"workload": w, "run": int(run), "wall_s": int(wall) / 1e6,
       "reader_user_s": (u1 - u0) / hz, "reader_sys_s": (s1 - s0) / hz,
       "driver_cpu_s": None if drv == "null" else int(drv) / hz}
rec.update(json.loads(m))
print(json.dumps(rec))' "$tick" "$@" >>"$records"
}

# record_error <workload> <run> <message>
record_error() {
  python3 -c 'import json, sys; print(json.dumps({"workload": sys.argv[1], "run": int(sys.argv[2]), "error": sys.argv[3]}))' \
    "$@" >>"$records"
}

# Describes block device $1: its model, or for a loop device the backing file
# and the model of the disks under it.
describe_device() {
  local dev name parent backing src
  dev=$(readlink -f "$1")
  name=$(basename "$dev")
  parent=$(lsblk -ndo PKNAME "$dev" 2>/dev/null)
  [[ -n $parent ]] || parent=$name
  if [[ -f /sys/class/block/$parent/loop/backing_file ]]; then
    backing=$(<"/sys/class/block/$parent/loop/backing_file")
    src=$(findmnt -nvo SOURCE -T "$backing")
    echo "$dev: loop on $backing (direct I/O $(<"/sys/class/block/$parent/loop/dio")), on $(lsblk -nso MODEL "$src" | awk 'NF' | sort -u | paste -sd+)"
  else
    echo "$dev: $(lsblk -ndo MODEL "/dev/$parent" | awk 'NF') $(lsblk -ndo VENDOR "/dev/$parent" | awk 'NF')"
  fi
}

# finish <out file> <label> <device description> <extra json object>
finish() {
  python3 -c '
import json, os, platform, sys
out, label, device, extra = sys.argv[1:5]
runs = [json.loads(l) for l in open(sys.argv[5])]
doc = {"label": label, "kernel": platform.release(), "host": platform.node(),
       "cpu": next((l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo") if l.startswith("model name")), ""),
       "cpus": os.cpu_count(), "device": device, **json.loads(extra), "runs": runs}
json.dump(doc, open(out, "w"), indent=1)' "$1" "$2" "$3" "$4" "$records"
  say "wrote $1"
}

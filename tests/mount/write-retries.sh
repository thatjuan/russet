# shellcheck shell=bash
# Shared by the workloads that collect the read-write server's retry count.

# mount_with_retry_log <russet> <image> <mount point> <log> [<mount options>...]
mount_with_retry_log() {
    local russet=$1 img=$2 mnt=$3 log=$4 i
    shift 4
    RUST_LOG=russet=info,fuser=error "$russet" mount "$@" "$img" "$mnt" \
        --read-write=require --foreground >"$log" 2>&1 &
    retry_mount_pid=$!
    for ((i = 0; i < 100; i++)); do
        mountpoint -q "$mnt" && return 0
        kill -0 "$retry_mount_pid" 2>/dev/null || break
        sleep 0.1
    done
    cat "$log" >&2
    return 1
}

# Read the final count after russet unmount has waited for the server to exit.
write_room_retries() {
    local retries
    retries=$(sed -n 's/.*write room retries at unmount: \([0-9][0-9]*\)$/\1/p' "$1")
    [[ $retries =~ ^[0-9]+$ ]] || return 1
    printf '%s\n' "$retries"
}

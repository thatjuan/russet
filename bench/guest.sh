#!/usr/bin/env bash
# Runs an Ubuntu cloud-image KVM guest on spider for benchmarking
# linux-apfs-rw, which Secure Boot keeps off the host. cloud-init installs
# the module with DKMS (Ubuntu's apfs-dkms) plus fio and a C compiler.
#
#   bench/guest.sh up <image>...   boot; each image becomes /dev/vdb, /dev/vdc, ...
#   bench/guest.sh ssh [command]   run a command in the guest as root
#   bench/guest.sh down            power off and delete the guest's disk
#
# Images are attached read-only as virtio block devices with cache=none, so the
# guest reads the host NVMe directly. State lives in ~/bench-tools/vm.
set -euo pipefail

release=stonking  # Ubuntu 26.10, the same release as spider
vm=$HOME/bench-tools/vm
port=2222
cpus=16
mem=12G

guest() {
  ssh -q -i "$vm/id_ed25519" -p "$port" -o StrictHostKeyChecking=no \
    -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 ubuntu@127.0.0.1 "$@"
}

up() {
  mkdir -p "$vm"
  cd "$vm"
  base=$release-server-cloudimg-amd64.img
  [[ -f $base ]] || curl -fsSLO "https://cloud-images.ubuntu.com/$release/current/$base"
  [[ -f id_ed25519 ]] || ssh-keygen -q -t ed25519 -N '' -f id_ed25519
  qemu-img create -q -f qcow2 -F qcow2 -b "$base" guest.qcow2 20G
  cat >user-data <<EOF
#cloud-config
ssh_authorized_keys: ['$(cat id_ed25519.pub)']
package_update: true
packages: [fio, gcc, python3, dkms]
runcmd:
  - apt-get install -y linux-headers-\$(uname -r) apfs-dkms
  - modprobe apfs
  - touch /var/lib/cloud/bench-ready
EOF
  printf 'instance-id: russet-bench\nlocal-hostname: russet-bench\n' >meta-data
  cloud-localds seed.iso user-data meta-data

  drives=()
  for img in "$@"; do
    drives+=(-drive "file=$img,if=virtio,format=raw,cache=none,aio=native,readonly=on")
  done
  sudo qemu-system-x86_64 -enable-kvm -cpu host -smp "$cpus" -m "$mem" \
    -drive file=guest.qcow2,if=virtio -cdrom seed.iso \
    "${drives[@]}" \
    -netdev "user,id=n0,hostfwd=tcp:127.0.0.1:$port-:22" -device virtio-net-pci,netdev=n0 \
    -display none -daemonize -pidfile "$vm/qemu.pid"

  echo "waiting for cloud-init" >&2
  for _ in $(seq 120); do
    guest test -f /var/lib/cloud/bench-ready 2>/dev/null && { guest lsmod | grep -w apfs; return; }
    sleep 5
  done
  echo "guest.sh: guest not ready after 10 minutes" >&2
  return 1
}

down() {
  local pid
  pid=$(sudo cat "$vm/qemu.pid" 2>/dev/null) || pid=
  if [[ -n $pid ]]; then
    guest sudo poweroff 2>/dev/null || true
    for _ in $(seq 30); do
      sudo kill -0 "$pid" 2>/dev/null || break
      sleep 1
    done
    sudo kill "$pid" 2>/dev/null || true
  fi
  sudo rm -f "$vm/qemu.pid"
  rm -f "$vm/guest.qcow2" "$vm/seed.iso" "$vm/user-data" "$vm/meta-data"
}

case ${1:-} in
  up) shift; up "$@" ;;
  ssh) shift; guest sudo "$@" ;;
  down) down ;;
  *) sed -n '2,11p' "$0" >&2; exit 2 ;;
esac

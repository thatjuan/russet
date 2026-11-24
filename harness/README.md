# macOS round-trip harness

Two macOS VMs on main-mac, made with VMPal, and the scripts that drive them from spider or from a Mac. Every experiment and round trip in [WRITE-DESIGN.md](../docs/WRITE-DESIGN.md#verification) runs in them: they can be reset, the harness account has passwordless `sudo`, and nothing needs a person once they are set up.

| VM | macOS | CPUs, memory, disk | Folder on main-mac |
|---|---|---|---|
| `russet-macos27` | 27.2.1 (26B131) | 4, 8 GiB, 100 GB limit | `/Volumes/ExtendedStorage/VMPal/russet-macos27.vmpal` |
| `russet-macos26` | 26.6.2 (25G83) | 4, 8 GiB, 100 GB limit | `/Volumes/ExtendedStorage/VMPal/russet-macos26.vmpal` |

Each has an administrator account `russet` with passwordless `sudo`, SSH on, Spotlight off on every volume and on volumes attached later, automatic updates off, no sleep, and the Command Line Tools (for `python3`). Its display is fixed at 1280×800 at 1x, it shares no folder of the Mac's, and it has one snapshot, `clean`, taken shut down after setup. VMPal keeps the account's password; nothing in the harness needs it.

Apple's licence allows two macOS guests running at once on one Mac. `mac.sh start` refuses when two other macOS VMs are running, and the scripts start a VM only for the work at hand and shut it down afterwards.

## Using it

```sh
harness/roundtrip.sh fixtures/out/plain-ci.img.gz fixtures/out/plain-ci.manifest.json
```

This runs one image through `russet-macos27` and then `russet-macos26`. For each, it reverts the VM to `clean`, pushes the image, attaches it without mounting, runs `fsck_apfs -n -W -l`, mounts the first volume read-only with owners on, writes a manifest with `fixtures/manifest.py`, detaches, pulls the manifest and fsck output into `target/harness/<vm>/`, shuts the VM down, and compares the manifest with the expected one. `compare.py` ignores what macOS adds by itself (the header's macOS version, and anything under `.fseventsd`) and lists every other difference. Name VMs after the manifest to use only those.

The pieces, for experiments that need other steps:

| Command | Does |
|---|---|
| `vm.sh start <vm>` | Start it in the background and wait for its SSH |
| `vm.sh stop <vm>` | Shut it down |
| `vm.sh revert <vm>` | Shut it down, revert to `clean`, start it, and copy `guest/` to `~/harness/` in it |
| `vm.sh push <vm> <image>` | Copy a file into `~/images/` in the guest, keeping its holes; prints the guest path |
| `vm.sh pull <vm> <guest path> [<dir>]` | Copy a file or folder out of the guest, keeping holes |
| `vm.sh run <vm> <command...>` | Run a command as `russet` in the guest; each argument stays one argument |

In the guest, `~/harness/` holds:

| Script | Does |
|---|---|
| `attach.sh <image>` | Attach a raw image without mounting; print its container, such as `disk5` (volumes are `disk5s1` and on) |
| `fsck.sh <device>` | `fsck_apfs -n -W -l`, with `-F` when the container holds an unlocked encrypted volume |
| `mount.sh [-w] [-p <passphrase>] <volume> [<mount point>]` | Mount with stored owners, read-only unless `-w`, unlocking first with `-p`; print the mount point |
| `manifest.py` | The fixtures' manifest walker, copied from `fixtures/manifest.py` |
| `detach.sh <image>` | Unmount and detach an attached image |
| `check.sh <image> <name> <offset> [<passphrase>]` | The guest's half of `roundtrip.sh`: attach, check, mount, manifest, detach |

A run of `vm.sh run` has root through `sudo`, so an experiment can mount read-write, run `fsck_apfs` on a device it did not attach, or copy the raw image file aside after each commit.

## Timings

Measured from spider with `plain-ci` (100 MiB):

| Step | `russet-macos27` | `russet-macos26` |
|---|---|---|
| Revert to `clean` and boot to SSH | TODO | TODO |
| Round trip: push, check, pull | TODO | TODO |
| Shut down | TODO | TODO |

## How it reaches the VMs

```
spider ──ssh──▶ main-mac: russet-mac <verb> <vm>  (mac.sh) ──▶ vmpal start, stop, revert
spider ──ssh, ProxyCommand "ssh main-mac russet-mac connect <vm>"──▶ nc ──▶ guest:22 as russet
```

`vm.sh` asks main-mac only through `mac.sh`, which takes five verbs (`state`, `start`, `stop`, `revert`, `connect`) and only VMs named `russet-macos<N>`. Lifecycle verbs call the `vmpal` command line. `connect` looks up the guest's address on the Mac's local VM network (192.168.128.x) and joins it to the guest's SSH port with `nc`, so guest SSH runs end to end from spider through main-mac's `sshd` without port forwarding. Pushes and pulls are `tar` streams over that SSH: GNU tar's `-S` on spider and bsdtar in the guest both keep holes, so a 2 GiB sparse file with one byte of data crosses in a fraction of a second and stays sparse at the other end.

The harness authenticates with `~/.ssh/russet-harness` on the host that runs it, and the guest accepts the keys of spider and main-mac. Guest host keys go in `~/.ssh/russet-harness_known_hosts` under the VM's name, which stays the same across reverts.

On main-mac itself, VMPal offers two other ways in: `vmpal exec <vm> -- <command>` and `vmpal cp <file> <vm>:<path>` (or the VMPal MCP tools). `vmpal cp` keeps holes too, but it only copies files that are already on main-mac, and `exec` reads output as UTF-8 text, so the harness uses SSH for both.

### Setting up a host to run it

On spider (done once):

```sh
ssh-keygen -t ed25519 -N '' -C russet-harness@spider -f ~/.ssh/russet-harness
ssh-keyscan main-mac >> ~/.ssh/known_hosts
```

On main-mac, install the gate where SSH finds it, and authorize spider's key:

```sh
install -m 755 harness/mac.sh ~/.local/bin/russet-mac
```

The `authorized_keys` line for spider's key is one of:

```
ssh-ed25519 AAAA... russet-harness@spider
restrict,from="<spider's addresses>",command="/Users/user/.local/bin/russet-mac" ssh-ed25519 AAAA... russet-harness@spider
```

The second limits the key to the gate: `mac.sh` then reads its verb from `SSH_ORIGINAL_COMMAND`, and nothing else runs. `vm.sh` works the same with either. A copy installed at a fixed path, rather than a link into a checkout, keeps what spider may run from changing with whatever branch is checked out.

Running `vm.sh` on main-mac uses `harness/mac.sh` from the checkout directly, and needs the main-mac key in the guests (already there). macOS's Local Network privacy setting blocks apps from reaching the VM networks until allowed: a terminal app needs Local Network access in System Settings › Privacy & Security, or `nc` fails with "No route to host". Sessions through `sshd` are not affected, which is why spider is.

## Making a VM from nothing

Run on main-mac, as the user logged in there. `vmpal` is `/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine --cli` when it is not on `PATH`. Take ExtendedStorage's path from `mount | grep ExtendedStorage`, and stop if it is not mounted.

`russet-macos27`, from the macOS 27.2.1 Base OS that VMPal keeps (about 10 minutes to a running desktop):

```sh
vmpal create "baseOS:macOS 27.2.1 (26B131)" --name russet-macos27 --cpus 4 --memory 8 --disk 100 \
  --location /Volumes/ExtendedStorage/VMPal --user russet
vmpal set russet-macos27 --display 1280x800@1x --unshare Downloads \
  --settings '{"firstStart": {"fullName": "russet", "logInAutomatically": true, "remoteLogin": true}}'
vmpal wait russet-macos27
```

VMPal makes the account and keeps its password. `firstStart` must be set before the first boot, which `create` begins at once; if it is too late, `setup-guest.sh` turns SSH on anyway.

`russet-macos26`, downloaded from Apple (19.8 GB):

```sh
vmpal create download:macOS26 --name russet-macos26 --cpus 4 --memory 8 --disk 100 \
  --location /Volumes/ExtendedStorage/VMPal
vmpal set russet-macos26 --display 1280x800@1x --unshare Downloads
```

macOS 26 sets its account up in Setup Assistant, in the VM's window: TODO.

Then, for either, from a session with Local Network access (an SSH session into main-mac is enough):

```sh
# The harness keys.
vmpal exec <vm> -- /bin/sh -c 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys' \
  < <(cat ~/.ssh/russet-harness.pub; ssh user@spider cat .ssh/russet-harness.pub)
# Passwordless sudo, Spotlight, updates, sleep and the Command Line Tools, with the password VMPal keeps.
harness/vm.sh run <vm> sh -c 'cat > setup-guest.sh' < harness/setup-guest.sh
vmpal info <vm> --show-password --json | python3 -c 'import json, sys; print(json.load(sys.stdin)["account"]["password"])' |
  harness/vm.sh run <vm> sudo -S -p '' bash setup-guest.sh
harness/vm.sh run <vm> rm setup-guest.sh
# The snapshot, shut down.
vmpal stop <vm>
vmpal snapshot <vm> clean
```

`setup-guest.sh` takes TODO, most of it the Command Line Tools download.

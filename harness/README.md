# macOS round-trip harness

The macOS VMs on main-mac are made with VMPal. The scripts drive them from Linux or from a Mac. Every experiment and round trip in [WRITE-DESIGN.md](../docs/WRITE-DESIGN.md#verification) can run in them. They can be reset, the harness account has passwordless `sudo`, and nothing needs a person once they are set up.

| VM | macOS | CPUs, memory, disk | Folder on main-mac |
|---|---|---|---|
| `russet-macos27` | 27.2.1 (26B131) | 4, 8 GiB, 100 GB limit | `/Volumes/ExtendedStorage/VMPal/russet-macos27.vmpal` |
| `russet-macos26` | 26.6.2 (25G83) | 4, 8 GiB, 100 GB limit | `/Volumes/ExtendedStorage/VMPal/russet-macos26.vmpal` |
| `russet-macos15` | 15.6.1 (24G90) | 4, 8 GiB, 50 GB limit | `/Volumes/ExtendedStorage/VMPal/russet-macos15.vmpal` |

Each has an administrator account `russet` with passwordless `sudo`, SSH on, Spotlight off on every volume and on volumes attached later, automatic updates off, no sleep, and the Command Line Tools (for `python3`). Its display is fixed at 1280×800 at 1x, it shares no folder of the Mac's, and it has one snapshot, `clean`, taken shut down after setup. VMPal keeps the account's password; nothing in the harness needs it.

Apple's licence allows two macOS guests running at once on one Mac. `mac.sh start` serializes the check and startup on main-mac and refuses when two other macOS guests are already active. The scripts start a VM for each run and shut it down afterwards.

## Using it

```sh
harness/roundtrip.sh fixtures/out/plain-ci.img.gz fixtures/out/plain-ci.manifest.json
```

This runs one image through `russet-macos27` and then `russet-macos26`. For each, it reverts the VM to `clean`, pushes the image, attaches it without mounting, runs `fsck_apfs -n -W -l`, mounts the first volume read-only with owners on, writes a manifest with `fixtures/manifest.py`, detaches, pulls the manifest and fsck output into `target/harness/<vm>/`, shuts the VM down, and compares the manifest with the expected one. `compare.py` ignores what macOS adds by itself (the header's macOS version, and anything under `.fseventsd`) and lists every other difference. Name VMs after the manifest to use only those.

### The round trip

```sh
cargo build --release -p russet -p russet-roundtrip
target/release/roundtrip run [--rounds 200] [--release 27|26|15]... [--step A] [--plant]
target/release/roundtrip replay target/roundtrip/<seed>/results.jsonl <line>
```

`roundtrip run` is the round trip of the verification note, section 2, in a loop, and the gate each write-design step passes through. It takes the harness locks through `locked.sh` for the whole run and runs the selected releases in parallel. The defaults are macOS 27 and 26. Use `--release 15` for Sequoia. Each round trip goes:

1. **On Linux.** Take the image the last round left, or a template from `fixtures/out/` (`plain-ci`, `plain-cs` and `gpt` in turn). Generate a seeded sequence of `russet_model` operations under the step's rules and hand it to the `Writer`. `NoopWriter` applies nothing until russet writes, so the model is unchanged. Run the full checker, and write the expected manifest from the model.
2. **To the VM.** Push the image with `vm.sh push`, with a second seeded sequence for macOS, generated at step D, since macOS has no step's limits.
3. **In the VM** (`guest/roundtrip-guest.sh`). Attach without mounting, run `fsck_apfs -n -W -l`, mount read-only with owners, and write a manifest as root. The harness compares it with the expected one.
4. **Still in the VM.** Mount read-write and apply the macOS sequence with `guest/apply-ops.py`, which regenerates contents as `content::data` does and records each op's result. Unmount, run `fsck_apfs` again, and write a second manifest.
5. **Back on Linux.** Pull the image. `russet verify` compares russet's reading with the second manifest, and the full checker runs again. The model is rebuilt from the second manifest, and the next round starts from there.

A round passes when both runs of `fsck_apfs` pass, macOS's first manifest matches the model, `russet verify` finds no difference, and the checker finds nothing, before and after macOS.

- **Allowed differences.** The only ones are listed, each with its reason, in `roundtrip/src/compare.rs`: `.fseventsd`; `com.apple.provenance`; an owner of 99, macOS's unknown owner, which the fixtures' files are stored with and macOS shows to each user as their own; and the header's image name and macOS version. A field the model leaves `null` matches anything.
- **Chains and batches.** Rounds run in chains of `--chain` (5) on one image, and a VM is reverted to `clean` every `--batch` (50) round trips.
- **Results.** Every round trip is one line of `target/roundtrip/<seed>/results.jsonl`: the release, the macOS build, the russet commit (from git, or `RUSSET_COMMIT` in a copy without `.git`), the template, the chain's seed, the round, both rounds' seeds, the step, the op counts, any planted fault, the verdict, every failure, and the image a failed round left. A failed round ends its chain and keeps its files; a chain that passes is deleted.
- **Interruptions.** VMPal updates itself and relaunches, which suspends the VMs it runs. A round that fails in a `vm.sh` step while its VM is no longer running or answering over SSH is recorded with the verdict `interrupted`, not `fail`, and counted apart. Its image and model are put back as they were before the round, the VM is turned off and reverted, and the round runs again, up to three times. After a fourth interruption of the same round, the run stops. A failure in a healthy VM, such as `fsck_apfs` rejecting the image, is always a result.
- **Replay.** `roundtrip replay` runs the line's chain again from its first round with the same seeds and options, up to that round, and prints each verdict. `--plant` tells the model, in one seeded round per release, that a file holds other content; that round must fail, and its line must fail again on replay.

#### Measured rate

Each round trip took the no-op writer and 20 macOS operations through `plain-ci` (100 MiB), `plain-cs` and `gpt` (40 MiB), in chains of five, measured on 2026-11-25:

| Where | Round trips | Failed | Mean per round trip | Round trips an hour | Step gate, 1,000 | Stage 1 exit, 10,000 |
|---|---|---|---|---|---|---|
| macOS 27.2.1 on `host:main-mac` | 200 | 0 | 3.4 s | 1,060 | 57 min | 9.5 h |
| macOS 26.6.2 in `russet-macos26` | 200 | 0 | 4.3 s, a revert every 50 included | 772 | 1.3 h | 13 h |

The macOS 26 run (seed 14) took 70 round trips on `plain-ci`, 65 on `plain-cs` and 65 on `gpt`. Run from spider, its 200 round trips took 15 minutes 33 seconds, reverts included. With the releases in parallel, a step gate's 1,000 round trips on each takes about as long as the slower of the two: 1.3 hours on the VMs, or less with macOS 27 on the host.

### The census

```sh
harness/census.sh [<op>...]
harness/census-pages.py [<op>...]
harness/census-russet.sh
```

`census.sh` performs each operation `guest/census-op.sh` lists on macOS (all of them when none is named), in `russet-macos27` and then `russet-macos26` (`RUSSET_CENSUS_VMS`), under the lock. For each, the guest makes a fresh 40 MiB raw image formatted by `newfs_apfs`, lays down a small baseline, and copies the image once the baseline is unmounted. It then mounts the image again, performs the operation, unmounts and copies it again, and checks both copies with `fsck_apfs -n`. Back on this host, `russet census` compares the two states. Results go to `target/harness/census/<vm>/<op>/`. `census-pages.py` turns them into [docs/format/census/](../docs/format/census/README.md), keeping each page's hand-written comparison with the write-path note. A release with no results in the run keeps its section, so `RUSSET_CENSUS_VMS=russet-macos15` adds Sequoia's sections and compares them with macOS 27's. All 18 operations of the first run on both VMs took about 3 minutes on 2026-11-24: about 2 s per operation, judging by when the results arrived, and the rest booting and shutting down.

`census-russet.sh`, run after `census.sh` on the same host, repeats the operations listed in `crates/russet-write/tests/census.rs` with russet's writer on copies of macOS's baselines. It runs the full checker and `russet census --compare` against macOS's changes. The pages record what differs and why.

### Checking many creations on macOS

```sh
harness/create-batch.sh [<target>...]
```

Runs `crates/russet-write/tests/create.rs`, which commits 1,000 mixed creations on `plain-ci` and on `plain-cs-100` and 5,000 files in one directory, then checks each image with `russet verify` against the model's manifest and `russet check`, and on each target (`host:main-mac` and `russet-macos26` by default) with `roundtrip.sh`: `fsck_apfs -n -W`, a read-only mount, and macOS's walk, other-case and other-form lookups included, compared with the same manifest.

### Checking deletes

```sh
harness/delete-batch.sh [<target>...]
harness/delete-all.sh [<target>...]
harness/pjdfstest.sh [<dir>...]
harness/delete-session.sh [<fixture>...]
```

`delete-batch.sh` applies step C's cases (clones, hard links, streamed attributes, resource forks, compressed files, the FIFO, a file held open across a commit) and a delete across both systems. `delete-all.sh` deletes all of `plain-ci`'s `bigdir/`, and then every entry, a commit per hundred, and has macOS fill the emptied volume. Each checks the images with `russet check` and `russet verify` on Linux and with `fsck_apfs -n -W` and macOS's walk on each target. `pjdfstest.sh` runs pjdfstest's `unlink` and `rmdir` tests as root through a read-write mount of `plain-ci` on spider, and compares the failing assertions with `pjdfstest-expected.txt`, which lists those that fail because the mount does not offer what they use. `delete-session.sh` checks delete sessions through the mount byte for byte: a read-write mount that changes nothing must leave the image as it was; after pre-existing deletes and write-and-delete cycles that make russet release and reuse blocks, `.fseventsd` must hash as before and `modified_by[0]` must name russet; and `russet rollback` must give back the original image. `RUSSET_GATE_STEP=C harness/step-gate.sh` runs all four with the step C gate (#82).

Each round trip's line in `results.jsonl` records the main queue after the Linux side and after macOS (`queue_before_macos`, `queue_after_macos`) and russet's share of it, and splits what russet's session queued in three. The starting checkpoint's metadata stays queued until the session ends (`pinned_before_macos`). The session's own allocations and the data its starting checkpoint's files held wait two transactions before release (`releasing_before_macos`, #109 and #168). The allocated blocks each side's session has already released are `cleared_by_linux` and `cleared_by_macos`. `roundtrip queue --entries <image>` lists the queue's entries.

On spider, `harness/locked.sh --target russet-macos27 --target russet-macos26 harness/large-delete-batch.sh` checks a fragmented file's batched delete. Both macOS releases check the final and intermediate checkpoints with `fsck_apfs -n -W`, then finish the partial delete on a writable mount. Russet checks the recovered images and confirms the private entry is gone.

### Checking overwrites

```sh
harness/compressed-batch.sh [<target>...]
harness/clone-batch.sh [<target>...]
harness/differential.sh [<target>...]
harness/suites.sh fsx|pjdfstest|fstests <fixture> [<argument>...]
```

`compressed-batch.sh` rewrites and keeps the `compressed` fixture's files and truncates some to zero, and `clone-batch.sh` breaks the fixtures' clones from both sides, each checked by both systems. `differential.sh` applies one seeded sequence, the operations the model accepts, with russet to one copy of an image and with macOS to another, and the two walks must agree; it also checks that the compressed files russet keeps on a writable open or a same-size truncate read as macOS's rewritten ones do. `suites.sh` runs fsx, pjdfstest or the generic group of fstests as root through a read-write mount in a privileged container, built from `suites/Dockerfile`, on hare or spider. pjdfstest's failures are compared with an expected list that `pjdfstest-expected.py` drafts from a run and a person reviews; fstests' exclusions are in `fstests-exclude.txt`. `RUSSET_GATE_STEP=D harness/step-gate.sh` runs them all with the step D gate (#87), under `RUSSET_GATE_D_RULES` (D, or Overwrite for the data changes alone).

### Qualifying another macOS release

A macOS release joins the tested writer list in `crates/russet-write/src/eligibility/tested.txt` once it passes the macOS side of the gates. `harness/qualify-macos.sh <release>` runs that side against `russet-macos<release>`. First it records the identities that `newfs_apfs`, `diskutil` and the kernel extension stamp on images made in the guest (`guest/stamps.sh`). Then it runs the acceptance experiment, the damaged images, the macOS crash-state samples on `gpt` and `enc-new`, step D's batches, a 2 TB round trip, 1,000 round trips under step D's rules and a 500-round soak. The Linux-only parts of the gates do not depend on the macOS release and are not repeated. A part that passed is skipped when the script runs again at the same commit. Results go to `target/qualify/<commit>-macos<release>/`.

### main-mac as a host

The target `host:main-mac` gives `vm.sh`'s verbs to main-mac itself, which runs macOS 27.2.1 (26B131) like `russet-macos27`. It exists for when that VM cannot be used: on 2026-11-24, VMPal could not shut it down or revert it. main-mac is Juan's development machine, so the target keeps to these rules:

- **User only.** It runs as the user who logs in there, and never calls `sudo`, since `sudo` asks for a password there. `vm.sh run` sets `RUSSET_HOST=1`, and the guest scripts then skip `sudo`. The manifest walk skips directories it may not list, such as the `.fseventsd` a read-write mount leaves to root, which the comparisons allow.
- **Files.** All files live in a run folder, `/Volumes/ExtendedStorage/development/russet-harness/run`. `start` and `revert` make it afresh, after checking that ExtendedStorage is mounted, and `stop` deletes it. `vm.sh run` sets `HOME` to that folder, so `images/`, `out/` and `harness/` are where the guest scripts expect them. Mount points are the exception: macOS refuses a user's mount on any directory of ExtendedStorage, which is itself mounted `noowners`, so they go in `~/.russet-harness-mnt`, which `start` makes and `stop` deletes.
- **Disks.** Only images in the run folder are attached, with `hdiutil attach -nobrowse -nomount -noautofsck`. `stop` and `revert` detach only the images whose path is under the run folder, as `hdiutil info` lists them; no other disk, volume or mount is touched.
- **No system-wide changes.** Nothing changes Spotlight, settings, Finder or other processes.
- **SSH.** `vm.sh` reaches main-mac with the harness key, which must stay unrestricted for this target, since it runs commands other than the gate. Like the VMs, the target is used under the harness lock.

For example, `harness/roundtrip.sh fixtures/out/plain-cs.img.gz fixtures/out/plain-cs.manifest.json host:main-mac`, or `roundtrip run --release 27 --target 27=host:main-mac`.

### One run at a time on each target

Every run reverts the VMs it uses or empties the host's run folder. Each target has its own `flock` on `~/.russet-harness-<target>.lock` on spider (`russet-macos26`, `russet-macos27`, `russet-macos15`, `host-main-mac`). Runs on other hosts take the same locks over SSH. Locks are taken in a fixed order. A Sequoia run also reserves the macOS 26 lock as a guest slot. If the run uses both Sequoia and macOS 26, it reserves the macOS 27 lock as well. This keeps the two-guest limit across older copies of the harness.

- `vm.sh` takes its target's lock for one call, unless the script running it holds it already.
- `roundtrip`, `roundtrip.sh`, `census.sh` and `damage.sh` take the locks of the targets they are given, for their whole run.
- `locked.sh` runs any other command under the locks it names, or every lock when it names none, as the experiments' scripts do:

```sh
harness/locked.sh [--wait SECONDS] [--target TARGET]... <command...>
```

A run that holds some locks may not take more; it says which it holds and stops. Every run also holds the old single lock, `~/.russet-harness.lock`, shared, so a script from before the split, which takes that file exclusively, still excludes everyone, and they it.

A run that finds a lock held prints who holds it (host, pid, start time and command) and waits, by default up to an hour (`--wait`, or `RUSSET_HARNESS_WAIT` for the other scripts; 0 fails at once). It exits 3 if the lock is still held when the wait ends.

A lock cannot go stale. The kernel drops an `flock` when the last process holding it exits, however it exits, and an SSH session that loses its client ends and drops it too. A lock lasts as long as any process of the run: a child that outlives a killed script, such as an `ssh` to a guest, keeps it, since it may still be using the VM. The files only name the last holder. To see whether a target's lock is really held, run `flock -n ~/.russet-harness-<target>.lock true` on spider.

## Timings

Measured from spider on 2026-11-24 with `plain-ci` (100 MiB), over four runs of `roundtrip.sh` for both VMs (the shutdown over the last three):

| Step | `russet-macos27` | `russet-macos26` |
|---|---|---|
| Revert to `clean` and boot to SSH | 19 to 23 s | 27 to 29 s |
| Round trip: push, check, pull | 3 to 7 s | 5 to 7 s |
| Shut down | 10 to 11 s | 8 to 9 s |

One `roundtrip.sh` for both VMs takes about 80 s, most of it booting and shutting down; the round trip itself is the cost of each further image in the same boot. The very first round trip from spider took 15 s.

## How it reaches the VMs

```
spider ──ssh──▶ main-mac: .local/bin/russet-mac <verb> <vm>  (mac.sh) ──▶ vmpal start, stop, revert
spider ──ssh, ProxyCommand "ssh main-mac .local/bin/russet-mac connect <vm>"──▶ nc ──▶ guest:22 as russet
```

`vm.sh` asks main-mac only through `mac.sh`, which takes five verbs (`state`, `start`, `stop`, `revert`, `connect`) and only VMs named `russet-macos<N>`. Lifecycle verbs call the `vmpal` command line. `connect` looks up the guest's address on the Mac's local VM network (192.168.128.x) and joins it to the guest's SSH port with `nc`, so guest SSH runs end to end from spider, through main-mac's `sshd`, without port forwarding and without the harness knowing guest addresses. Pushes and pulls are `tar` streams over that SSH: GNU tar's `-S` on spider and bsdtar in the guest both keep holes, so a 2 GiB sparse file with one byte of data crosses in a fraction of a second and stays sparse at the other end.

The harness authenticates with `~/.ssh/russet-harness` on the host that runs it, to main-mac and to the guests alike. The guests accept the keys of spider and main-mac. Guest host keys go in `~/.ssh/russet-harness_known_hosts` under the VM's name, which stays the same across reverts.

On main-mac itself, VMPal offers two other ways in: `vmpal exec <vm> -- <command>` and `vmpal cp <file> <vm>:<path>` (or the VMPal MCP tools), which work while VMPal Tools run in the guest. Setup uses them before SSH is on. `vmpal cp` keeps holes too, but it copies only files already on main-mac, and `exec` reads output as UTF-8 text, so the harness uses SSH.

### What was set up for spider

On spider:

- `~/.ssh/russet-harness` and `.pub`, an ed25519 key without a passphrase, comment `russet-harness@spider`.
- main-mac's ed25519 host key, appended to `~/.ssh/known_hosts` with `ssh-keyscan -t ed25519 main-mac`.

On main-mac:

- spider's public key, appended as one line to `~/.ssh/authorized_keys`, unrestricted.
- The gate, installed as `~/.local/bin/russet-mac` with `install -m 755 harness/mac.sh ~/.local/bin/russet-mac`. Reinstall it after changing `mac.sh`. A copy at a fixed path, rather than a link into a checkout, keeps what spider runs from changing with whatever branch is checked out.
- `~/.ssh/russet-harness`, main-mac's own harness key, used only for the guests.

To undo it: delete the `russet-harness@spider` line from main-mac's `~/.ssh/authorized_keys`, remove `~/.local/bin/russet-mac` and `~/.ssh/russet-harness*` there, and remove `~/.ssh/russet-harness*` and the main-mac line of `~/.ssh/known_hosts` on spider.

The key could instead be limited to the gate, since `mac.sh` also reads its verb from `SSH_ORIGINAL_COMMAND` and `vm.sh` needs nothing else from main-mac:

```
restrict,from="<spider's addresses>",command="/Users/user/.local/bin/russet-mac" ssh-ed25519 AAAA... russet-harness@spider
```

### Running it on main-mac

`vm.sh` on main-mac uses `harness/mac.sh` from the checkout directly. macOS's Local Network privacy setting keeps apps from reaching the VM networks until allowed, so the terminal app needs Local Network access in System Settings › Privacy & Security, or `nc` fails with "No route to host". Commands that run under `sshd`, as spider's do, are not affected; `ssh localhost` gives a session that works.

## Making a VM from nothing

Run on main-mac, as the user logged in there, in a session with Local Network access. `vmpal` is `/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine --cli` when it is not on `PATH`. Take ExtendedStorage's path from `mount | grep ExtendedStorage`, and stop if it is not mounted. VMPal keeps the system it installs from as a Base OS file in `~/Library/Application Support/VMPal/Base OS/` on the boot disk, whatever the VM's location.

`russet-macos27`, from the macOS 27.2.1 Base OS that VMPal keeps, takes about 10 minutes to a desktop that runs commands. VMPal makes the account and keeps its password:

```sh
vmpal create "baseOS:macOS 27.2.1 (26B131)" --name russet-macos27 --cpus 4 --memory 8 --disk 100 \
  --location /Volumes/ExtendedStorage/VMPal --user russet
vmpal set russet-macos27 --display 1280x800@1x --unshare Downloads \
  --settings '{"firstStart": {"fullName": "russet", "logInAutomatically": true, "remoteLogin": true}}'
vmpal wait russet-macos27
```

`firstStart` has to be set before the first boot, which comes after the install; `setup-guest.sh` turns SSH on in case it was too late.

`russet-macos26` installs from Apple's restore image. VMPal's own download of it stalled at 15.3 of 19.8 GB, so the image was fetched with `curl`, which resumes, and checked against the SHA-256 that ipsw.me lists for build 25G83:

```sh
cd /Volumes/ExtendedStorage/development/installers
curl -fC - -O https://updates.cdn-apple.com/2026SummerFCS/fullrestores/140-75212/A2A24B94-1FC1-45A3-93F7-C51B02AF1F4D/UniversalMac_26.6.2_25G83_Restore.ipsw
shasum -a 256 UniversalMac_26.6.2_25G83_Restore.ipsw  # 885503b7f4b06609e9a512f2befd40f59730640a3f1233e3892d60affdd51c95
vmpal create --file UniversalMac_26.6.2_25G83_Restore.ipsw --name russet-macos26 --cpus 4 --memory 8 --disk 100 \
  --location /Volumes/ExtendedStorage/VMPal
vmpal set russet-macos26 --display 1280x800@1x --unshare Downloads
```

The install takes about 10 minutes. macOS 26 then sets its account up in Setup Assistant, in the VM's window (VMPal's `vmpal ui` or MCP tools can drive it): language English, country Canada, set up as new, the default languages, no accessibility features, then the account, full name and account name `russet`, with a generated password of 20 letters and digits and the Apple Account reset box cleared; sign in later, skip, agree to the licence, adult, no Location Services, the default time zone, no analytics, Screen Time later, no FileVault, the default look, and updates only downloaded. Give VMPal the password with `vmpal set russet-macos26 --user russet --account-password-file <file>`. VMPal Tools do not install themselves in an account made by hand: open My Shared Files › VMPal Tools › Install VMPal Tools in the guest's Finder, and deny the Accessibility request that follows (the harness does not use the screen). About 5 minutes in all.

For `russet-macos15`, check the available space on ExtendedStorage first. Use Apple's 15.6.1 restore image and the same Setup Assistant and VMPal Tools steps as macOS 26, substituting the VM name. Start a shell on main-mac with `harness/locked.sh --target russet-macos15 /bin/bash -i` and keep it open through installation and setup, including the first boot.

```sh
cd /Volumes/ExtendedStorage/development/installers
curl -fC - -O https://updates.cdn-apple.com/2025SummerFCS/fullrestores/093-10809/CFD6DD38-DAF0-40DA-854F-31AAD1294C6F/UniversalMac_15.6.1_24G90_Restore.ipsw
printf '%s  %s\n' 3d87686b691ac765eb6a6b3082b2334e2af9710096a00432dd519af89ff2ea78 UniversalMac_15.6.1_24G90_Restore.ipsw | shasum -a 256 -c -
vmpal create --file UniversalMac_15.6.1_24G90_Restore.ipsw --name russet-macos15 --cpus 4 --memory 8 --disk 50 \
  --location /Volumes/ExtendedStorage/VMPal
vmpal set russet-macos15 --display 1280x800@1x --local-network on --unshare Downloads
```

Installation took about five minutes. Setup Assistant and VMPal Tools took another four, and `setup-guest.sh` took about two. The guest reported build `24G90` and APFS kernel extension `2332.140.13`. On a scratch volume with a file created in the guest, `fsck_apfs` reported formatter `newfs_apfs (2332.140.13)` and last writer `apfs_kext (2332.140.13)`.

Then, for each VM:

```sh
vm=russet-macos27  # or russet-macos26 or russet-macos15
# The harness keys of main-mac and spider.
vmpal exec "$vm" -- /bin/sh -c 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && printf "%s\n" "$0" "$1" > ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys' \
  "$(cat ~/.ssh/russet-harness.pub)" "$(ssh user@spider cat .ssh/russet-harness.pub)"
# Passwordless sudo, SSH, Spotlight, updates, sleep and the Command Line Tools, given the password VMPal keeps.
vmpal cp ./harness/setup-guest.sh "${vm}:setup-guest.sh"
PW=$(vmpal info "$vm" --show-password --json | python3 -c 'import json, sys; print(json.load(sys.stdin)["account"]["password"])') \
  vmpal exec "$vm" --env PW --timeout 30m -- /bin/sh -c 'printf "%s\n" "$PW" | sudo -S -p "" bash setup-guest.sh; s=$?; rm setup-guest.sh; exit $s'
# The snapshot, taken shut down.
vmpal stop "$vm"
vmpal snapshot "$vm" clean
```

`setup-guest.sh` took 93 s on `russet-macos26`, most of it the Command Line Tools download; on `russet-macos27` it was not timed but looked similar. Each step after that is a minute or less.

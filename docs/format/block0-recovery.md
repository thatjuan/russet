# Recovering block 0

Block 0 is the bootstrap copy of the container superblock. The durable checkpoint remains in the descriptor ring after a torn block-0 write. The [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf), “Mounting an Apple File System Partition”, describes how to locate the ring from block 0 and read the checkpoints. The superblock in the ring supplies its own geometry and describes the descriptor slots that end at that superblock. The fixtures and the [Step A crash sample](../gates/step-a.md#crash-states) show the superblock with object ID 1 and type `0x80000001`, the container-superblock type with ephemeral storage.

When block 0 fails validation, russet searches the first 16 MiB of the container for a checksummed superblock in the last slot of its own checkpoint. It then reads the whole contiguous descriptor ring and checks that its superblocks agree on the container UUID, block size and count, and the positions and sizes of the two rings. Russet verifies each candidate's slot ranges, map blocks, ephemeral objects, and the lookup of its volume superblocks, starting at the highest xid. The bounded recovery path accepts up to 16 MiB of descriptor slots and up to 16 MiB of active checkpoint data.

The read-only option can fall back when a candidate's ephemeral objects are corrupt. `repair-block0` checks which checkpoint the ordinary reader would choose after replacement and refuses if it differs from the recovered checkpoint. On `--write`, the command locks the regular image file, copies the entire recovered superblock to block 0 and flushes. A retry can use the same ring if the copy tears again.

## Crash sample

The archived `opfuzz crash-sample` bundle from the Step A gate contains 20 states that tear block 0 and leave a garbage tail. The sample uses the `gpt` fixture, whose APFS partition starts at byte 20480. Use the saved bundle from `gate/step-a` to replay the same bytes. `opfuzz crash-replay` takes a saved workload log, while `opfuzz crash-sample` emits the archived byte patches used for this test.

```sh
sample=/path/to/crash-macos/sample
out="$PWD/target/repair-block0-sample"
cargo build -p russet
python3 harness/repair-block0.py target/debug/russet "$sample" 20480 "$out"
```

The replay checks that the dry run and read-only recovery leave the image byte for byte intact. It compares the recovered contents with the post-commit model, applies the repair, checks that only block 0 changed and repeats the check and comparison through an ordinary open.

For the macOS check, take the target lock with `harness/locked.sh --target <vm>` for the run. Revert the VM with `harness/vm.sh revert`, push `$sample/template.img` and `$out/states.bin` with `harness/vm.sh push`, and run `python3 harness/crash-states.py images/template.img images/states.bin 20480` in the guest through `harness/vm.sh run`. Pull `out/crash` with `harness/vm.sh pull` and run `python3 harness/crash-verdicts.py "$out" <pulled-crash-dir>`. Every repaired state should pass `fsck_apfs -n -W`, mount read-only and match the `after` or `both` manifest verdict.

On a disposable copy of the original state 4, `fsck_apfs -y` returned 8 on macOS 27.2.1 (26B131) and 26.6.2 (25G83). It reported a bad block-0 checksum and that all four ring checkpoints disagreed with block 0. A byte comparison after detaching the image found zero changes on both releases.

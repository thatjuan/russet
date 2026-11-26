# Operation sequence fuzzer

The runner applies the same operations to the model and to the writer on an isolated copy of a fixture. It compares the Linux errno for each operation. At each published checkpoint it reopens the image through the reader, runs the full checker, and compares the tree and content hashes. It repeats the comparison after closing the session and reopening the image.

Run on spider from the repository root.

```sh
cargo xtask spider -- cargo run --release -p russet-opfuzz -- run --sequences 1000 --seed 0 --threads 32
cargo xtask spider -- cargo run --release -p russet-opfuzz -- run --sequences 100000 --damaged --threads 32
cargo xtask fuzz operation_sequence 600
```

The seeded runner cycles through `plain-ci`, `plain-cs` and `gpt`. Use `--fixture` to pick one and `--length` to set the number of operations per sequence. The two smaller fixtures use a lower space floor so they can run transactions. Every sequence has its own in-memory write overlay over an immutable fixture.

Sequences draw every operation of the model: create, mkdir, symlink, write (rewrites of committed data included), truncate, set and remove attributes, chmod, utimens, rename, unlink, rmdir, link, fsync, commit, remount, and open and close of descriptors held across unlink and rename-over. The harness stands in for the kernel and the mount between the two: the kernel's lookups and checks come first (`EEXIST`, `ENOENT`, `ENAMETOOLONG`, the type checks of rename, unlink and rmdir), then the mount's (`EPERM` for an inode it did not create and for hard links), then the writer's operation. A file unlinked or replaced while open goes to the private directory until its last close or the unmount.

After every change the harness asks the writer, as the mount does, whether one more would leave the next commit no room before the main free queue's bound or the floor. If so it commits at once, and when even an empty transaction then has no room the mount goes read-only with everything it answered committed. The harness requires the committed queue, read through the reader, to be within two nodes of its limit then, or free space within 1 MiB of the floor. Later changes must fail with `EROFS`; fsync and descriptors still work. A commit refused at the bound is a failure. Sequences of 600 operations reach the stop on `plain-cs` and `gpt`, and of 1,200 on `plain-ci`; the run counts those that do.

`--delete` generates the operations of step C, pre-existing unlinks and rmdirs among them, and releases the main queue's entries as step C does. One delete sequence in 32 starts with a sweep: a run of half or more of the largest directory's files, from its first name or to its last, deleted in name order with a commit after each hundred. On `plain-ci`, whose catalog has three levels, that empties whole index nodes and can leave the root one child.

Every mount goes through the writer's eligibility check before its session opens, as `russet mount --read-write` does. The two small fixtures are below the production free-space floor, so their `LowFreeSpace` refusal is waived and the lower floor applies instead.

The damage run uses `plain-cs`. Half its sequences flip one bit in a block the original allocates, most often file data, which admission cannot see, so the writer mounts and commits. The other half take an image of the damaged corpus from `russet-damage`, or flip a bit in a catalog node of the current checkpoint; admission must refuse those. Mount refusal, a transition to read-only, and an abandoned commit are permitted outcomes. Whatever happens, no block the original allocates may change outside the fixed areas (block 0, the checkpoint rings, the internal pool and its bitmap ring), which a mount rewrites by design and the crash judge covers. A byte comparison of every touched block checks this, separately from the guard's refusal count.

On failure the seeded runner prints the seed, shrinks the operation list while preserving the failure, and saves both in `target/opfuzz/`. To replay the saved list on the spider checkout where the run wrote it, use:

```sh
target/release/opfuzz replay target/opfuzz/plain-ci-0.json
```

Use `run --plant` to simulate forgetting to increment the file counter. The control uses the same runner, checker, minimizer and replay path.

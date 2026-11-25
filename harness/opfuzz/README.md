# Operation sequence fuzzer

The runner applies the same operations to the model and to the writer on an isolated copy of a fixture. It compares the Linux errno for each operation. At each published checkpoint it reopens the image through the reader, runs the full checker, and compares the tree and content hashes. It repeats the comparison after closing the session and reopening the image.

Run on spider from the repository root.

```sh
cargo xtask spider -- cargo run --release -p russet-opfuzz -- run --sequences 1000 --seed 0 --threads 32
cargo xtask spider -- cargo run --release -p russet-opfuzz -- run --sequences 100000 --damaged --threads 32
cargo xtask fuzz operation_sequence 600
```

The seeded runner cycles through `plain-ci`, `plain-cs` and `gpt`. Use `--fixture` to pick one and `--length` to set the number of operations per sequence. The two smaller fixtures use a lower space floor so they can run transactions. Every sequence has its own in-memory write overlay over an immutable fixture.

A sequence long enough to fill the main free queue meets its bound: the writer makes no further commit and the mount drops to read-only, as WRITE-DESIGN.md specifies. The harness then reads the committed queue through the reader and requires it to be within two nodes of its limit. The reference model goes back to its last published state, every later operation of that mount must fail with `EROFS`, and the run counts the sequence as reaching the bound. On `plain-ci` that takes about 175 commits of one create each, and on `plain-cs` about 110.

Sequences cover create, mkdir, symlink, write, fsync, commit and remount. The operations of #69 (rename, unlink, rmdir, truncate, attributes, and overwriting committed data) join them by adding to `OPERATIONS` in `src/lib.rs` and to `Writer::stage` in `src/writer.rs`. Until then the reference itself enforces the writer's `EPERM` for a write over published blocks, which #69 removes.

The damage run takes the corpus from `russet-damage` and also corrupts bytes in a randomly selected catalog block. It checks the guard's refusal count separately from a byte comparison of the original allocation's touched blocks, including the fixed areas. Mount refusal, a transition to read-only, and an abandoned commit are permitted outcomes for damaged input.

On failure the seeded runner prints the seed, shrinks the operation list while preserving the failure, and saves both in `target/opfuzz/`. To replay the saved list on the spider checkout where the run wrote it, use:

```sh
target/release/opfuzz replay target/opfuzz/plain-ci-0.json
```

Use `run --plant` to simulate forgetting to increment the file counter. The control uses the same runner, checker, minimizer and replay path.

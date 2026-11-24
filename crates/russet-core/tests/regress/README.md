# Fuzz regressions

Each directory is named after a fuzz target and holds minimised inputs that once made that target panic, hang or run out of memory. `tests/regress.rs` runs every input through its target in `cargo test`; each file is named after the bug it caught.

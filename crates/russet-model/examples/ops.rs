//! Prints a generated operation sequence, one op per line, and each one's result
//! against the model: `cargo run -p russet-model --example ops -- <seed> <A|B|C|D> <length>`.

use russet_core::names::NameRule;
use russet_model::{Model, Step, ops};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, default: &str| args.get(i).cloned().unwrap_or_else(|| default.into());
    let seed = arg(0, "1").parse().unwrap_or(1);
    let step = match arg(1, "A").as_str() {
        "B" => Step::B,
        "C" => Step::C,
        "D" => Step::D,
        _ => Step::A,
    };
    let length = arg(2, "40").parse().unwrap_or(40);
    let mut model = Model::new(NameRule::CaseInsensitive, step);
    for op in ops::generate(seed, step, length) {
        let result = model.apply(&op);
        println!("{op}  -> {result:?}");
    }
}

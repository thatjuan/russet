//! `damage <image> <fault> <out>` writes a damaged copy of an image; `damage list` names
//! the faults, the invariant each breaks, and what it changes. See lib.rs.

use std::process::ExitCode;

use russet_damage::{Fault, damage};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["list"] => {
            for f in Fault::ALL {
                println!(
                    "{}\t{} {}\t{}",
                    f.name(),
                    f.invariant().id(),
                    f.invariant().name(),
                    f.describe()
                );
            }
            Ok(())
        }
        [image, fault, out] => Fault::from_name(fault)
            .ok_or_else(|| format!("no fault {fault}; `damage list` names them"))
            .and_then(|fault| {
                let bytes = std::fs::read(image).map_err(|e| format!("{image}: {e}"))?;
                let damaged = damage(&bytes, fault)?;
                std::fs::write(out, damaged).map_err(|e| format!("{out}: {e}"))
            }),
        _ => Err("usage: damage list | damage <image> <fault> <out>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("damage: {e}");
            ExitCode::FAILURE
        }
    }
}

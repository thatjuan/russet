//! The `russet` command line. Every subcommand is a stub for now.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Reads APFS volumes on Linux, read-only.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List a container's volumes and whether each can be mounted.
    Info,
    /// Mount a volume read-only.
    #[cfg(target_os = "linux")]
    Mount,
    /// Read a whole volume and compare it with a fixture manifest.
    Verify,
}

fn main() -> ExitCode {
    let name = match Cli::parse().command {
        Command::Info => "info",
        #[cfg(target_os = "linux")]
        Command::Mount => "mount",
        Command::Verify => "verify",
    };
    eprintln!("russet {name}: not implemented");
    ExitCode::FAILURE
}

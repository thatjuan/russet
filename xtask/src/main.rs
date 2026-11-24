//! Developer commands, run as `cargo xtask <command>` from anywhere in the workspace.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::{Parser, Subcommand};

/// The build box. See AGENTS.md for how it is set up.
const SPIDER: &str = "user@spider";
/// What `fuzz/run.sh` keeps under `fuzz/` between runs on spider.
const FUZZ_STATE: [&str; 4] = ["corpus", "artifacts", "coverage", "logs"];

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Check formatting, run Clippy with warnings as errors, run the tests.
    Check,
    /// Copy the working tree to spider and run a command there, e.g.
    /// `cargo xtask spider -- cargo test --workspace`.
    Spider {
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Run one fuzz target on spider for `seconds` with `fuzz/run.sh`, e.g.
    /// `cargo xtask fuzz catalog_walk 3600`.
    Fuzz { target: String, seconds: u64 },
}

fn main() -> ExitCode {
    let root = workspace_root();
    let ok = match Cli::parse().command {
        Task::Check => check(&root),
        Task::Spider { command } => spider(&root, &command),
        Task::Fuzz { target, seconds } => {
            spider(&root, &["fuzz/run.sh".into(), seconds.to_string(), target])
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn workspace_root() -> PathBuf {
    let xtask_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask_dir.parent().unwrap_or(xtask_dir).to_path_buf()
}

fn check(root: &Path) -> bool {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let steps: [&[&str]; 3] = [
        &["fmt", "--all", "--check"],
        &["clippy", "--workspace", "--all-targets", "--", "-Dwarnings"],
        &["test", "--workspace"],
    ];
    steps
        .iter()
        .all(|args| run(Command::new(&cargo).args(*args).current_dir(root)))
}

/// Mirrors the working tree to `~/build/apfs-linux/<branch>/` on spider, keeping the
/// remote `target/` and the fuzzing state (`fuzz/run.sh`), then runs `command` there
/// with `~/.cargo/bin` on `PATH`.
fn spider(root: &Path, command: &[String]) -> bool {
    let Some(branch) = current_branch(root) else {
        eprintln!("xtask: cannot read the current git branch");
        return false;
    };
    let dir = format!("build/apfs-linux/{branch}");
    let source = format!("{}/", root.display());
    let dest = format!("{SPIDER}:{dir}/");
    let words: Vec<String> = command.iter().map(|arg| quote(arg)).collect();
    let remote = format!(
        "cd {} && PATH=\"$HOME/.cargo/bin:$PATH\" {}",
        quote(&dir),
        words.join(" ")
    );

    run(Command::new("ssh").args([SPIDER, "mkdir", "-p", &quote(&dir)]))
        && run(Command::new("rsync")
            .args(["-a", "--delete", "--exclude=target/", "--exclude=.git"])
            .args(FUZZ_STATE.map(|dir| format!("--exclude=/fuzz/{dir}/")))
            .args([&source, &dest]))
        && run(Command::new("ssh").args([SPIDER, &remote]))
}

fn current_branch(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    let branch = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !branch.is_empty()).then_some(branch)
}

/// Quotes one word for the remote POSIX shell.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Runs a command with inherited stdio and reports whether it succeeded.
fn run(command: &mut Command) -> bool {
    match command.status() {
        Ok(status) => status.success(),
        Err(err) => {
            eprintln!("xtask: cannot run {:?}: {err}", command.get_program());
            false
        }
    }
}

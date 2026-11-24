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
    /// Build the static release archives into `dist/`: in a container on Linux, and
    /// from a Mac by running this on spider and copying `dist/` back.
    Release,
}

fn main() -> ExitCode {
    let root = workspace_root();
    let ok = match Cli::parse().command {
        Task::Check => check(&root),
        Task::Spider { command } => spider(&root, &command),
        Task::Fuzz { target, seconds } => {
            spider(&root, &["fuzz/run.sh".into(), seconds.to_string(), target])
        }
        Task::Release => release(&root),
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

/// Mirrors the working tree to `~/build/russet/<branch>/` on spider, keeping the
/// remote `target/` and the fuzzing state (`fuzz/run.sh`), then runs `command` there
/// with `~/.cargo/bin` on `PATH`.
fn spider(root: &Path, command: &[String]) -> bool {
    let Some(branch) = current_branch(root) else {
        eprintln!("xtask: cannot read the current git branch");
        return false;
    };
    let dir = format!("build/russet/{branch}");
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

/// The image `release/Dockerfile` builds, and the volumes that keep its build state.
const RELEASE_IMAGE: &str = "russet-release:1.98.1";
const RELEASE_VOLUMES: [&str; 2] = [
    "russet-release-target:/target",
    "russet-release-registry:/usr/local/cargo/registry",
];

/// Builds the archives with `release/build.sh` in the release image, or on a Mac asks
/// spider to and fetches the result. `SOURCE_DATE_EPOCH` defaults to the commit time.
fn release(root: &Path) -> bool {
    let epoch = std::env::var("SOURCE_DATE_EPOCH").ok().or_else(|| {
        let out = Command::new("git")
            .args(["log", "-1", "--format=%ct"])
            .current_dir(root)
            .output()
            .ok()?;
        Some(String::from_utf8(out.stdout).ok()?.trim().to_owned()).filter(|e| !e.is_empty())
    });
    let Some(epoch) = epoch else {
        eprintln!("xtask: set SOURCE_DATE_EPOCH; there is no git history to take it from");
        return false;
    };
    if !cfg!(target_os = "linux") {
        let Some(branch) = current_branch(root) else {
            return false;
        };
        let command = [
            "env",
            &format!("SOURCE_DATE_EPOCH={epoch}"),
            "cargo",
            "xtask",
            "release",
        ];
        return spider(root, &command.map(String::from))
            && run(Command::new("rsync")
                .arg("-a")
                .arg(format!("{SPIDER}:build/russet/{branch}/dist/"))
                .arg(root.join("dist/")));
    }
    let dist = root.join("dist");
    if let Err(err) = std::fs::create_dir_all(&dist) {
        eprintln!("xtask: {}: {err}", dist.display());
        return false;
    }
    let id = |flag| {
        Command::new("id")
            .arg(flag)
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map_or_else(|| "0".into(), |id| id.trim().to_owned())
    };
    let mut docker = Command::new("docker");
    docker
        .args(["run", "--rm"])
        .arg("-v")
        .arg(format!("{}:/src:ro", root.display()))
        .arg("-v")
        .arg(format!("{}:/dist", dist.display()));
    for volume in RELEASE_VOLUMES {
        docker.args(["-v", volume]);
    }
    docker
        .args(["-e", "CARGO_TARGET_DIR=/target"])
        .args(["-e", &format!("SOURCE_DATE_EPOCH={epoch}")])
        .args(["-e", &format!("HOST_UID={}", id("-u"))])
        .args(["-e", &format!("HOST_GID={}", id("-g"))])
        .args([
            RELEASE_IMAGE,
            "/src/release/build.sh",
            env!("CARGO_PKG_VERSION"),
        ]);
    run(Command::new("docker")
        .args(["build", "-q", "-t", RELEASE_IMAGE])
        .arg(root.join("release")))
        && run(&mut docker)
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

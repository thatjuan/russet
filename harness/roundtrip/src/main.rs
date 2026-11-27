//! `roundtrip`: the macOS round trip of the verification note, section 2, in a loop.
//!
//!   roundtrip run [--rounds N] [--release 27|26|15]... [--step A] [--plant]
//!   roundtrip replay <results.jsonl> <line>
//!   roundtrip expect <template manifest> <ops.jsonl>
//!
//! Each round trip copies the image the last one left (a template, first), applies a
//! seeded sequence through the `Writer` (a no-op until russet writes), runs the full
//! checker and writes the expected manifest from the model; then, in a VM, checks the
//! image with `fsck_apfs`, compares macOS's manifest with the expected one, applies a
//! seeded sequence of macOS operations, checks and walks again; and back on Linux has
//! `russet verify` compare its reading with macOS's second manifest and runs the checker.
//! Rounds run in chains of `--chain` on one image; each VM handles `--batch` round trips
//! per boot and is reverted to "clean" between batches; the releases run in parallel.
//! Every round trip is one line of `results.jsonl`, with what `replay` needs to run it
//! again. See harness/README.md.

mod chain;
mod compare;
mod vm;
mod writer;

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use russet_model::content::splitmix64;
use russet_model::ops::{NodeKind, generate_from, generate_from_macos};
use russet_model::{Model, Op, Step};
use serde_json::Value;

use chain::{Chain, Config, Plan};
use vm::Vm;
use writer::{NoopWriter, RussetWriter, Writer};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run round trips and record each verdict.
    Run {
        /// Round trips per release.
        #[arg(long, default_value_t = 200)]
        rounds: u64,
        /// macOS releases to run on, in parallel. Defaults to 27 and 26.
        #[arg(long = "release", value_parser = ["27", "26", "15"])]
        releases: Vec<String>,
        /// Where a release runs, as <release>=<target>, such as 27=host:main-mac; by
        /// default the VM russet-macos<release>.
        #[arg(long = "target", value_name = "RELEASE=TARGET")]
        targets: Vec<String>,
        /// The write-design step whose rules the Linux side follows.
        #[arg(long, default_value = "A", value_parser = ["A", "B", "C", "Overwrite", "D"])]
        step: String,
        /// Templates, taken in turn for each chain.
        /// Templates of 100 MiB or more, above the writer's free-space floor.
        #[arg(long, value_delimiter = ',', default_value = "plain-ci,plain-cs-100")]
        templates: Vec<String>,
        /// The Linux side's writer: russet's, or none, leaving macOS the only writer.
        #[arg(long, default_value = "russet", value_parser = ["russet", "noop"])]
        writer: String,
        /// Exercise F+2 main-queue release on the Linux side's images.
        #[arg(long)]
        release_session_blocks: bool,
        /// Rounds per chain, on one image.
        #[arg(long, default_value_t = 5)]
        chain: u64,
        /// Round trips per VM boot.
        #[arg(long, default_value_t = 50)]
        batch: u64,
        /// Operations the Linux writer is given per round.
        #[arg(long, default_value_t = 20)]
        linux_ops: usize,
        /// Operations macOS performs per round.
        #[arg(long, default_value_t = 20)]
        macos_ops: usize,
        /// The run's seed; by default from the clock.
        #[arg(long)]
        seed: Option<u64>,
        /// Plant a fault in one round of each release: the model told a file holds other
        /// content. That round must fail.
        #[arg(long)]
        plant: bool,
    },
    /// Print the manifest the model expects after applying ops.jsonl, one
    /// `russet_model::Op` per line, to the volume a fixture manifest describes; exits 1
    /// if the model refuses an op.
    Expect {
        template: PathBuf,
        ops: PathBuf,
        #[arg(long, default_value = "A", value_parser = ["A", "B", "C", "Overwrite", "D"])]
        step: String,
    },
    /// Print the operations a round's Linux side applies: `seed` (a result line's
    /// `linux_seed`) on the model of the image the round starts from, given as the
    /// manifest it was made from (a template's, or the last round's manifest2).
    Ops {
        manifest: PathBuf,
        seed: u64,
        #[arg(long, default_value_t = 20)]
        count: usize,
        /// The step whose rules the operations follow.
        #[arg(long, default_value = "A", value_parser = ["A", "B", "C", "Overwrite", "D"])]
        step: String,
        /// Print only operations the model accepts and macOS can apply alike, for a
        /// sequence both systems apply (harness/differential.sh): see `alike`.
        #[arg(long)]
        accepted: bool,
    },
    /// Print the main free queue of an image's newest checkpoint: its block count, then
    /// the blocks each xid freed, oldest first, or with --entries each entry as its xid,
    /// first block and length.
    Queue {
        image: PathBuf,
        #[arg(long)]
        entries: bool,
    },
    /// Run one recorded round trip again, from its chain's first round.
    Replay {
        results: PathBuf,
        /// The line of `results` to replay, from 1.
        line: usize,
    },
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_default()
}

/// Runs this process again under `harness/locked.sh`, with the locks of `targets`, unless
/// it holds them already.
fn hold_lock(root: &Path, targets: &[String]) {
    if std::env::var_os("RUSSET_HARNESS_LOCKED").is_some() {
        return;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let mut cmd = Command::new(root.join("harness/locked.sh"));
    for t in targets {
        cmd.args(["--target", t]);
    }
    let err = cmd.arg(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("roundtrip: cannot run harness/locked.sh: {err}");
    std::process::exit(2);
}

/// The targets a command uses: each release's VM, or the target `--target` names for it;
/// for a replay, the target its line records.
fn targets_of(cmd: &Cmd) -> Vec<String> {
    match cmd {
        Cmd::Run {
            releases, targets, ..
        } => {
            let releases: Vec<&str> = if releases.is_empty() {
                vec!["27", "26"]
            } else {
                releases.iter().map(String::as_str).collect()
            };
            releases
                .iter()
                .map(|r| {
                    targets
                        .iter()
                        .filter_map(|t| t.split_once('='))
                        .find(|(rel, _)| rel == r)
                        .map_or_else(|| format!("russet-macos{r}"), |(_, t)| t.to_owned())
                })
                .collect()
        }
        Cmd::Expect { .. } | Cmd::Ops { .. } | Cmd::Queue { .. } => Vec::new(),
        Cmd::Replay { results, line } => std::fs::read_to_string(results)
            .ok()
            .and_then(|text| text.lines().nth(line.saturating_sub(1)).map(str::to_owned))
            .and_then(|l| serde_json::from_str::<Value>(&l).ok())
            .and_then(|row| row["vm"].as_str().map(str::to_owned))
            .into_iter()
            .collect(),
    }
}

/// `op` as macOS can apply it too, or None. macOS's open(2) and mkdir(2) drop a new
/// object's set-user-ID and set-group-ID bits, even for root, where Linux keeps them; it
/// makes a socket only by bind(2), whose path holds 103 bytes, so `apply-ops.py`, binding
/// by name from the directory, cannot make one with a longer name; and nothing goes into
/// `.fseventsd`, which fseventsd writes. Dropping an operation before the model applies
/// it drops those that depend on it too.
fn alike(op: Op) -> Option<Op> {
    let fseventsd = |p: &str| p.starts_with(".fseventsd");
    match op {
        Op::Rename { ref from, ref to } | Op::Link { ref from, ref to }
            if fseventsd(from) || fseventsd(to) =>
        {
            None
        }
        ref op if op.path().is_some_and(fseventsd) => None,
        Op::Mknod {
            kind: NodeKind::Socket,
            ref path,
            ..
        } if path.rsplit('/').next().unwrap_or(path).len() > 103 => None,
        Op::Create { path, mode } => Some(Op::Create {
            path,
            mode: mode & !0o6000,
        }),
        Op::Mkdir { path, mode } => Some(Op::Mkdir {
            path,
            mode: mode & !0o6000,
        }),
        op => Some(op),
    }
}

fn step_of(name: &str) -> Step {
    match name {
        "B" => Step::B,
        "C" => Step::C,
        // Step D's writes to existing files, before #85's renames and links.
        "Overwrite" => Step::Overwrite,
        "D" => Step::D,
        _ => Step::A,
    }
}

/// The writer a run or a replay uses on the Linux side.
fn writer_of(cfg: &Config) -> Box<dyn Writer> {
    match cfg.writer.as_str() {
        "noop" => Box::new(NoopWriter),
        _ => Box::new(RussetWriter {
            release_session_blocks: cfg.release_session_blocks,
            step: cfg.step,
        }),
    }
}

fn config(
    root: &Path,
    step: Step,
    linux_ops: usize,
    macos_ops: usize,
    writer: &str,
    release_session_blocks: bool,
) -> Result<Config, String> {
    let russet = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("russet");
    if !russet.exists() {
        return Err(format!(
            "no {}: build it with `cargo build --release -p russet -p russet-roundtrip`",
            russet.display()
        ));
    }
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    // A copy without .git, as on spider after `cargo xtask spider`, takes the commit from
    // RUSSET_COMMIT.
    let head = git(&["rev-parse", "--short", "HEAD"]);
    let commit = if head.is_empty() {
        std::env::var("RUSSET_COMMIT").unwrap_or_else(|_| "unknown".into())
    } else if git(&["status", "--porcelain"]).is_empty() {
        head
    } else {
        format!("{head}-dirty")
    };
    Ok(Config {
        root: root.to_path_buf(),
        step,
        linux_ops,
        macos_ops,
        commit,
        russet,
        writer: writer.to_owned(),
        release_session_blocks,
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let root = root();
    // Commands that use no target (expect, ops) need no lock.
    let targets = targets_of(&cli.command);
    if targets
        .iter()
        .filter(|t| t.starts_with("russet-macos"))
        .count()
        > 2
    {
        eprintln!("roundtrip: macOS allows at most two guest VMs per run");
        return ExitCode::from(2);
    }
    if !targets.is_empty() {
        hold_lock(&root, &targets);
    }
    let result = match cli.command {
        Cmd::Run {
            rounds,
            releases,
            targets,
            step,
            templates,
            chain,
            batch,
            linux_ops,
            macos_ops,
            seed,
            plant,
            writer,
            release_session_blocks,
        } => {
            let releases = if releases.is_empty() {
                vec!["27".into(), "26".into()]
            } else {
                releases
            };
            let seed = seed.unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64)
            });
            config(
                &root,
                step_of(&step),
                linux_ops,
                macos_ops,
                &writer,
                release_session_blocks,
            )
            .and_then(|cfg| {
                let targets = targets
                    .iter()
                    .filter_map(|t| t.split_once('='))
                    .map(|(r, t)| (r.to_owned(), t.to_owned()))
                    .collect();
                let run = Run {
                    cfg,
                    seed,
                    rounds,
                    chain_len: chain.max(1),
                    batch: batch.max(1),
                    templates,
                    plant,
                    targets,
                };
                run.go(&releases)
            })
        }
        Cmd::Replay { results, line } => replay(&root, &results, line),
        Cmd::Expect {
            template,
            ops,
            step,
        } => expect(&template, &ops, step_of(&step)),
        Cmd::Queue {
            image,
            entries: listed,
        } => chain::queue_entries(&image)
            .ok_or_else(|| format!("{}: no readable free queue", image.display()))
            .map(|(blocks, entries)| {
                println!("{blocks} blocks");
                if listed {
                    for (xid, paddr, len) in entries {
                        println!("{xid} {paddr} {len}");
                    }
                    return true;
                }
                let mut by_xid = std::collections::BTreeMap::new();
                for (xid, _, len) in entries {
                    *by_xid.entry(xid).or_insert(0) += len;
                }
                for (xid, len) in by_xid {
                    println!("xid {xid}: {len}");
                }
                true
            }),
        Cmd::Ops {
            manifest,
            seed,
            count,
            step,
            accepted,
        } => std::fs::read_to_string(&manifest)
            .map_err(|e| format!("{}: {e}", manifest.display()))
            .and_then(|text| Model::from_manifest(&text, step_of(&step)).map_err(|e| e.to_string()))
            .map(|mut model| {
                let ops = if accepted {
                    generate_from_macos(&model, seed, count)
                } else {
                    generate_from(&model, seed, count)
                };
                for op in ops {
                    if !accepted {
                        println!("{}", op.to_line());
                    } else if let Some(op) = alike(op)
                        && model.apply(&op).is_ok()
                    {
                        println!("{}", op.to_line());
                    }
                }
                true
            }),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("roundtrip: {e}");
            ExitCode::from(2)
        }
    }
}

/// `roundtrip expect`: the model of `template` after `ops`, as a manifest on stdout.
fn expect(template: &Path, ops: &Path, step: Step) -> Result<bool, String> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let mut model =
        russet_model::Model::from_manifest(&read(template)?, step).map_err(|e| e.to_string())?;
    let mut ok = true;
    for line in read(ops)?.lines().filter(|l| !l.trim().is_empty()) {
        let op = russet_model::Op::parse(line).map_err(|e| format!("{line}: {e}"))?;
        if let Err(errno) = model.apply(&op) {
            eprintln!("roundtrip: the model refuses {op}: {errno:?}");
            ok = false;
        }
    }
    print!("{}", model.to_manifest());
    Ok(ok)
}

struct Run {
    cfg: Config,
    seed: u64,
    rounds: u64,
    chain_len: u64,
    batch: u64,
    templates: Vec<String>,
    plant: bool,
    /// Release to target, where one is not its VM.
    targets: Vec<(String, String)>,
}

impl Run {
    /// Runs every release in its own thread and reports whether every round passed.
    fn go(&self, releases: &[String]) -> Result<bool, String> {
        let dir = self
            .cfg
            .root
            .join(format!("target/roundtrip/{}", self.seed));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let results = dir.join("results.jsonl");
        let file = Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&results)
                .map_err(|e| e.to_string())?,
        );
        eprintln!(
            "roundtrip: seed {}, results in {}",
            self.seed,
            results.display()
        );
        let started = Instant::now();
        let outcomes: Vec<Result<(u64, u64, u64), String>> = std::thread::scope(|s| {
            let handles: Vec<_> = releases
                .iter()
                .map(|release| s.spawn(|| self.release(release, &dir, &file)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("a release thread panicked".into()))
                })
                .collect()
        });
        let hours = started.elapsed().as_secs_f64() / 3600.0;
        let mut all_passed = true;
        let mut errors = Vec::new();
        for (release, outcome) in releases.iter().zip(outcomes) {
            let (done, failed, interrupted) = match outcome {
                Ok(counts) => counts,
                Err(e) => {
                    errors.push(format!("macOS {release}: {e}"));
                    continue;
                }
            };
            all_passed &= failed == 0;
            eprintln!(
                "roundtrip: macOS {release}: {done} round trips, {failed} failed, {interrupted} interrupted and run again, {:.0} an hour",
                done as f64 / hours.max(1e-9)
            );
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(all_passed)
    }

    /// One release's round trips, in chains and batches. Returns how many ran and failed.
    fn release(
        &self,
        release: &str,
        dir: &Path,
        results: &Mutex<std::fs::File>,
    ) -> Result<(u64, u64, u64), String> {
        let target = self
            .targets
            .iter()
            .find(|(r, _)| r == release)
            .map(|(_, t)| t.as_str());
        let vm = Vm::of_release(&self.cfg.root, release, target);
        let release_seed = splitmix64(self.seed ^ release.parse::<u64>().unwrap_or(0));
        let plant_at = self
            .plant
            .then(|| splitmix64(release_seed) % self.rounds.max(1));
        let (mut done, mut failed, mut in_batch, mut chain_no) = (0u64, 0u64, 0u64, 0u64);
        let mut interruptions = 0u64;
        vm.revert()?;
        while done < self.rounds {
            let template = &self.templates[(chain_no as usize) % self.templates.len()];
            let first = done;
            // The planted round, if it falls in this chain, as a round number of the chain.
            let plant = plant_at
                .filter(|&p| p >= first && p < first + self.chain_len)
                .map(|p| p - first + 1);
            let plan = Plan {
                release: release.into(),
                template: template.clone(),
                chain: chain_no,
                seed: splitmix64(release_seed ^ chain_no),
                plant,
            };
            let mut chain = Chain::start(
                &self.cfg,
                plan,
                dir.join(format!("{release}-chain{chain_no}")),
            )?;
            let mut chain_failed = false;
            for k in 1..=self.chain_len {
                if done >= self.rounds {
                    break;
                }
                if in_batch == self.batch {
                    vm.revert()?;
                    in_batch = 0;
                }
                let mut tries = 0;
                let verdict = loop {
                    let mut verdict = chain.round(k, &vm, &mut *writer_of(&self.cfg));
                    if verdict["verdict"] != "fail" || !interrupted(&verdict, &vm) {
                        break verdict;
                    }
                    // The VM went away under the round, as when VMPal relaunches to update
                    // itself: not a result about the volume. Record it, recover the VM
                    // and run the round again from where it started, a few times at most.
                    verdict["verdict"] = Value::from("interrupted");
                    record(results, &verdict)?;
                    interruptions += 1;
                    tries += 1;
                    eprintln!(
                        "roundtrip: {release} chain {chain_no} round {k}: interrupted, recovering the VM ({tries} of {MAX_RETRIES})"
                    );
                    if tries > MAX_RETRIES {
                        return Err(format!(
                            "{}: round {k} of chain {chain_no} was interrupted {tries} times",
                            vm.name
                        ));
                    }
                    chain.restore()?;
                    vm.stop()?;
                    vm.revert()?;
                    in_batch = 0;
                };
                done += 1;
                in_batch += 1;
                let fail = verdict["verdict"] == "fail";
                record(results, &verdict)?;
                eprintln!(
                    "roundtrip: {release} chain {chain_no} round {k} ({template}): {} in {}s",
                    verdict["verdict"].as_str().unwrap_or(""),
                    verdict["seconds"]
                );
                if fail {
                    failed += 1;
                    chain_failed = true;
                    break;
                }
            }
            if !chain_failed {
                chain.clean();
            }
            chain_no += 1;
        }
        vm.stop()?;
        Ok((done, failed, interruptions))
    }
}

/// How many times one round is run again after interruptions before the run stops.
const MAX_RETRIES: u32 = 3;

/// Whether a failed round failed because its VM went away: a `vm.sh` step failed, and
/// the VM is no longer running or answering. A failure inside a healthy VM, such as
/// `fsck_apfs` rejecting the image, is a result.
fn interrupted(verdict: &Value, vm: &Vm) -> bool {
    let harness = verdict["failures"].as_array().is_some_and(|f| {
        f.iter().any(|f| {
            f.as_str()
                .is_some_and(|f| f.starts_with("vm.sh") || f.starts_with("in the VM: vm.sh"))
        })
    });
    harness && !vm.healthy()
}

fn record(results: &Mutex<std::fs::File>, verdict: &Value) -> Result<(), String> {
    let mut file = results.lock().map_err(|_| "results file lock poisoned")?;
    writeln!(file, "{verdict}").map_err(|e| e.to_string())
}

/// Runs the chain of line `line` of `results` again from its first round, with the same
/// seeds, options and planted fault, up to that round. Returns whether it passed.
fn replay(root: &Path, results: &Path, line: usize) -> Result<bool, String> {
    let text =
        std::fs::read_to_string(results).map_err(|e| format!("{}: {e}", results.display()))?;
    let row: Value = text
        .lines()
        .nth(line.saturating_sub(1))
        .ok_or_else(|| format!("{} has no line {line}", results.display()))
        .and_then(|l| serde_json::from_str(l).map_err(|e| e.to_string()))?;
    let num = |key: &str| {
        row[key]
            .as_u64()
            .ok_or_else(|| format!("line {line} has no {key}"))
    };
    let text_of = |key: &str| {
        row[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("line {line} has no {key}"))
    };
    let cfg = config(
        root,
        step_of(&text_of("step")?),
        num("linux_ops")? as usize,
        num("macos_ops")? as usize,
        // Lines recorded before russet wrote were made with no writer.
        row["writer"].as_str().unwrap_or("noop"),
        row["release_session_blocks"].as_bool().unwrap_or(false),
    )?;
    let plan = Plan {
        release: text_of("release")?,
        template: text_of("template")?,
        chain: num("chain")?,
        seed: num("chain_seed")?,
        plant: row["plant"].as_u64(),
    };
    let round = num("round")?;
    let recorded = text_of("commit")?;
    if recorded != cfg.commit {
        eprintln!(
            "roundtrip: recorded at russet {recorded}, replaying at {}",
            cfg.commit
        );
    }
    let vm = Vm::of_release(
        root,
        &plan.release,
        row["vm"].as_str().filter(|v| v.starts_with("host:")),
    );
    let dir = root.join(format!("target/roundtrip/replay-{}-{}", plan.seed, round));
    let mut chain = Chain::start(&cfg, plan, dir)?;
    vm.revert()?;
    let mut passed = true;
    for k in 1..=round {
        let verdict = chain.round(k, &vm, &mut *writer_of(&cfg));
        println!("{verdict}");
        if verdict["verdict"] == "fail" {
            passed = false;
            break;
        }
    }
    vm.stop()?;
    Ok(passed)
}

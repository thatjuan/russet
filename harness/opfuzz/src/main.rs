use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use clap::{Parser, Subcommand};
use rayon::prelude::*;
use russet_model::Op;
use russet_opfuzz::crash::{Mode, Recorded};
use russet_opfuzz::{Case, Fixture, Outcome, Suite};
use russet_write::crash::{ReleaseReport, RunReport};
use russet_write::device::{Log, Op as DeviceOp};

#[derive(Parser)]
#[command(about = "Compare APFS writer operation sequences with the russet model")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate and check deterministic sequences, minimising the first failure.
    Run {
        #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
        sequences: u64,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long, default_value_t = 24)]
        length: usize,
        #[arg(long)]
        fixture: Option<Fixture>,
        /// Cycle through the encrypted fixtures, enc-new and enc-rolled, instead of the
        /// plain ones (the step B gate).
        #[arg(long, conflicts_with = "fixture")]
        encrypted: bool,
        #[arg(long)]
        damaged: bool,
        /// Generate pre-existing unlink and rmdir operations (Step C).
        #[arg(long)]
        delete: bool,
        /// Generate overwrites and truncates of existing files and both clone layouts.
        #[arg(long, conflicts_with = "delete")]
        overwrite: bool,
        /// Generate step D's renames, links, mode, time and attribute changes of existing
        /// objects, beside data changes (#85).
        #[arg(long, conflicts_with_all = ["delete", "overwrite"])]
        metadata: bool,
        #[arg(long)]
        plant: bool,
        #[arg(long, default_value_t = default_threads())]
        threads: usize,
        #[arg(long, default_value = "target/opfuzz")]
        out: PathBuf,
    },
    /// Replay a saved case, using its operation list even if the generator has changed.
    Replay { case: PathBuf },
    /// Apply ops.jsonl, one `russet_model::Op` per line, to an image file as
    /// `russet mount --read-write` would, printing each operation's result; for
    /// replaying a round trip's Linux side (`roundtrip ops`). `--step Overwrite` adds step
    /// D's writes to existing files and `--step D` all its changes of pre-existing objects;
    /// `--passphrase-file` unlocks an encrypted volume.
    Apply {
        image: PathBuf,
        ops: PathBuf,
        #[arg(long, default_value = "C")]
        step: String,
        #[arg(long)]
        passphrase_file: Option<PathBuf>,
    },
    /// Judge every crash state of every one- and two-operation workload (#71).
    Crash {
        #[arg(long, default_value = "gpt")]
        fixture: Fixture,
        /// Add step C's deletes to the vocabulary, with its queue release (#82).
        #[arg(long)]
        delete: bool,
        /// Add step C's deletes and step D's overwrites, or on the compressed fixture its
        /// rewrites of compressed files (#87).
        #[arg(long, conflicts_with = "delete")]
        overwrite: bool,
        /// Add all of step D: also #85's renames, links, mode, time and attribute changes,
        /// ownership (#184) and special nodes (#187).
        #[arg(long, conflicts_with_all = ["delete", "overwrite"])]
        metadata: bool,
        /// Also judge this many three-operation workloads, drawn from the vocabulary.
        #[arg(long, default_value_t = 0)]
        triples: usize,
        /// The seed of the three-operation workloads.
        #[arg(long, default_value_t = 0)]
        seed: u64,
        /// Judge only the three-operation workloads, for a trial.
        #[arg(long, requires = "triples")]
        triples_only: bool,
        #[arg(long, default_value_t = default_threads())]
        threads: usize,
        /// Where each failing workload's operations and log are saved.
        #[arg(long, default_value = "target/crash")]
        out: PathBuf,
    },
    /// Write a sample of crash states for macOS, for `harness/crash-macos.sh`.
    CrashSample {
        #[arg(long, default_value = "gpt")]
        fixture: Fixture,
        /// Sample step C's workloads, deletes included.
        #[arg(long)]
        delete: bool,
        /// Sample step D's workloads, overwrites included.
        #[arg(long, conflicts_with = "delete")]
        overwrite: bool,
        /// Sample all of step D's workloads, #85's changes included.
        #[arg(long, conflicts_with_all = ["delete", "overwrite"])]
        metadata: bool,
        #[arg(long, default_value_t = 1000)]
        count: usize,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long, default_value = "target/crash-macos/sample")]
        out: PathBuf,
    },
    /// Grow plain-ci-1g's main free queue past what one checkpoint-map block lists, then
    /// judge every crash state of a create and its fsync on it (#167). With --out, also
    /// write a sample of --count of those states for macOS, as crash-sample does. With
    /// --image and --manifest, start from that raw image instead, such as a sparse file
    /// of the 2 TB container of #205, which is never written.
    CrashMap {
        #[arg(long, requires = "manifest")]
        image: Option<PathBuf>,
        #[arg(long, requires = "image")]
        manifest: Option<PathBuf>,
        #[arg(long, default_value_t = 104)]
        nodes: u64,
        #[arg(long, default_value_t = 4)]
        threads: usize,
        #[arg(long, default_value_t = 200)]
        count: usize,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Judge a workload `crash` saved, from its operations and log.
    CrashReplay { dir: PathBuf },
    /// Run crash workload `workload` through a recording on `device`, a block device
    /// holding a copy of the fixture, and print the log as JSON lines:
    /// `{"w":offset,"data":hex}` for a write, `{"f":true}` for a flush. For the
    /// dm-log-writes cross-check, `harness/crash-dmlog.sh`.
    DeviceLog {
        device: PathBuf,
        #[arg(long, default_value = "gpt")]
        fixture: Fixture,
        #[arg(long)]
        workload: usize,
    },
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let suite = Suite::default();
    match cli.command {
        Command::Crash {
            fixture,
            delete,
            overwrite,
            metadata,
            triples,
            seed,
            triples_only,
            threads,
            out,
        } => {
            let workloads = Workloads {
                pairs: !triples_only,
                mode: if metadata {
                    Mode::Metadata
                } else {
                    mode_of(delete, overwrite)
                },
                triples,
                seed,
            };
            crash_gate(&suite, fixture, workloads, threads, &out)?;
        }
        Command::DeviceLog {
            device,
            fixture,
            workload,
        } => {
            let ops = russet_opfuzz::crash::workloads(Mode::Create, false)
                .into_iter()
                .nth(workload)
                .ok_or("no such workload")?;
            eprintln!(
                "workload {workload}: {}",
                ops.iter().map(Op::to_line).collect::<Vec<_>>().join(" ")
            );
            let log = suite.crash_on(fixture, russet_core::FileDevice::open_rw(&device)?, &ops)?;
            for op in &log.ops {
                match op {
                    DeviceOp::Write { offset, data } => {
                        let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
                        println!(r#"{{"w":{offset},"data":"{hex}"}}"#);
                    }
                    DeviceOp::Flush => println!(r#"{{"f":true}}"#),
                    DeviceOp::Synced { .. } => {}
                }
            }
        }
        Command::CrashSample {
            fixture,
            delete,
            overwrite,
            metadata,
            count,
            seed,
            out,
        } => {
            let mode = if metadata {
                Mode::Metadata
            } else {
                mode_of(delete, overwrite)
            };
            println!("{}", suite.crash_sample(fixture, count, seed, mode, &out)?);
        }
        Command::CrashMap {
            image,
            manifest,
            nodes,
            threads,
            count,
            seed,
            out,
        } => {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads.max(1))
                .build()?;
            let start = Instant::now();
            let raw = image.as_deref().zip(manifest.as_deref());
            let (maps, reports) =
                pool.install(|| suite.crash_map(raw, nodes, count, seed, out.as_deref()))?;
            let mut total = Totals::default();
            total.add(&reports);
            let name = image
                .as_deref()
                .map_or("plain-ci-1g".into(), |p| p.display().to_string());
            println!(
                "{name}, main queue of {nodes} nodes or more: map blocks per commit {maps:?}; {total}; {:.0}s",
                start.elapsed().as_secs_f64()
            );
            if total.failed != 0 {
                return Err(first_failure(&reports).into());
            }
            if !maps.iter().any(|&m| m > 1) {
                return Err("no commit wrote more than one map block".into());
            }
        }
        Command::CrashReplay { dir } => {
            let file = std::fs::File::open(dir.join("recorded.json"))?;
            let saved: SavedCrash = serde_json::from_reader(file)?;
            let mut recorded = saved.recorded;
            recorded.log = Log::load(std::fs::File::open(dir.join("log.rslog"))?)?;
            let reports = suite.crash_replay(saved.fixture, &recorded)?;
            let mut total = Totals::default();
            total.add(&reports);
            println!("{total}");
            if total.failed != 0 {
                return Err(first_failure(&reports).into());
            }
        }
        Command::Apply {
            image,
            ops,
            step,
            passphrase_file,
        } => {
            let ops = std::fs::read_to_string(ops)?
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(russet_model::Op::parse)
                .collect::<Result<Vec<_>, _>>()?;
            let step = match step.as_str() {
                "C" => russet_model::Step::C,
                "Overwrite" => russet_model::Step::Overwrite,
                "D" => russet_model::Step::D,
                other => return Err(format!("unknown step {other}").into()),
            };
            let passphrase = passphrase_file
                .map(std::fs::read_to_string)
                .transpose()?
                .map(|p| p.trim_end_matches('\n').to_owned());
            let applied = russet_opfuzz::apply_to_image_for_step(
                &image,
                &ops,
                true,
                step,
                passphrase.as_deref(),
            )?;
            for (op, result) in applied {
                println!("{result:?} {op}");
            }
        }
        Command::Replay { case } => {
            let case = serde_json::from_slice(&std::fs::read(case)?)?;
            println!("{:?}", suite.run(&case)?);
        }
        Command::Run {
            sequences,
            seed,
            length,
            fixture,
            encrypted,
            damaged,
            delete,
            overwrite,
            metadata,
            plant,
            threads,
            out,
        } => {
            let cycle: &[Fixture] = if encrypted {
                &Fixture::ENCRYPTED
            } else {
                &Fixture::ALL
            };
            if threads == 0 {
                return Err("threads must be positive".into());
            }
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()?;
            let refused = AtomicU64::new(0);
            let bounded = AtomicU64::new(0);
            let completed = AtomicU64::new(0);
            let start = Instant::now();
            let failure = pool.install(|| {
                (0..sequences).into_par_iter().find_map_first(|index| {
                    let seed = seed.wrapping_add(index);
                    let fixture = fixture.unwrap_or(cycle[(seed % cycle.len() as u64) as usize]);
                    let generated = if metadata {
                        suite.generate_metadata(seed, fixture, length, damaged)
                    } else if overwrite {
                        suite.generate_overwrite(seed, fixture, length, damaged)
                    } else {
                        suite.generate(seed, fixture, length, damaged, delete)
                    };
                    let mut case = match generated {
                        Ok(case) => case,
                        Err(e) => return Some(Err(e)),
                    };
                    case.plant = plant;
                    match suite.run(&case) {
                        Ok(outcome) => {
                            match outcome {
                                Outcome::Refused => refused.fetch_add(1, Ordering::Relaxed),
                                Outcome::Bounded => bounded.fetch_add(1, Ordering::Relaxed),
                                Outcome::Passed => 0,
                            };
                            completed.fetch_add(1, Ordering::Relaxed);
                            None
                        }
                        Err(failure) => Some(Ok((case, failure))),
                    }
                })
            });
            if let Some(found) = failure {
                let (mut case, failure) = found?;
                let original = case.ops.len();
                suite.minimize(&mut case, &failure);
                std::fs::create_dir_all(&out)?;
                let path = out.join(format!("{}-{}.json", case.fixture.name(), case.seed));
                save(&case, &path)?;
                let replay = suite
                    .run(&case)
                    .expect_err("the minimised failure must replay");
                return Err(format!(
                    "{} seed {}, {original} → {} operations\n{replay}\nreplay with opfuzz replay {}",
                    case.fixture.name(), case.seed, case.ops.len(), path.display(),
                ).into());
            }
            let elapsed = start.elapsed().as_secs_f64();
            let completed = completed.into_inner();
            let refused = refused.into_inner();
            let bounded = bounded.into_inner();
            let rate = completed as f64 / elapsed;
            let per_core = rate / threads as f64;
            println!(
                "{completed} sequences, {refused} refused, {bounded} at the main queue's bound, {elapsed:.2}s, {rate:.2} sequences/s with {threads} workers ({per_core:.2}/s per worker)",
            );
        }
    }
    Ok(())
}

/// What `crash` saves of a failing workload, beside its log.
#[derive(serde::Deserialize, serde::Serialize)]
struct SavedCrash {
    fixture: Fixture,
    recorded: Recorded,
}

#[derive(Default)]
struct Totals {
    workloads: u64,
    pieces: u64,
    states: u64,
    before: u64,
    after: u64,
    both: u64,
    failed: u64,
    lost_sync: u64,
    plaintext: u64,
    failing_workloads: u64,
}

impl Totals {
    fn add(&mut self, reports: &[RunReport]) {
        self.workloads += 1;
        self.pieces += reports.len() as u64;
        let mut failed = false;
        for r in reports {
            self.states += r.total() as u64;
            self.before += r.before as u64;
            self.after += r.after as u64;
            self.both += r.both as u64;
            self.failed += r.failed as u64;
            self.lost_sync += r.lost_sync as u64;
            self.plaintext += r.plaintext as u64;
            failed |= r.failed != 0;
        }
        self.failing_workloads += u64::from(failed);
    }
}

impl std::fmt::Display for Totals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} workloads, {} commits, {} crash states: {} before, {} after, {} both, {} failed ({} lost an fsync, {} showed plaintext) in {} workloads",
            self.workloads,
            self.pieces,
            self.states,
            self.before,
            self.after,
            self.both,
            self.failed,
            self.lost_sync,
            self.plaintext,
            self.failing_workloads
        )
    }
}

fn first_failure(reports: &[RunReport]) -> String {
    reports
        .iter()
        .enumerate()
        .find_map(|(k, r)| {
            r.first_failure.as_ref().map(|f| {
                format!(
                    "commit {k}, state {}: {:?}\n{:?}",
                    f.index, f.point, f.verdict
                )
            })
        })
        .unwrap_or_default()
}

fn mode_of(delete: bool, overwrite: bool) -> Mode {
    match (delete, overwrite) {
        (_, true) => Mode::Overwrite,
        (true, false) => Mode::Delete,
        (false, false) => Mode::Create,
    }
}

/// Which workloads a crash campaign judges.
struct Workloads {
    /// Every workload of one and two operations, and `crash::open_writer`.
    pairs: bool,
    mode: Mode,
    triples: usize,
    seed: u64,
}

fn crash_gate(
    suite: &Suite,
    fixture: Fixture,
    chosen: Workloads,
    threads: usize,
    out: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .build()?;
    let compressed = matches!(fixture, Fixture::Compressed);
    let mode = chosen.mode;
    let mut workloads = if chosen.pairs {
        let mut pairs = russet_opfuzz::crash::workloads(mode, compressed);
        pairs.push(russet_opfuzz::crash::open_writer());
        pairs
    } else {
        Vec::new()
    };
    workloads.extend(russet_opfuzz::crash::triples(
        mode,
        compressed,
        chosen.triples,
        chosen.seed,
    ));
    let start = Instant::now();
    let results: Vec<_> = pool.install(|| {
        workloads
            .par_iter()
            .enumerate()
            .map(|(i, ops)| {
                let run = suite
                    .crash_with(fixture, ops, mode)
                    .and_then(|(recorded, reports)| {
                        let release = suite.crash_release(fixture, &recorded)?;
                        Ok((recorded, reports, release))
                    });
                (i, run)
            })
            .collect()
    });
    let mut total = Totals::default();
    let mut order = ReleaseReport::default();
    let mut errors = 0;
    for (i, result) in results {
        match result {
            Ok((recorded, reports, release)) => {
                total.add(&reports);
                let breach = release.breaches.first().cloned();
                order = order.combine(release);
                if reports.iter().any(|r| r.failed != 0) || breach.is_some() {
                    let dir = out.join(format!("{}-{i}", fixture.name()));
                    std::fs::create_dir_all(&dir)?;
                    recorded
                        .log
                        .save(std::fs::File::create(dir.join("log.rslog"))?)?;
                    let saved = SavedCrash { fixture, recorded };
                    let file = std::fs::File::create(dir.join("recorded.json"))?;
                    serde_json::to_writer_pretty(file, &saved)?;
                    let why = breach.unwrap_or_else(|| first_failure(&reports));
                    eprintln!(
                        "workload {i} failed, saved in {}: {}",
                        dir.display(),
                        why.lines().next().unwrap_or_default()
                    );
                }
            }
            Err(e) => {
                errors += 1;
                eprintln!("workload {i}: {e}");
            }
        }
    }
    println!(
        "{}: {total}; {errors} workloads did not run; {:.0}s",
        fixture.name(),
        start.elapsed().as_secs_f64()
    );
    println!(
        "{}: release order over {} commits: {} blocks released, {} reused, {} breaches",
        fixture.name(),
        order.commits,
        order.released,
        order.reused,
        order.breaches.len()
    );
    if total.failed != 0 || errors != 0 || !order.breaches.is_empty() {
        return Err("crash states failed".into());
    }
    Ok(())
}

fn save(case: &Case, path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    serde_json::to_writer_pretty(file, case)?;
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("opfuzz: {e}");
            ExitCode::FAILURE
        }
    }
}

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use clap::{Parser, Subcommand};
use rayon::prelude::*;
use russet_opfuzz::{Case, Fixture, Outcome, Suite};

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
        #[arg(long)]
        damaged: bool,
        #[arg(long)]
        plant: bool,
        #[arg(long, default_value_t = default_threads())]
        threads: usize,
        #[arg(long, default_value = "target/opfuzz")]
        out: PathBuf,
    },
    /// Replay a saved case, using its operation list even if the generator has changed.
    Replay { case: PathBuf },
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let suite = Suite::default();
    match cli.command {
        Command::Replay { case } => {
            let case = serde_json::from_slice(&std::fs::read(case)?)?;
            println!("{:?}", suite.run(&case)?);
        }
        Command::Run {
            sequences,
            seed,
            length,
            fixture,
            damaged,
            plant,
            threads,
            out,
        } => {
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
                    let fixture = fixture
                        .unwrap_or(Fixture::ALL[(seed % Fixture::ALL.len() as u64) as usize]);
                    let mut case = match suite.generate(seed, fixture, length, damaged) {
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

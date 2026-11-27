//! Seeded and coverage-guided operation sequences on isolated APFS fixtures.

pub mod crash;
mod image;
mod writer;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use clap::ValueEnum;
use russet_core::check;
use russet_damage::Fault;
use russet_model::content::splitmix64;
use russet_model::ops::{Operation, generate_from_subset, generate_sweep};
use russet_model::{Model, Op};
use russet_write::{commit, crash::ExpectedTree};
use serde::{Deserialize, Serialize};

use image::{Base, Disk, Template, open, show, space, volume};
use writer::Writer;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Fixture {
    PlainCi,
    PlainCs,
    Gpt,
    /// The one-key encrypted fixtures of step B, unlocked with their manifests'
    /// passphrases.
    EncNew,
    EncRolled,
    /// `plain-ci` at 1 GiB, whose main free queue may hold enough nodes for a
    /// checkpoint map of more than one block (#167).
    PlainCi1g,
    /// Files compressed with every codec, inline and in resource forks (#86).
    Compressed,
}

impl Fixture {
    /// The plain fixtures, which the seeded runner cycles through by default (step A).
    pub const ALL: [Self; 3] = [Self::PlainCi, Self::PlainCs, Self::Gpt];
    /// The encrypted fixtures (step B).
    pub const ENCRYPTED: [Self; 2] = [Self::EncNew, Self::EncRolled];
    /// How many fixtures there are, plain and encrypted.
    const COUNT: usize = 7;

    pub fn name(self) -> &'static str {
        match self {
            Self::PlainCi => "plain-ci",
            Self::PlainCs => "plain-cs",
            Self::Gpt => "gpt",
            Self::EncNew => "enc-new",
            Self::EncRolled => "enc-rolled",
            Self::PlainCi1g => "plain-ci-1g",
            Self::Compressed => "compressed",
        }
    }
}

/// How a damaged template differs from its fixture.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Damage {
    /// An image of the damaged corpus of #54, by fault name.
    Corpus(String),
    /// One bit flipped in a catalog node of the current checkpoint.
    Random,
    /// One bit flipped in any block the original allocates, most often file data,
    /// which admission cannot see. The writer then runs, and must still leave every
    /// originally allocated block as it was.
    Block,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Case {
    pub seed: u64,
    pub fixture: Fixture,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<Damage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plant: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overwrite: bool,
    /// Step D's renames, links and attribute changes of pre-existing objects (#85).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metadata: bool,
    /// Whether the mount stores the owners `chown` gives, as `--owner=disk` does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stored_owner: bool,
    pub ops: Vec<Op>,
}

impl Case {
    /// The write-design step whose rules the writer and the model follow.
    pub fn step(&self) -> russet_model::Step {
        use russet_model::Step;
        match (self.metadata, self.overwrite, self.delete) {
            (true, _, _) => Step::D,
            (_, true, _) => Step::Overwrite,
            (_, _, true) => Step::C,
            _ => Step::A,
        }
    }
}

/// What sequences are made of: every operation of the model, held-open descriptors
/// included. Hard links are refused by the mount, which the model expects of step A.
const OPERATIONS: [Operation; 20] = [
    Operation::Create,
    Operation::Mkdir,
    Operation::Symlink,
    Operation::Write,
    Operation::Truncate,
    Operation::Setxattr,
    Operation::Removexattr,
    Operation::Chmod,
    Operation::Utimens,
    Operation::Rename,
    Operation::Unlink,
    Operation::Rmdir,
    Operation::Link,
    Operation::Fsync,
    Operation::Commit,
    Operation::Remount,
    Operation::Open,
    Operation::Close,
    Operation::Chown,
    Operation::Mknod,
];
/// Mixed into a seed to draw a step D case's owner mode.
const OWNER_MODE: u64 = 0x0_77e5;
const DATA_OPERATIONS: [Operation; 5] = [
    Operation::Write,
    Operation::Truncate,
    Operation::Fsync,
    Operation::Commit,
    Operation::Remount,
];

/// Whether a delete case's seed draws the sweep workload, which deletes most of the
/// largest directory before its sequence and so empties B-tree index nodes: one seed
/// in 32.
fn is_sweep(seed: u64) -> bool {
    splitmix64(seed ^ 0x5eeb).is_multiple_of(32)
}

/// The damage of a damaged case's seed. Half flip an allocated block, the only damage
/// admission may miss, so that the writer runs. The rest cycle through the corpus and a
/// flipped catalog node, which admission must refuse.
fn damage_for(seed: u64) -> Damage {
    let pick = splitmix64(seed);
    let index = (pick >> 1) % (Fault::ALL.len() as u64 + 1);
    match Fault::ALL.get(index as usize) {
        _ if pick.is_multiple_of(2) => Damage::Block,
        Some(fault) => Damage::Corpus(fault.name().into()),
        None => Damage::Random,
    }
}

/// Fixtures are immutable and shared across workers. Only written pages are copied.
#[derive(Default)]
pub struct Suite {
    templates: [OnceLock<Result<Template, String>>; Fixture::COUNT],
    corpus: OnceLock<Result<BTreeMap<&'static str, Base>, String>>,
}

impl Suite {
    fn template(&self, fixture: Fixture) -> Result<&Template, String> {
        self.templates[fixture as usize]
            .get_or_init(|| Template::load(fixture))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Records `ops` on `fixture` for the crash gate and judges every crash state, with
    /// step C's deletes and queue release when `delete` is set.
    pub fn crash(
        &self,
        fixture: Fixture,
        ops: &[Op],
        delete: bool,
    ) -> Result<(crash::Recorded, Vec<russet_write::crash::RunReport>), String> {
        let template = self.template(fixture)?;
        let mode = if delete {
            crash::Mode::Delete
        } else {
            crash::Mode::Create
        };
        let recorded = crash::record(template, ops, mode)?;
        let reports = crash::judge(template, &recorded)?;
        Ok((recorded, reports))
    }

    /// The release order of `recorded`'s session on `fixture`, proved over its log.
    pub fn crash_release(
        &self,
        fixture: Fixture,
        recorded: &crash::Recorded,
    ) -> Result<russet_write::crash::ReleaseReport, String> {
        crash::release(self.template(fixture)?, recorded)
    }

    /// `crash` with step D's overwrites of existing files, compressed ones included.
    pub fn crash_overwrite(
        &self,
        fixture: Fixture,
        ops: &[Op],
    ) -> Result<(crash::Recorded, Vec<russet_write::crash::RunReport>), String> {
        self.crash_with(fixture, ops, crash::Mode::Overwrite)
    }

    /// `crash` under `mode`'s rules.
    pub fn crash_with(
        &self,
        fixture: Fixture,
        ops: &[Op],
        mode: crash::Mode,
    ) -> Result<(crash::Recorded, Vec<russet_write::crash::RunReport>), String> {
        let template = self.template(fixture)?;
        let recorded = crash::record(template, ops, mode)?;
        let reports = crash::judge(template, &recorded)?;
        Ok((recorded, reports))
    }

    /// Runs `ops` through the writer on `device` behind a recording, for the
    /// dm-log-writes cross-check.
    pub fn crash_on<D: russet_core::WritableDevice + 'static>(
        &self,
        fixture: Fixture,
        device: D,
        ops: &[Op],
    ) -> Result<russet_write::device::Log, String> {
        crash::record_on(self.template(fixture)?, device, ops)
    }

    /// Grows the main free queue of `plain-ci-1g`, or of `raw`'s image with its manifest,
    /// to `nodes` nodes, records a create and its fsync on it, and judges every crash
    /// state of that run. Returns the map blocks of each of its commits' checkpoints and
    /// the reports; with `out`, also writes a sample of `count` of its states for macOS
    /// there, as `crash_sample` does (#167). A raw image is a container too large for the
    /// fixtures, such as the 2 TB one of #205.
    pub fn crash_map(
        &self,
        raw: Option<(&std::path::Path, &std::path::Path)>,
        nodes: u64,
        count: usize,
        seed: u64,
        out: Option<&std::path::Path>,
    ) -> Result<(Vec<u32>, Vec<russet_write::crash::RunReport>), String> {
        let loaded;
        let base = match raw {
            Some((image, manifest)) => {
                loaded = Template::load_raw(image, manifest)?;
                &loaded
            }
            None => self.template(Fixture::PlainCi1g)?,
        };
        let template = base.with_queue(nodes)?;
        let path = "map-commit".to_owned();
        let ops = vec![
            Op::Create {
                path: path.clone(),
                mode: 0o644,
            },
            Op::Fsync { path },
        ];
        let recorded = crash::record(&template, &ops, crash::Mode::Create)?;
        let mut maps = Vec::new();
        let mut image = template.image.clone();
        for (k, &(start, _)) in recorded.pieces.iter().enumerate() {
            let end = recorded
                .pieces
                .get(k + 1)
                .map_or(recorded.log.ops.len(), |p| p.0);
            let piece = russet_write::device::Log {
                ops: recorded.log.ops.get(start..end).ok_or("piece")?.to_vec(),
            };
            image = image.after(&piece).map_err(show)?;
            let container = open(Arc::new(image.clone()))?;
            maps.push(container.superblock().xp_desc_len.get().saturating_sub(1));
        }
        let reports = crash::judge(&template, &recorded)?;
        if let Some(out) = out {
            crash::sample_of(&template, &[ops], count, seed, crash::Mode::Create, out)?;
        }
        Ok((maps, reports))
    }

    /// Writes a sample of `count` crash states for macOS to `out`; see `crash::sample`.
    pub fn crash_sample(
        &self,
        fixture: Fixture,
        count: usize,
        seed: u64,
        mode: crash::Mode,
        out: &std::path::Path,
    ) -> Result<String, String> {
        crash::sample(self.template(fixture)?, count, seed, mode, out)
    }

    /// Judges a saved recording again.
    pub fn crash_replay(
        &self,
        fixture: Fixture,
        recorded: &crash::Recorded,
    ) -> Result<Vec<russet_write::crash::RunReport>, String> {
        crash::judge(self.template(fixture)?, recorded)
    }

    pub fn generate(
        &self,
        seed: u64,
        fixture: Fixture,
        length: usize,
        damage: bool,
        delete: bool,
    ) -> Result<Case, String> {
        let (fixture, damage) = if damage {
            (Fixture::PlainCs, Some(damage_for(seed)))
        } else {
            (fixture, None)
        };
        let template = self.template(fixture)?;
        let mut model = template.model.clone();
        if delete {
            model.set_step(russet_model::Step::C);
        }
        let ops = if delete && is_sweep(seed) {
            generate_sweep(&model, seed, length, &OPERATIONS)
        } else {
            generate_from_subset(&model, seed, length, &OPERATIONS)
        };
        Ok(Case {
            seed,
            fixture,
            damage,
            plant: false,
            delete,
            overwrite: false,
            metadata: false,
            stored_owner: false,
            ops,
        })
    }

    /// Overwrite sequences on `fixture`, or with `damaged` on a damaged `plain-cs` as
    /// `generate` makes them, where no block the original allocates may change.
    pub fn generate_overwrite(
        &self,
        seed: u64,
        fixture: Fixture,
        length: usize,
        damaged: bool,
    ) -> Result<Case, String> {
        let (fixture, damage) = if damaged {
            (Fixture::PlainCs, Some(damage_for(seed)))
        } else {
            (fixture, None)
        };
        let model = self.template(fixture)?.overwrite_model()?;
        Ok(Case {
            seed,
            fixture,
            damage,
            plant: false,
            delete: false,
            overwrite: true,
            metadata: false,
            stored_owner: false,
            ops: generate_from_subset(model, seed, length, &DATA_OPERATIONS),
        })
    }

    /// A step D case: every operation, on pre-existing objects as on new ones, against
    /// the model with the fixture's captured file contents, on `fixture`, or with
    /// `damaged` on a damaged `plain-cs` as `generate_overwrite` makes them.
    pub fn generate_metadata(
        &self,
        seed: u64,
        fixture: Fixture,
        length: usize,
        damaged: bool,
    ) -> Result<Case, String> {
        let (fixture, damage) = if damaged {
            (Fixture::PlainCs, Some(damage_for(seed)))
        } else {
            (fixture, None)
        };
        let mut model = self.template(fixture)?.overwrite_model()?.clone();
        model.set_step(russet_model::Step::D);
        // Half the seeds mount as --owner=disk does, the rest with the default.
        let stored_owner = splitmix64(seed ^ OWNER_MODE).is_multiple_of(2);
        model.set_stores_owner(stored_owner);
        Ok(Case {
            seed,
            fixture,
            damage,
            plant: false,
            delete: false,
            overwrite: false,
            metadata: true,
            stored_owner,
            ops: generate_from_subset(&model, seed, length, &OPERATIONS),
        })
    }

    pub fn run(&self, case: &Case) -> Result<Outcome, Failure> {
        let template = self.template(case.fixture).map_err(Failure::input)?;
        let (base, damaged) = match &case.damage {
            Some(Damage::Corpus(fault)) => {
                if !matches!(case.fixture, Fixture::PlainCs) {
                    return Err(Failure::input("the damage corpus uses plain-cs"));
                }
                let corpus = self
                    .corpus
                    .get_or_init(|| {
                        Fault::ALL
                            .into_iter()
                            .map(|f| {
                                let image = template.corrupt(Damage::Corpus(f.name().into()), 0)?;
                                Ok((f.name(), image))
                            })
                            .collect()
                    })
                    .as_ref()
                    .map_err(Failure::input)?;
                (
                    corpus
                        .get(fault.as_str())
                        .ok_or_else(|| Failure::input("unknown damage corpus entry"))?
                        .clone(),
                    true,
                )
            }
            Some(kind @ (Damage::Random | Damage::Block)) => (
                template
                    .corrupt(kind.clone(), case.seed)
                    .map_err(Failure::input)?,
                true,
            ),
            None => (template.device.clone(), false),
        };
        let disk = Arc::new(Disk::new(base.clone(), damaged));
        let result = exercise(template, &disk, case, damaged);
        if damaged {
            template
                .check_damage(&base, &disk)
                .map_err(|e| Failure::new("allocated-block", case.ops.len(), e))?;
            if let Err(failure) = &result
                && !matches!(failure.check, "guard" | "input")
            {
                return Ok(Outcome::Refused);
            }
        }
        result.map(|bounded| {
            if bounded {
                Outcome::Bounded
            } else {
                Outcome::Passed
            }
        })
    }

    /// Drops contiguous chunks while the same failure still reproduces. Increase
    /// the granularity until removing any one operation loses that failure.
    pub fn minimize(&self, case: &mut Case, failure: &Failure) {
        let mut parts = 2;
        while !case.ops.is_empty() {
            let size = case.ops.len().div_ceil(parts);
            let mut removed = false;
            for start in (0..case.ops.len()).step_by(size) {
                let end = (start + size).min(case.ops.len());
                let saved: Vec<_> = case.ops.drain(start..end).collect();
                if self
                    .run(case)
                    .is_err_and(|other| other.same_problem(failure))
                {
                    parts = parts.saturating_sub(1).max(2);
                    removed = true;
                    break;
                }
                case.ops.splice(start..start, saved);
            }
            if !removed {
                if parts >= case.ops.len() {
                    break;
                }
                parts = (parts * 2).min(case.ops.len());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    /// Passed, with the mount dropping to read-only at the main queue's bound.
    Bounded,
    /// A damaged image the writer refused, at admission or later.
    Refused,
}

#[derive(Debug, thiserror::Error)]
#[error("operation {at} [{check}]: {detail}")]
pub struct Failure {
    pub check: &'static str,
    pub at: usize,
    pub detail: String,
}

impl Failure {
    fn new(check: &'static str, at: usize, detail: impl Into<String>) -> Self {
        Self {
            check,
            at,
            detail: detail.into(),
        }
    }

    fn input(detail: impl Into<String>) -> Self {
        Self::new("input", 0, detail)
    }

    fn same_problem(&self, other: &Self) -> bool {
        self.check == other.check && self.detail.lines().next() == other.detail.lines().next()
    }
}

fn exercise(
    template: &Template,
    disk: &Arc<Disk>,
    case: &Case,
    damaged: bool,
) -> Result<bool, Failure> {
    let mount = || {
        Writer::mount_with_options(
            disk.clone(),
            template.floor,
            template.waive_floor,
            russet_write::commit::Options {
                release_session_blocks: case.step() >= russet_model::Step::C && !damaged,
            },
            template.key(),
            case.step(),
        )
        .map(|writer| writer.storing_owners(case.stored_owner))
    };
    let mut writer = mount().map_err(|e| Failure::new("open", 0, e))?;
    let mut model = if case.step() >= russet_model::Step::Overwrite {
        template.overwrite_model().map_err(Failure::input)?.clone()
    } else {
        template.model.clone()
    };
    if case.step() >= russet_model::Step::C {
        model.set_step(case.step());
    }
    model.set_stores_owner(case.stored_owner);
    let mut reference = Reference::new(model);
    notice_read_only(&writer, &mut reference, disk, template.floor, 0, damaged)?;
    for (at, op) in case.ops.iter().enumerate() {
        if let Op::Write { len, offset, .. } = op
            && (*len > 1 << 20 || *offset > 16 << 20)
        {
            return Err(Failure::input(
                "write exceeds the harness request or offset limit",
            ));
        }
        let action = match op {
            Op::Commit | Op::Remount => Ok(()),
            _ => writer
                .apply(op, case.plant)
                .map_err(|e| Failure::new("writer", at, e))?,
        };
        assert_guard(&writer, at)?;
        let mut wrote = writer.committed_early();
        if action.is_ok() && matches!(op, Op::Commit | Op::Fsync { .. } | Op::Remount) {
            wrote |= publish(&mut writer, at)?;
        }
        if !damaged {
            // A read-only mount refuses every change with EROFS, after the kernel's
            // own checks, which may refuse it first.
            let expected = reference.apply(op);
            let refused = reference.read_only && writer::changes(op) && action == Err(libc::EROFS);
            if action != expected && !refused {
                return Err(Failure::new(
                    "errno",
                    at,
                    format!("expected {expected:?}, got {action:?}\n{op}"),
                ));
            }
            if wrote {
                verify(disk, &reference.model, template, at)?;
            }
        }
        notice_read_only(&writer, &mut reference, disk, template.floor, at, damaged)?;
        if matches!(op, Op::Remount) {
            writer.close().map_err(|e| Failure::new("close", at, e))?;
            assert_guard(&writer, at)?;
            writer = mount().map_err(|e| Failure::new("remount", at, e))?;
            reference.read_only = false;
            notice_read_only(&writer, &mut reference, disk, template.floor, at, damaged)?;
        }
    }
    let at = case.ops.len();
    if publish(&mut writer, at)? && !damaged {
        verify(disk, &reference.model, template, at)?;
    }
    writer.close().map_err(|e| Failure::new("close", at, e))?;
    assert_guard(&writer, at)?;
    drop(writer);
    if !damaged {
        verify(disk, &reference.model, template, at)?;
    }
    Ok(reference.bounded)
}

/// When the mount has just gone read-only for want of room, confirms through the
/// reader that it is near where a commit would be refused: the committed main queue
/// within two nodes of its limit, where the writer's projection stops it on every
/// fixture, or free space within 1 MiB of `floor`. Nothing answered is lost, so the
/// reference only stops changing.
fn notice_read_only(
    writer: &Writer<Disk>,
    reference: &mut Reference,
    disk: &Arc<Disk>,
    floor: u64,
    at: usize,
    damaged: bool,
) -> Result<(), Failure> {
    let Some(reason) = writer.read_only() else {
        return Ok(());
    };
    if reference.read_only {
        return Ok(());
    }
    if !damaged {
        let room = space(disk).map_err(|e| Failure::new("read", at, e))?;
        let queue_full = room.queue_nodes + 2 >= u64::from(room.queue_limit);
        let floor_near = room.free_blocks < floor + (1 << 20) / room.block_size;
        if !queue_full && !floor_near {
            return Err(Failure::new(
                "read-only",
                at,
                format!("the mount went read-only early: {room:?}\n{reason}"),
            ));
        }
    }
    reference.read_only = true;
    reference.bounded = true;
    Ok(())
}

fn publish(writer: &mut Writer<Disk>, at: usize) -> Result<bool, Failure> {
    let result = writer.commit();
    assert_guard(writer, at)?;
    result.map_err(|e| {
        let detail = match e {
            commit::Error::Check(report) => report.findings.first().map_or_else(
                || format!("{report:?}"),
                |finding| {
                    format!(
                        "{}: {}\n{report:?}",
                        finding.invariant.name(),
                        finding.message
                    )
                },
            ),
            e => show(e),
        };
        Failure::new("commit", at, detail)
    })
}

fn assert_guard(writer: &Writer<Disk>, at: usize) -> Result<(), Failure> {
    if writer.refusals() != 0 {
        return Err(Failure::new(
            "guard",
            at,
            "the writer attempted a write to a forbidden block",
        ));
    }
    Ok(())
}

fn verify(disk: &Arc<Disk>, model: &Model, template: &Template, at: usize) -> Result<(), Failure> {
    let container = open(disk.clone()).map_err(|e| Failure::new("open", at, e))?;
    let report = check::full(&container, &template.keys());
    if !report.is_clean() || !report.notes.is_empty() {
        return Err(Failure::new("full-check", at, format!("{report:?}")));
    }
    let volume = volume(container, template.key()).map_err(|e| Failure::new("read", at, e))?;
    ExpectedTree::new(model)
        .check(&volume)
        .map_err(|e| Failure::new("model", at, e))
}

/// The model, and whether the mount is read-only, which it cannot express.
struct Reference {
    model: Model,
    read_only: bool,
    /// Whether the mount has gone read-only at least once.
    bounded: bool,
}

impl Reference {
    fn new(model: Model) -> Self {
        Self {
            model,
            read_only: false,
            bounded: false,
        }
    }

    /// The model's answer. A read-only mount changes nothing, so the model takes only
    /// what changes nothing on the volume.
    fn apply(&mut self, op: &Op) -> Result<(), i32> {
        if self.read_only && writer::changes(op) {
            let mut scratch = self.model.clone();
            return scratch.apply(op).map_err(|e| e.code());
        }
        self.model.apply(op).map_err(|e| e.code())
    }
}

/// Each operation `apply_to_image` applied, with the errno it answered.
pub type Applied = Vec<(Op, Result<(), i32>)>;

/// Applies `ops` to the image file at `image` as `russet mount --read-write` would, with
/// the production free-space floor, and closes the image cleanly; for the macOS round
/// trip (harness/roundtrip). `Commit`, `Fsync` and `Remount` commit as the mount does.
/// It returns each operation it applied with its errno, and stops before the first
/// operation after the mount goes read-only for want of room, so that a model applying
/// the same operations stays in step. A volume eligibility refuses for anything but
/// room is an error.
pub fn apply_to_image(image: &std::path::Path, ops: &[Op]) -> Result<Applied, String> {
    apply_to_image_for_step(image, ops, true, russet_model::Step::C, None)
}

/// Like `apply_to_image`, with the selected step, session-allocated main-queue
/// release policy, and the passphrase that unlocks an encrypted volume.
pub fn apply_to_image_for_step(
    image: &std::path::Path,
    ops: &[Op],
    release_session_blocks: bool,
    step: russet_model::Step,
    passphrase: Option<&str>,
) -> Result<Applied, String> {
    if !image.metadata().map_err(show)?.is_file() {
        return Err("the round trip requires an image file".into());
    }
    let device = Arc::new(russet_core::FileDevice::open_rw(image).map_err(show)?);
    let container = open(device.clone())?;
    let floor = russet_write::alloc::free_space_floor(&container);
    let key = match passphrase {
        Some(passphrase) => {
            let (_, sb) = container
                .volume_superblocks()
                .map_err(show)?
                .into_iter()
                .next()
                .ok_or("no volume")?;
            Some(russet_core::unlock(&container, &sb, passphrase.as_bytes(), None).map_err(show)?)
        }
        None => None,
    };
    drop(container);
    let copy = |k: &russet_core::VolumeKey| russet_core::VolumeKey::from_bytes(*k.bytes());
    let options = russet_write::commit::Options {
        release_session_blocks,
    };
    let mount = || {
        Writer::mount_with_options(
            device.clone(),
            floor,
            false,
            options,
            key.as_ref().map(copy),
            step,
        )
    };
    let mut writer = mount()?;
    let mut applied = Vec::new();
    for op in ops {
        if writer.read_only().is_some() {
            break;
        }
        let at = |e: String| format!("operation {} ({op}): {e}", applied.len());
        let result = match op {
            Op::Commit | Op::Remount => Ok(()),
            _ => writer.apply(op, false).map_err(at)?,
        };
        if result.is_ok() && matches!(op, Op::Commit | Op::Fsync { .. } | Op::Remount) {
            writer.commit().map_err(show).map_err(at)?;
        }
        if matches!(op, Op::Remount) {
            writer.close().map_err(at)?;
            writer = mount().map_err(at)?;
        }
        applied.push((op.clone(), result));
    }
    writer.commit().map_err(show)?;
    writer.close()?;
    Ok(applied)
}

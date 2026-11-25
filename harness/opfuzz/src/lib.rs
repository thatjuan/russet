//! Seeded and coverage-guided operation sequences on isolated APFS fixtures.

mod image;
mod writer;

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use clap::ValueEnum;
use russet_core::check;
use russet_damage::Fault;
use russet_model::content::splitmix64;
use russet_model::ops::{Operation, generate_from_subset};
use russet_model::{Model, NodeId, Op};
use russet_write::{commit, crash::ExpectedTree};
use serde::{Deserialize, Serialize};

use image::{Base, Disk, Template, main_queue, open, show, volume};
use writer::Writer;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Fixture {
    PlainCi,
    PlainCs,
    Gpt,
}

impl Fixture {
    pub const ALL: [Self; 3] = [Self::PlainCi, Self::PlainCs, Self::Gpt];

    pub fn name(self) -> &'static str {
        match self {
            Self::PlainCi => "plain-ci",
            Self::PlainCs => "plain-cs",
            Self::Gpt => "gpt",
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
    pub ops: Vec<Op>,
}

/// What sequences are made of. The operations of #69 join this list, and
/// `Writer::stage`, when the writer has them.
const OPERATIONS: [Operation; 7] = [
    Operation::Create,
    Operation::Mkdir,
    Operation::Symlink,
    Operation::Write,
    Operation::Fsync,
    Operation::Commit,
    Operation::Remount,
];

/// Fixtures are immutable and shared across workers. Only written pages are copied.
#[derive(Default)]
pub struct Suite {
    templates: [OnceLock<Result<Template, String>>; Fixture::ALL.len()],
    corpus: OnceLock<Result<BTreeMap<&'static str, Base>, String>>,
}

impl Suite {
    fn template(&self, fixture: Fixture) -> Result<&Template, String> {
        self.templates[fixture as usize]
            .get_or_init(|| Template::load(fixture))
            .as_ref()
            .map_err(Clone::clone)
    }

    pub fn generate(
        &self,
        seed: u64,
        fixture: Fixture,
        length: usize,
        damage: bool,
    ) -> Result<Case, String> {
        let (fixture, damage) = if damage {
            // Half flip an allocated block, the only damage admission may miss, so
            // that the writer runs. The rest cycle through the corpus and a flipped
            // catalog node, which admission must refuse.
            let pick = splitmix64(seed);
            let index = (pick >> 1) % (Fault::ALL.len() as u64 + 1);
            let kind = match Fault::ALL.get(index as usize) {
                _ if pick.is_multiple_of(2) => Damage::Block,
                Some(fault) => Damage::Corpus(fault.name().into()),
                None => Damage::Random,
            };
            (Fixture::PlainCs, Some(kind))
        } else {
            (fixture, None)
        };
        let template = self.template(fixture)?;
        let ops = generate_from_subset(&template.model, seed, length, &OPERATIONS);
        Ok(Case {
            seed,
            fixture,
            damage,
            plant: false,
            ops,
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
    let mount = || Writer::mount(disk.clone(), template.floor, template.waive_floor);
    let mut writer = mount().map_err(|e| Failure::new("open", 0, e))?;
    let mut reference = Reference::new(
        template.model.clone(),
        u64::from(writer.container().block_size()),
    );
    notice_bound(&writer, &mut reference, disk, 0, damaged)?;
    for (at, op) in case.ops.iter().enumerate() {
        if let Op::Write { len, offset, .. } = op
            && (*len > 1 << 20 || *offset > 16 << 20)
        {
            return Err(Failure::input(
                "write exceeds the harness request or offset limit",
            ));
        }
        let mut action = match op {
            Op::Commit | Op::Remount => Ok(()),
            _ => writer.apply(op, case.plant),
        };
        assert_guard(&writer, at)?;
        notice_bound(&writer, &mut reference, disk, at, damaged)?;
        let published = action.is_ok() && matches!(op, Op::Commit | Op::Fsync { .. } | Op::Remount);
        let mut wrote = false;
        if published {
            wrote = publish(&mut writer, at)?;
            notice_bound(&writer, &mut reference, disk, at, damaged)?;
            // An fsync whose commit met the bound did not make its file durable.
            if writer.bound().is_some() && matches!(op, Op::Fsync { .. }) {
                action = Err(libc::EROFS);
            }
        }
        if !damaged {
            let expected = reference.apply(op);
            if action != expected {
                return Err(Failure::new(
                    "errno",
                    at,
                    format!("expected {expected:?}, got {action:?}\n{op}"),
                ));
            }
        }
        if published && writer.bound().is_none() {
            reference.publish();
        }
        if wrote && !damaged {
            verify(disk, &reference.model, at)?;
        }
        if matches!(op, Op::Remount) {
            writer
                .close()
                .map_err(|e| Failure::new("close", at, show(e)))?;
            assert_guard(&writer, at)?;
            writer = mount().map_err(|e| Failure::new("remount", at, e))?;
            notice_bound(&writer, &mut reference, disk, at, damaged)?;
        }
    }
    let at = case.ops.len();
    let wrote = publish(&mut writer, at)?;
    notice_bound(&writer, &mut reference, disk, at, damaged)?;
    if wrote && !damaged {
        verify(disk, &reference.model, at)?;
    }
    writer
        .close()
        .map_err(|e| Failure::new("close", at, show(e)))?;
    assert_guard(&writer, at)?;
    drop(writer);
    if !damaged {
        verify(disk, &reference.model, at)?;
    }
    Ok(reference.bounded)
}

/// When the writer has just dropped the mount to read-only at the main queue's
/// bound, confirms through the reader that the committed queue is that close to its
/// limit, then drops the reference to its last published state.
fn notice_bound(
    writer: &Writer,
    reference: &mut Reference,
    disk: &Arc<Disk>,
    at: usize,
    damaged: bool,
) -> Result<(), Failure> {
    let Some(reason) = writer.bound() else {
        return Ok(());
    };
    if reference.read_only {
        return Ok(());
    }
    if !damaged {
        let (nodes, limit) = main_queue(disk).map_err(|e| Failure::new("read", at, e))?;
        // A queue within one node of its limit refuses further commits. One
        // transaction of a sequence adds at most one node to the committed queue.
        if limit == 0 || nodes + 2 < u64::from(limit) {
            return Err(Failure::new(
                "bound",
                at,
                format!(
                    "the writer stopped at the main queue's bound with {nodes} of {limit} nodes committed\n{reason}"
                ),
            ));
        }
    }
    reference.drop_to_read_only();
    reference.bounded = true;
    Ok(())
}

fn publish(writer: &mut Writer, at: usize) -> Result<bool, Failure> {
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

fn assert_guard(writer: &Writer, at: usize) -> Result<(), Failure> {
    if writer.refusals() != 0 {
        return Err(Failure::new(
            "guard",
            at,
            "the writer attempted a write to a forbidden block",
        ));
    }
    Ok(())
}

fn verify(disk: &Arc<Disk>, model: &Model, at: usize) -> Result<(), Failure> {
    let container = open(disk.clone()).map_err(|e| Failure::new("open", at, e))?;
    let report = check::full(&container, &[]);
    if !report.is_clean() || !report.notes.is_empty() {
        return Err(Failure::new("full-check", at, format!("{report:?}")));
    }
    let volume = volume(container).map_err(|e| Failure::new("read", at, e))?;
    ExpectedTree::new(model)
        .check(&volume)
        .map_err(|e| Failure::new("model", at, e))
}

/// The model, and what it cannot express on its own: which blocks a session may
/// overwrite and whether the mount has dropped to read-only.
///
/// Before #69 the writer permits overwriting pending blocks only. Track the
/// published block coverage independently of the writer, including holes. Once #69
/// lands, `published` and the `EPERM` rule go, and the model alone decides.
struct Reference {
    model: Model,
    /// The model as of the last published checkpoint, which a read-only drop restores.
    committed: Model,
    read_only: bool,
    /// Whether the mount has dropped to read-only at least once.
    bounded: bool,
    block_size: u64,
    pending: Vec<(NodeId, Range<u64>)>,
    published: BTreeMap<NodeId, Vec<Range<u64>>>,
}

impl Reference {
    fn new(model: Model, block_size: u64) -> Self {
        Self {
            committed: model.clone(),
            model,
            read_only: false,
            bounded: false,
            block_size,
            pending: Vec::new(),
            published: BTreeMap::new(),
        }
    }

    fn apply(&mut self, op: &Op) -> Result<(), i32> {
        if self.read_only {
            return match op {
                Op::Commit => Ok(()),
                Op::Remount => {
                    self.read_only = false;
                    self.model.apply(op).map_err(|e| e.code())
                }
                _ => Err(libc::EROFS),
            };
        }
        let written = match op {
            Op::Write {
                path, offset, len, ..
            } if *len != 0 => self.model.resolve(path).ok().map(|node| {
                (
                    node,
                    offset / self.block_size..(offset + len).div_ceil(self.block_size),
                )
            }),
            _ => None,
        };
        if let Some((node, range)) = &written
            && self.published.get(node).is_some_and(|ranges| {
                ranges
                    .iter()
                    .any(|old| old.start < range.end && range.start < old.end)
            })
        {
            return Err(libc::EPERM);
        }
        self.model.apply(op).map_err(|e| e.code())?;
        self.pending.extend(written);
        Ok(())
    }

    fn publish(&mut self) {
        for (node, range) in self.pending.drain(..) {
            self.published.entry(node).or_default().push(range);
        }
        self.committed.clone_from(&self.model);
    }

    /// The mount stopped at the main queue's bound: what was not published is lost.
    fn drop_to_read_only(&mut self) {
        self.model.clone_from(&self.committed);
        self.pending.clear();
        self.read_only = true;
    }
}

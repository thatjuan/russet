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

use image::{Base, Disk, Template, open, show, volume};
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

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Damage {
    Corpus(String),
    Random,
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
            let index = splitmix64(seed) % (Fault::ALL.len() as u64 + 1);
            let kind = Fault::ALL
                .get(index as usize)
                .map_or(Damage::Random, |fault| Damage::Corpus(fault.name().into()));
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
            Some(Damage::Random) => (
                template
                    .corrupt(Damage::Random, case.seed)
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
        result.map(|()| Outcome::Passed)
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
) -> Result<(), Failure> {
    let mut writer =
        Writer::new(disk.clone(), template.floor).map_err(|e| Failure::new("open", 0, show(e)))?;
    let mut reference = Reference::new(
        template.model.clone(),
        u64::from(writer.container().block_size()),
    );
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
            _ => writer.apply(op, case.plant),
        };
        assert_guard(&writer, at)?;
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
        if action.is_ok() && matches!(op, Op::Commit | Op::Fsync { .. } | Op::Remount) {
            let wrote = publish(&mut writer, at)?;
            reference.publish();
            if wrote && !damaged {
                verify(disk, &reference.model, at)?;
            }
        }
        if matches!(op, Op::Remount) {
            writer
                .close()
                .map_err(|e| Failure::new("close", at, show(e)))?;
            assert_guard(&writer, at)?;
            writer = Writer::new(disk.clone(), template.floor)
                .map_err(|e| Failure::new("remount", at, show(e)))?;
        }
    }
    let at = case.ops.len();
    if publish(&mut writer, at)? && !damaged {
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

/// Before #69 the writer permits overwriting pending blocks only. Track the
/// published block coverage independently of the writer, including holes.
struct Reference {
    model: Model,
    block_size: u64,
    pending: Vec<(NodeId, Range<u64>)>,
    published: BTreeMap<NodeId, Vec<Range<u64>>>,
}

impl Reference {
    fn new(model: Model, block_size: u64) -> Self {
        Self {
            model,
            block_size,
            pending: Vec::new(),
            published: BTreeMap::new(),
        }
    }

    fn apply(&mut self, op: &Op) -> Result<(), i32> {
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
    }
}

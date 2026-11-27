//! Test support for replaying a candidate commit under different persistence outcomes.

mod image;
mod judge;
mod release;
mod runner;
mod states;

pub use image::{Image, Overlay};
pub use judge::{ExpectedTree, Judge, Verdict, judge};
pub use release::{ReleaseReport, release_order};
pub use runner::{Failure, RunReport, judge_log, judge_log_forbidding, run};
pub use states::{CrashPoint, CrashState, Persistence, states};

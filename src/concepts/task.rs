//! A scheduled task: its attributes, and the Task and TaskVersion concepts.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};
use std::path::Path as FsPath;

use crate::error::Result;
use crate::runner::parse_duration;

/// The runner that executes this task
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Runner(pub Entity);

/// Interval, e.g. 30m, 1d
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Every(pub String);

/// What the agent is asked to do
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Prompt(pub String);

/// A query (Dialog notation, JSON) whose result changes wake the task
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct When(pub String);

/// Working directory, relative to the vault folder
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Cwd(pub String);

/// A scheduled agent. Fires every interval, or when its `when` query's results change.
#[derive(Concept, Clone, Debug)]
pub struct Task {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub runner: Runner,
    pub every: Every,
    pub prompt: Prompt,
    pub when: Option<When>,
    pub cwd: Option<Cwd>,
}

/// A task frozen by a deploy. Its id is the hash of its facts; it never changes. It has no path: it is not a task.
#[derive(Concept, Clone, Debug)]
pub struct TaskVersion {
    pub this: Entity,
    pub source: version::Source,
    pub runner: Runner,
    pub every: Every,
    pub prompt: Prompt,
    pub when: Option<When>,
    pub cwd: Option<Cwd>,
}

/// What a task's type can't say: `every` is a duration. `check` runs when
/// a task is loaded, so a task that reaches the scheduler parses.
impl Task {
    pub fn every_secs(&self) -> Result<u64> {
        parse_duration(&self.every.0)
    }

    pub fn check(&self) -> Result<()> {
        self.every_secs().map(|_| ())
    }

    /// Where its receipts go: `runs/<path without extension>/`.
    pub fn runs_prefix(&self) -> String {
        let stem = FsPath::new(&self.path.0).with_extension("");
        format!("runs/{}/", stem.to_string_lossy())
    }
}

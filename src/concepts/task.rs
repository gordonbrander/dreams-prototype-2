//! A scheduled task: its attributes, and the Task and TaskVersion concepts.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};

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

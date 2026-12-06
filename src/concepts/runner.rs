//! A runner: its attributes, and the Runner and RunnerVersion concepts.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};

/// The argv, as a JSON array of strings
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.runner")]
pub struct Command(pub String);

/// Longest run, e.g. 10m
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.runner")]
pub struct Timeout(pub String);

/// A command that runs an agent. The prompt arrives on stdin; the last message is read from stdout.
#[derive(Concept, Clone, Debug)]
pub struct Runner {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub command: Command,
    pub timeout: Option<Timeout>,
}

/// A runner frozen by a deploy. Its id is the hash of its facts; it never changes. It has no path: it is not a runner.
#[derive(Concept, Clone, Debug)]
pub struct RunnerVersion {
    pub this: Entity,
    pub source: version::Source,
    pub command: Command,
    pub timeout: Option<Timeout>,
}

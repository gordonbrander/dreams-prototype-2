//! A run receipt: its attributes, and the Run concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The task that fired
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Task(pub Entity);

/// The task version that ran
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Version(pub Entity);

/// The session DID that ran it
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Peer(pub String);

/// Unix ms
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Started(pub u64);

/// Unix ms
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Finished(pub u64);

/// The agent's exit code
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct ExitCode(pub i64);

/// Why the run failed
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.run")]
pub struct Error(pub String);

/// The receipt of one firing of a task. The agent's last message is the note's content.
#[derive(Concept, Clone, Debug)]
pub struct Run {
    pub this: Entity,
    pub path: note::Path,
    pub task: Task,
    pub version: Option<Version>,
    pub peer: Peer,
    pub started: Started,
    pub finished: Finished,
    pub exit_code: Option<ExitCode>,
    pub error: Option<Error>,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub tag: Option<note::Tag>,
    pub protected: Option<note::Protected>,
}

//! A daily note: its attributes, and the Daily concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The day a daily note is for: its path, YYYY-MM-DD.md. Derived from the path by a seeded rule; never written.
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.daily")]
pub struct Date(pub String);

/// What the user means to focus on that day
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.daily")]
pub struct Intention(pub String);

/// One note per day, at YYYY-MM-DD.md: a journal and log for that day, with the day's intention.
#[derive(Concept, Clone, Debug)]
pub struct Daily {
    pub this: Entity,
    pub path: note::Path,
    pub date: Date,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub tag: Option<note::Tag>,
    pub intention: Option<Intention>,
}

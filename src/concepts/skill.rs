//! A skill: its attributes, and the Skill concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// Lowercase letters, digits and -
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.skill")]
pub struct Name(pub String);

/// What it does and when to use it
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.skill")]
pub struct Description(pub String);

/// Instructions an agent loads on demand, served as skill://<name>/SKILL.md. The body is the note's content.
#[derive(Concept, Clone, Debug)]
pub struct Skill {
    pub this: Entity,
    pub path: note::Path,
    pub name: Name,
    pub description: Description,
    pub content: Option<note::Content>,
    pub updated: Option<note::Updated>,
}

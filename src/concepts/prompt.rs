//! A prompt: its attributes, and the Prompt concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// Lowercase letters, digits and -
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.prompt")]
pub struct Name(pub String);

/// What it does
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.prompt")]
pub struct Description(pub String);

/// A command the user runs, served as an MCP prompt. The body is the note's content.
#[derive(Concept, Clone, Debug)]
pub struct Prompt {
    pub this: Entity,
    pub path: note::Path,
    pub name: Name,
    pub description: Description,
    pub content: note::Content,
    pub updated: Option<note::Updated>,
    pub title: Option<note::Title>,
    pub tag: Option<note::Tag>,
}

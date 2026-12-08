//! A content pack: its attributes, and the Pack concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// Lowercase letters, digits and -; the pack's notes live under packs/<name>/
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.pack")]
pub struct Name(pub String);

/// Session DIDs that installed the pack, one per device. A pack note last written by one of them is unedited
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.pack")]
#[pick(all)]
pub struct Session(pub String);

/// The packs this entity was installed from
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.pack")]
#[pick(all)]
pub struct Pack(pub Entity);

/// A content pack's manifest: what installed the notes, concepts and rules linked to it by dreams.pack/pack. The body is its README.
#[derive(Concept, Clone, Debug)]
pub struct Manifest {
    pub this: Entity,
    pub path: note::Path,
    pub name: Name,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
}

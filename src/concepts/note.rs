//! Every note's attributes, and the Note concept.

use dialog_query::{Attribute, Concept, Entity};

/// Where the note lives, e.g. notes/sleep.md. A name, not an identity.
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
pub struct Path(pub String);

/// Title
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
pub struct Title(pub String);

/// Markdown body
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
pub struct Content(pub String);

/// Tags, one fact per tag
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(all)]
pub struct Tag(pub String);

/// Notes this note links to, from its content
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(all)]
pub struct Link(pub Entity);

/// Link targets in the content that match no note yet
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(all)]
pub struct Dangling(pub String);

/// Links into other vaults, as dreams:// URIs
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(all)]
pub struct Xlink(pub String);

/// Unix ms of the first write
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(min)]
pub struct Created(pub u64);

/// Unix ms of the latest write through dreams
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
#[pick(max)]
pub struct Updated(pub u64);

/// Session DID of the latest writer
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
pub struct By(pub String);

/// Read-only over MCP
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.note")]
pub struct Protected(pub bool);

/// A note: any entity with a path. The Markdown view of an entity.
#[derive(Concept, Clone, Debug)]
pub struct Note {
    pub this: Entity,
    pub path: Path,
    pub title: Option<Title>,
    pub content: Option<Content>,
    pub tag: Option<Tag>,
    pub link: Option<Link>,
    pub dangling: Option<Dangling>,
    pub xlink: Option<Xlink>,
    pub created: Option<Created>,
    pub updated: Option<Updated>,
    pub by: Option<By>,
    pub protected: Option<Protected>,
}

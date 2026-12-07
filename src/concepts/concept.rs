//! The concept registry's attributes. Dialog names a concept by the hash of
//! its attributes (`concept:<hash>`) and keeps no registry; dreams gives
//! concepts names by stating facts about that entity.

use dialog_query::{Attribute, Concept, Entity};

/// A name agents use for this concept, e.g. recipe. One shape may have several.
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.concept")]
#[pick(all)]
pub struct Name(pub String);

/// The concept in Dialog's formal notation, as JSON: description and with
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.concept")]
pub struct Source(pub String);

/// A named concept in the registry. Its entity is the concept's own identity, concept:<hash>.
#[derive(Concept, Clone, Debug)]
pub struct Definition {
    pub this: Entity,
    pub name: Name,
    pub source: Source,
}

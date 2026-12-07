//! Attributes of any entity, whatever concepts it matches.

use dialog_query::Attribute;

/// The concept this entity was last written through, by name: how export and
/// `note get` show it. A default view, not a type: the entity is an instance
/// of every concept it matches. A write through any other concept sets it;
/// writes through `note` leave it.
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.entity")]
pub struct Concept(pub String);

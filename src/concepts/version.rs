//! A deploy version's attribute, what it froze, and how its id is made.

use dialog_artifacts::Value;
use dialog_query::{Attribute, Entity};
use dialog_repository::schema::EntityExt as _;

use crate::value::to_json;

/// The task or runner this is a frozen copy of
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.version")]
pub struct Source(pub Entity);

/// A version's id: the hash of every one of its facts, `(relation, value)`.
pub fn id(facts: &[(String, Value)]) -> Entity {
    let mut pairs: Vec<(&str, String)> = facts.iter().map(|(the, is)| (the.as_str(), to_json(is).to_string())).collect();
    pairs.sort();
    Entity::of(&("dreams.version", pairs))
}

/// A fact to hash: a relation, as `Attribute::the()` gives it, and `is`.
pub fn fact(the: impl std::fmt::Display, is: Value) -> (String, Value) {
    (the.to_string(), is)
}

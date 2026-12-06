//! Skills (SPEC §11): notes with `dreams.skill/name`, served to MCP hosts
//! through the Skills Extension (`io.modelcontextprotocol/skills`). Each
//! skill is one file, `skill://<name>/SKILL.md`: `name` and `description`
//! frontmatter, then the note's content. When two notes share a name, the
//! most recently updated one wins.

use std::collections::HashSet;

use dialog_query::Query;

use crate::error::Result;
use crate::vault::Vault;

/// The MCP extension identifier.
pub const EXTENSION_ID: &str = "io.modelcontextprotocol/skills";

pub use crate::concepts::Skill;

/// Members of a named kind, newest first, one per name. A pick elects
/// among one entity's values; two notes that share a name are two
/// entities, and a name must serve one thing, so the newest wins.
pub fn newest_per_name<T>(mut items: Vec<T>, name: fn(&T) -> &str, updated: fn(&T) -> Option<u64>) -> Vec<T> {
    items.sort_by_key(|t| std::cmp::Reverse(updated(t)));
    let mut seen = HashSet::new();
    items.into_iter().filter(|t| seen.insert(name(t).to_string())).collect()
}

/// Every member of the Skill concept, one per name.
pub async fn list(vault: &Vault) -> Result<Vec<Skill>> {
    let skills = vault.members(Query::<Skill>::default()).await?;
    Ok(newest_per_name(skills, |s| &s.name.0, |s| s.updated.as_ref().map(|u| u.0)))
}

/// The skill whose SKILL.md is at `uri`.
pub async fn find(vault: &Vault, uri: &str) -> Result<Option<Skill>> {
    Ok(list(vault).await?.into_iter().find(|s| s.uri() == uri))
}

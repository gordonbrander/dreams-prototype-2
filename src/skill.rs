//! Skills (SPEC §11): notes with `dreams.skill/name`, served to MCP hosts
//! through the Skills Extension (`io.modelcontextprotocol/skills`). Each
//! skill is one file, `skill://<name>/SKILL.md`: `name` and `description`
//! frontmatter, then the note's content. When two notes share a name, the
//! most recently updated one wins.

use std::collections::HashSet;

use dialog_query::Query;
use serde_json::{Value, json};
use serde_yaml_ng::{Mapping, Value as Yaml};

use crate::error::Result;
use crate::hash::sha256_hex;
use crate::vault::Vault;

/// The MCP extension identifier.
pub const EXTENSION_ID: &str = "io.modelcontextprotocol/skills";

pub use crate::concepts::Skill;

impl Skill {
    /// `skill://<name>/SKILL.md`
    pub fn uri(&self) -> String {
        format!("skill://{}/SKILL.md", self.name.0)
    }

    /// The rendered SKILL.md: frontmatter, then the note's content.
    pub fn text(&self) -> String {
        let mut fm = Mapping::new();
        fm.insert(Yaml::String("name".into()), Yaml::String(self.name.0.clone()));
        fm.insert(Yaml::String("description".into()), Yaml::String(self.description.0.clone()));
        let yaml = serde_yaml_ng::to_string(&fm).expect("a mapping serializes");
        format!("---\n{yaml}---\n{}", self.content.as_ref().map_or("", |c| c.0.as_str()))
    }

    /// The extension's Skill object: its SKILL.md as the one resource.
    pub fn entry(&self) -> Value {
        let (uri, text) = (self.uri(), self.text());
        let digest = sha256_hex(text.as_bytes());
        json!({
            "uri": uri,
            "frontmatter": {"name": self.name.0, "description": self.description.0},
            "resources": [{"uri": uri, "digest": format!("sha256:{digest}"), "size": text.len()}],
        })
    }
}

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

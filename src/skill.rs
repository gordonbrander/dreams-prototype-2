//! Skills (SPEC §11): notes with `dreams.skill/name`, served to MCP hosts
//! through the Skills Extension (`io.modelcontextprotocol/skills`). Each
//! skill is one file, `skill://<name>/SKILL.md`: `name` and `description`
//! frontmatter, then the note's content. When two notes share a name, the
//! most recently updated one wins.

use std::collections::HashSet;

use dialog_query::Query;
use serde_json::{Value, json};
use serde_yaml_ng::{Mapping, Value as Yaml};

use crate::concepts;
use crate::error::Result;
use crate::hash::sha256_hex;
use crate::vault::Vault;

/// The MCP extension identifier.
pub const EXTENSION_ID: &str = "io.modelcontextprotocol/skills";

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// `skill://<name>/SKILL.md`
    pub uri: String,
    pub name: String,
    pub description: String,
    /// The rendered SKILL.md.
    pub text: String,
}

impl Skill {
    fn from_concept(s: concepts::Skill) -> Skill {
        let (name, description) = (s.name.0, s.description.0);
        let mut fm = Mapping::new();
        fm.insert(Yaml::String("name".into()), Yaml::String(name.clone()));
        fm.insert(Yaml::String("description".into()), Yaml::String(description.clone()));
        let yaml = serde_yaml_ng::to_string(&fm).expect("a mapping serializes");
        Skill {
            uri: format!("skill://{name}/SKILL.md"),
            text: format!("---\n{yaml}---\n{}", s.content.map(|c| c.0).unwrap_or_default()),
            name,
            description,
        }
    }

    /// The extension's Skill object: its SKILL.md as the one resource.
    pub fn entry(&self) -> Value {
        let digest = sha256_hex(self.text.as_bytes());
        json!({
            "uri": self.uri,
            "frontmatter": {"name": self.name, "description": self.description},
            "resources": [{"uri": self.uri, "digest": format!("sha256:{digest}"), "size": self.text.len()}],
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
    let skills = vault.members(Query::<concepts::Skill>::default()).await?;
    Ok(newest_per_name(skills, |s| &s.name.0, |s| s.updated.as_ref().map(|u| u.0)).into_iter().map(Skill::from_concept).collect())
}

/// The skill whose SKILL.md is at `uri`.
pub async fn find(vault: &Vault, uri: &str) -> Result<Option<Skill>> {
    Ok(list(vault).await?.into_iter().find(|s| s.uri == uri))
}

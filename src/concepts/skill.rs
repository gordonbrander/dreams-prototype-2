//! A skill: its attributes, and the Skill concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;
use serde_json::{Value, json};
use serde_yaml_ng::{Mapping, Value as Yaml};

use crate::hash::sha256_hex;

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
    pub title: Option<note::Title>,
    pub tag: Option<note::Tag>,
}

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

//! The note attributes' hooks (SPEC §3): what dreams maintains when a write
//! touches `dreams.note/content` or `dreams.note/path`, whatever concept the
//! write goes through. `[[links]]` in content become `link`, `dangling` and
//! `xlink` facts; a new path adopts the dangling links that named it.

use dialog_artifacts::{ArtifactSelector, Entity, Instruction, Pick, Value};

use crate::error::{Error, Result};
use crate::value;
use crate::vault::{self, Vault, assert};

pub const PATH: &str = "dreams.note/path";
pub const TITLE: &str = "dreams.note/title";
pub const CONTENT: &str = "dreams.note/content";
pub const TAG: &str = "dreams.note/tag";
pub const LINK: &str = "dreams.note/link";
pub const DANGLING: &str = "dreams.note/dangling";
pub const CREATED: &str = "dreams.note/created";
pub const PROTECTED: &str = "dreams.note/protected";
pub const XLINK: &str = "dreams.note/xlink";

pub fn check_path(path: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(Error::invalid(format!("bad path {path:?}: use relative segments like notes/sleep.md")));
    }
    Ok(())
}

/// What content links to: entities here, targets that name nothing yet, and
/// links into followed vaults (URIs: their entities aren't here).
pub struct Links {
    pub entities: Vec<Entity>,
    pub dangling: Vec<String>,
    pub xlinks: Vec<String>,
}

pub async fn links(vault: &Vault, content: &str) -> Result<Links> {
    let (entities, dangling) = resolve_links(vault, content).await?;
    let (xlinks, dangling) = dangling.into_iter().partition(|t| t.starts_with("dreams://") && !t.starts_with("dreams:///"));
    Ok(Links { entities, dangling, xlinks })
}

/// Link targets in Markdown: `[[target]]`, `[[target|label]]`,
/// `dreams:///path`, `dreams://<petname>/path` and bare `did:key:` URIs.
pub fn link_targets(content: &str) -> Vec<String> {
    let prose = without_code(content);
    let content = prose.as_str();
    let mut out = Vec::new();
    let mut rest = content;
    while let Some(i) = rest.find("[[") {
        rest = &rest[i + 2..];
        let Some(j) = rest.find("]]") else { break };
        let raw = rest[..j].split('|').next().unwrap_or_default();
        let target = raw.trim();
        if !target.is_empty() && !raw.contains('\n') {
            out.push(target.to_string());
        }
        rest = &rest[j + 2..];
    }
    for prefix in ["dreams://", "did:key:"] {
        let mut rest = content;
        while let Some(i) = rest.find(prefix) {
            let tail = &rest[i..];
            let end = tail.find(|c: char| c.is_whitespace() || ")]>\"'`,".contains(c)).unwrap_or(tail.len());
            let uri = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
            let target = uri.strip_prefix("dreams:///").unwrap_or(uri);
            if !target.is_empty() && !out.iter().any(|t| t == target) {
                out.push(target.to_string());
            }
            rest = &tail[end..];
        }
    }
    out
}

/// Markdown with code fences and inline code spans blanked out: a link
/// written as an example is not a link.
fn without_code(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut fenced = false;
    for line in md.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            out.push('\n');
            continue;
        }
        if fenced {
            out.push('\n');
            continue;
        }
        let mut in_code = false;
        for c in line.chars() {
            if c == '`' {
                in_code = !in_code;
                out.push(' ');
            } else {
                out.push(if in_code { ' ' } else { c });
            }
        }
    }
    out
}

/// Split link targets into the notes they name and the ones that name none.
async fn resolve_links(vault: &Vault, content: &str) -> Result<(Vec<Entity>, Vec<String>)> {
    let mut links = Vec::new();
    let mut dangling = Vec::new();
    for target in link_targets(content) {
        match link_target(vault, &target).await? {
            Some(e) if !links.contains(&e) => links.push(e),
            Some(_) => {}
            None if !dangling.contains(&target) => dangling.push(target),
            None => {}
        }
    }
    Ok((links, dangling))
}

async fn link_target(vault: &Vault, target: &str) -> Result<Option<Entity>> {
    if target.starts_with("did:") {
        return Ok(value::entity(target).ok());
    }
    for path in [target.to_string(), format!("{target}.md")] {
        if let Some(e) = vault.having(PATH, Value::String(path)).await?.into_iter().next() {
            return Ok(Some(e));
        }
    }
    Ok(vault.having(TITLE, Value::String(target.into())).await?.into_iter().next())
}

/// Turn other notes' dangling links to `path` or `title` into links to `entity`.
pub async fn adopt_dangling(vault: &Vault, entity: &Entity, path: Option<&str>, title: Option<&str>) -> Result<Vec<Instruction>> {
    let mut names: Vec<String> = Vec::new();
    if let Some(p) = path {
        names.push(p.to_string());
        if let Some(stem) = p.strip_suffix(".md") {
            names.push(stem.to_string());
        }
    }
    names.extend(title.map(str::to_string));
    let mut out = Vec::new();
    for name in names {
        let wanting = vault.claims(ArtifactSelector::new().the(vault::relation(DANGLING)?).is(Value::String(name.clone()))).await?;
        for a in wanting {
            out.push(assert(&a.of, LINK, Value::Entity(entity.clone()), Pick::All)?);
            out.push(Instruction::Retract(a));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets_are_found() {
        let md = "See [[sleep]] and [[notes/a.md|A]], dreams:///b.md, and did:key:z6Mkabc. Not [[\nbroken]], `[[code]]`,\n```\n[[fenced]]\n```\n";
        assert_eq!(link_targets(md), vec!["sleep", "notes/a.md", "b.md", "did:key:z6Mkabc"]);
    }

    #[test]
    fn paths_must_be_relative() {
        assert!(check_path("notes/a.md").is_ok());
        for bad in ["", "/a", "a//b", "../a", "a/./b"] {
            assert!(check_path(bad).is_err(), "{bad}");
        }
    }
}

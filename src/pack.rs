//! Content packs: a folder of documents (runners, skills, prompts, tasks,
//! webhooks, feeds, concepts, rules) with a `manifest.yaml`, installed under
//! `packs/<name>/`. Installing is an import with an identity: ids derive
//! from (`packs/<name>`, path), so devices that install apart converge, and
//! every entity it writes links its pack, so a reinstall can remove what the
//! pack dropped and an uninstall can remove it all. Tasks stay dormant until
//! deployed.

use std::collections::BTreeSet;
use std::path::Path;

use dialog_artifacts::{Artifact, ArtifactSelector, Entity, Instruction, Pick, Value};
use dialog_query::Query;
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::entity::{self, Facts};
use crate::error::{Error, Result};
use crate::import::{self, FileResult, Ids, Options};
use crate::vault::{self, BY, Vault};

pub use crate::concepts::pack::Manifest;

pub const NAME: &str = "dreams.pack/name";
pub const PACK: &str = "dreams.pack/pack";
pub const SESSION: &str = "dreams.pack/session";
/// The pack's own document, at the top of its folder.
pub const MANIFEST: &str = "manifest.yaml";

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub name: String,
    pub written: Vec<FileResult>,
    /// Pack documents not written, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// What the pack no longer has, removed from the vault.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    /// What the pack no longer has, kept because it was edited here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<String>,
}

/// The session a pack installs as: its writes are the pack's, and a note
/// last written by another session was edited.
pub fn session(name: &str) -> String {
    format!("pack:{name}")
}

/// A pack's name: lowercase letters, digits and -. It can't hold `/`, so
/// its namespace `packs/<name>` never equals the seed's, `dreams`.
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        return Err(Error::invalid(format!("pack name {name:?}: use lowercase letters, digits and -")));
    }
    Ok(())
}

/// A pack folder's documents, and the name its manifest gives.
pub fn read(dir: &Path) -> Result<(String, Vec<(String, String)>)> {
    let docs = import::read_dir(dir)?;
    let (_, text) = docs
        .iter()
        .find(|(p, _)| p == MANIFEST)
        .ok_or_else(|| Error::invalid(format!("{}: a pack needs a {MANIFEST}", dir.display())))?;
    let manifest = import::parse(MANIFEST, text)?;
    if manifest.get("_concept").and_then(Json::as_str) != Some("pack") {
        return Err(Error::invalid(format!("{MANIFEST}: needs `_concept: pack`")));
    }
    let name = manifest.get("name").and_then(Json::as_str).unwrap_or_default().to_string();
    check_name(&name)?;
    Ok((name, docs))
}

/// The manifest entity of the installed pack `name`.
pub async fn find(vault: &Vault, name: &str) -> Result<Option<Entity>> {
    Ok(vault.having(NAME, Value::String(name.into())).await?.into_iter().next())
}

/// Install `docs` as pack `name`, or update it: write what changed, and
/// remove what the pack dropped. A note the pack didn't write is left alone;
/// a pack note edited here is left alone unless `force`. `vault` must be
/// open as `session(name)`.
pub async fn install(vault: &Vault, name: &str, docs: &[(String, String)], force: bool) -> Result<Report> {
    check_name(name)?;
    let ns = format!("packs/{name}");
    let opts = Options { ids: Ids::Namespace(ns.clone()), prefix: format!("{ns}/"), ..Default::default() };
    let existing = find(vault, name).await?;
    let sessions = sessions(vault, existing.as_ref()).await?;
    let mut report = Report { name: name.into(), ..Default::default() };
    // Pack notes that stay as they are: still the pack's, but not written.
    let mut kept = BTreeSet::new();
    let mut skip = BTreeSet::new();
    for (path, text) in docs {
        let Ok(doc) = import::parse(path, text) else { continue };
        if import::is_definition(&doc) {
            continue;
        }
        let target = import::entity_for(vault, path, &doc, &opts).await?;
        let facts = entity::load(vault, &target).await?;
        if facts.facts.is_empty() {
            continue;
        }
        let mut at = format!("{}{path}", opts.prefix);
        if let Some(now) = facts.path().filter(|p| *p != at) {
            at = format!("{at} (now {now})");
        }
        if !existing.as_ref().is_some_and(|p| links(&facts, p)) {
            report.skipped.push(format!("{at}: not from pack {name}; left alone"));
            skip.insert(path);
        } else if !force && edited(&facts, &sessions) {
            report.skipped.push(format!("{at}: edited here; not updated (--force overwrites)"));
            skip.insert(path);
            kept.insert(target);
        }
    }
    let docs: Vec<_> = docs.iter().filter(|(p, _)| !skip.contains(p)).cloned().collect();
    report.written = import::import(vault, &docs, &opts).await?;
    let pack = find(vault, name).await?.ok_or_else(|| Error::invalid(format!("{MANIFEST} was not written")))?;
    let mut changes = vec![vault::assert(&pack, SESSION, Value::String(vault.session()), Pick::All)?];
    for e in report.written.iter().filter(|r| r.error.is_none()).filter_map(|r| r.entity.as_deref()) {
        let e = crate::value::entity(e)?;
        changes.push(vault::assert(&e, PACK, Value::Entity(pack.clone()), Pick::All)?);
        kept.insert(e);
    }
    vault.write(changes).await?;
    remove(vault, &pack, &kept, force, &mut report).await?;
    Ok(report)
}

/// Remove everything installed from pack `name`, its manifest last. What
/// agents wrote through its concepts isn't the pack's, and stays.
pub async fn uninstall(vault: &Vault, name: &str, force: bool) -> Result<Report> {
    let pack = find(vault, name).await?.ok_or_else(|| Error::not_found(format!("pack {name}")))?;
    let mut report = Report { name: name.into(), ..Default::default() };
    remove(vault, &pack, &BTreeSet::from([pack.clone()]), force, &mut report).await?;
    remove(vault, &pack, &BTreeSet::new(), true, &mut report).await?;
    Ok(report)
}

/// Every installed pack, with how many entities it installed.
pub async fn list(vault: &Vault) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for m in vault.members(Query::<Manifest>::default()).await? {
        let n = vault.having(PACK, Value::Entity(m.this.clone())).await?.len();
        out.push(json!({"name": m.name.0, "title": m.title.map(|t| t.0), "path": m.path.0, "entities": n}));
    }
    Ok(out)
}

/// Unlink from `pack` every entity it installed but `keep`. One no other
/// pack links is deleted, unless it is a note edited here and not `force`:
/// then it is the user's now, and stays.
async fn remove(vault: &Vault, pack: &Entity, keep: &BTreeSet<Entity>, force: bool, report: &mut Report) -> Result<()> {
    let sessions = sessions(vault, Some(pack)).await?;
    for e in vault.having(PACK, Value::Entity(pack.clone())).await? {
        if keep.contains(&e) {
            continue;
        }
        let facts = entity::load(vault, &e).await?;
        let what = facts.path().map_or_else(|| e.to_string(), str::to_string);
        let shared = facts.values(PACK).iter().any(|v| v != &Value::Entity(pack.clone()));
        let mine = !force && edited(&facts, &sessions);
        let changes = if shared || mine {
            if mine {
                report.kept.push(format!("{what}: edited here; kept as yours"));
            }
            let the = vault::relation(PACK)?;
            vec![Instruction::Retract(Artifact { the, of: e.clone(), is: Value::Entity(pack.clone()), cause: None })]
        } else {
            report.removed.push(what);
            vault.claims(ArtifactSelector::new().of(e.clone())).await?.into_iter().map(Instruction::Retract).collect()
        };
        vault.write(changes).await?;
    }
    Ok(())
}

/// The sessions that installed `pack`, and this one.
async fn sessions(vault: &Vault, pack: Option<&Entity>) -> Result<Vec<String>> {
    let mut out = vec![vault.session()];
    if let Some(p) = pack {
        out.extend(vault.values(p, SESSION).await?.iter().filter_map(crate::value::text).map(str::to_string));
    }
    Ok(out)
}

fn links(facts: &Facts, pack: &Entity) -> bool {
    facts.values(PACK).contains(&Value::Entity(pack.clone()))
}

/// A note last written by someone other than the pack. Concepts and rules
/// have no path: they are values, defined the same by whoever defines them.
fn edited(facts: &Facts, sessions: &[String]) -> bool {
    facts.path().is_some() && facts.texts(BY).iter().any(|by| !sessions.contains(by))
}

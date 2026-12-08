//! Entities, untyped (SPEC §3): what the vault holds about one thing, as
//! relations and values, with no concept applied. Addressing, reading every
//! stored fact, writing relation-keyed values, deleting. Typed reads and
//! writes go through a concept (`crate::concept`).

use std::collections::BTreeMap;

use dialog_artifacts::{Artifact, ArtifactSelector, Entity, Instruction, Pick, Value};
use serde_json::{Map, Value as Json, json};

use crate::concepts;
use crate::error::{Error, Result};
use crate::markdown;
use crate::note::{self, CONTENT, CREATED, DANGLING, LINK, PATH, PROTECTED, TITLE, XLINK};
use crate::value;
use crate::vault::{self, Vault, assert};

/// Relations dreams maintains itself; writes name them only through the
/// relations that drive them.
/// The concept an entity was last written through (`concepts::entity::Concept`).
pub const CONCEPT: &str = "dreams.entity/concept";

/// Attributes dreams maintains: written by dreams, never by a client.
const MANAGED: [&str; 6] = [LINK, DANGLING, XLINK, CREATED, vault::UPDATED, vault::BY];

pub fn is_managed(the: &str) -> bool {
    MANAGED.contains(&the)
}

/// An entity and every fact stored about it: claims as they are, not
/// elected by any attribute's pick, so concurrent values (conflicts) show.
#[derive(Debug, Clone)]
pub struct Facts {
    pub entity: Entity,
    pub facts: BTreeMap<String, Vec<Value>>,
}

impl Facts {
    pub fn first(&self, the: &str) -> Option<&Value> {
        self.facts.get(the).and_then(|v| v.first())
    }

    pub fn text(&self, the: &str) -> Option<&str> {
        self.first(the).and_then(value::text)
    }

    pub fn path(&self) -> Option<&str> {
        self.text(PATH)
    }

    pub fn values(&self, the: &str) -> &[Value] {
        self.facts.get(the).map_or(&[], Vec::as_slice)
    }

    pub fn texts(&self, the: &str) -> Vec<String> {
        self.values(the).iter().filter_map(value::text).map(str::to_string).collect()
    }

    pub fn updated(&self) -> u64 {
        self.values(vault::UPDATED).iter().filter_map(value::natural).max().unwrap_or_default()
    }

    /// Read-only over MCP: marked protected, or a version (a frozen
    /// task or runner), whose facts must keep hashing to its id.
    pub fn is_protected(&self) -> bool {
        self.first(PROTECTED) == Some(&Value::Boolean(true)) || self.facts.contains_key(crate::task::SOURCE)
    }

    /// Facts grouped by domain, each relation a list of its values, with
    /// `content` apart as the Markdown body.
    pub fn to_json(&self) -> Map<String, Json> {
        let mut out = Map::new();
        out.insert("_entity".into(), json!(self.entity.to_string()));
        let mut content = None;
        for (the, values) in &self.facts {
            if the == CONTENT {
                content = values.first().and_then(value::text).map(str::to_string);
                continue;
            }
            let (domain, name) = the.split_once('/').unwrap_or(("", the));
            // A relation is the set of its facts, and stored claims don't know
            // the attribute they are read as: always a list.
            let v = Json::Array(values.iter().map(value::to_notation).collect());
            out.entry(domain).or_insert_with(|| json!({}))[name] = v;
        }
        if let Some(c) = content {
            out.insert("content".into(), json!(c));
        }
        out
    }

    pub fn markdown(&self) -> String {
        markdown::render(&self.to_json())
    }
}

/// The entity an href names: a path, `dreams:///<path>`, or an entity URI.
pub async fn resolve(vault: &Vault, href: &str) -> Result<Entity> {
    find(vault, href).await?.ok_or_else(|| Error::not_found(href))
}

pub async fn find(vault: &Vault, href: &str) -> Result<Option<Entity>> {
    if href.starts_with("did:") {
        return Ok(Some(value::entity(href)?));
    }
    let path = match href.strip_prefix("dreams://") {
        Some(rest) => {
            rest.strip_prefix('/').ok_or_else(|| Error::invalid(format!("{href} is in a followed vault: read it with get")))?
        }
        None => href,
    };
    Ok(vault.having(PATH, Value::String(path.into())).await?.into_iter().next())
}

pub async fn load(vault: &Vault, entity: &Entity) -> Result<Facts> {
    let mut facts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for a in vault.claims(ArtifactSelector::new().of(entity.clone())).await? {
        facts.entry(a.the.to_string()).or_default().push(a.is);
    }
    Ok(Facts { entity: entity.clone(), facts })
}

/// Every stored fact of the entity an href names, here or in a followed vault.
pub async fn get(vault: &Vault, href: &str) -> Result<Facts> {
    if let Some(facts) = Box::pin(crate::peer::get_remote(vault, href)).await? {
        return Ok(facts);
    }
    let entity = resolve(vault, href).await?;
    let facts = load(vault, &entity).await?;
    if facts.facts.is_empty() {
        return Err(Error::not_found(href));
    }
    Ok(facts)
}

/// The values one relation should hold after a write, and the pick they are
/// written under: `all:` replaces the whole set, any other pick the value.
#[derive(Debug, Clone)]
pub struct Set {
    pub values: Vec<Value>,
    pub pick: Pick,
}

impl Set {
    pub fn one(value: Value) -> Set {
        Set { values: vec![value], pick: Pick::Last }
    }

    pub fn text(s: impl Into<String>) -> Set {
        Set::one(Value::String(s.into()))
    }

    pub fn all(values: Vec<Value>) -> Set {
        Set { values, pick: Pick::All }
    }

    pub fn none() -> Set {
        Set { values: vec![], pick: Pick::Last }
    }
}

/// A write to one entity, by relation. Relations left out are left alone.
#[derive(Debug, Default, Clone)]
pub struct Put {
    /// Finds the entity, or names a new one. With `entity`, renames it.
    pub path: Option<String>,
    pub entity: Option<Entity>,
    pub set: BTreeMap<String, Set>,
    /// Refuse the write if the entity's `updated` is not this value.
    pub expect_updated: Option<u64>,
}

impl Put {
    pub fn at(path: &str) -> Put {
        Put { path: Some(path.into()), ..Default::default() }
    }

    pub fn of(entity: &Entity) -> Put {
        Put { entity: Some(entity.clone()), ..Default::default() }
    }

    pub fn with(mut self, the: &str, set: Set) -> Put {
        self.set.insert(the.into(), set);
        self
    }
}

/// Write `put` and commit. `trusted` writers (the CLI, seeding) may touch
/// protected entities; MCP clients may not.
pub async fn put(vault: &Vault, put: Put, trusted: bool) -> Result<Entity> {
    let (entity, changes) = changes(vault, &put, trusted).await?;
    vault.write(changes).await?;
    Ok(entity)
}

/// The entity `put` writes, and the instructions that write it, uncommitted.
/// The note attributes' hooks run here: `content` yields its links, a new
/// `path` adopts the links that were waiting for it.
pub async fn changes(vault: &Vault, put: &Put, trusted: bool) -> Result<(Entity, Vec<Instruction>)> {
    let target = match (&put.entity, &put.path) {
        (Some(e), _) => Some(e.clone()),
        (None, Some(p)) => find(vault, p).await?,
        (None, None) => None,
    };
    let entity = match target {
        Some(e) => e,
        None => Entity::new().map_err(Error::dialog)?,
    };
    let old = load(vault, &entity).await?;
    let created = old.facts.is_empty();
    let what = put.path.clone().unwrap_or_else(|| entity.to_string());
    if old.is_protected() && !trusted {
        return Err(Error::protected(what));
    }
    if let Some(expected) = put.expect_updated
        && old.updated() != expected
    {
        return Err(Error::Stale { what, expected, current: old.updated() });
    }

    let mut set = put.set.clone();
    for the in set.keys() {
        writable(the, trusted)?;
    }
    if set.contains_key(PATH) {
        return Err(Error::invalid("give the path as `path`"));
    }
    if let Some(path) = &put.path {
        note::check_path(path)?;
        if let Some(other) = find(vault, path).await?
            && other != entity
        {
            return Err(Error::invalid(format!("{path} is another entity's path")));
        }
        set.insert(PATH.into(), Set::text(path.clone()));
    }
    // A Lua module's `[[long strings]]` are code, not links.
    let lua = put.path.as_deref().or(old.path()).is_some_and(|p| p.ends_with(".lua"));
    if let Some(content) = set.get(CONTENT).and_then(|s| s.values.first()).and_then(value::text)
        && !lua
    {
        let links = note::links(vault, content).await?;
        set.insert(LINK.into(), Set::all(links.entities.into_iter().map(Value::Entity).collect()));
        set.insert(DANGLING.into(), Set::all(links.dangling.into_iter().map(Value::String).collect()));
        set.insert(XLINK.into(), Set::all(links.xlinks.into_iter().map(Value::String).collect()));
    }

    let mut out = Vec::new();
    for (the, s) in &set {
        out.extend(replace(&entity, the, old.values(the), &s.values, &s.pick)?);
    }
    if created {
        out.push(assert(&entity, CREATED, Value::UnsignedInt(vault::now_ms().into()), Pick::Min)?);
    }
    // A new path may be what earlier [[links]] were waiting for.
    if created || (put.path.is_some() && put.path.as_deref() != old.path()) {
        let title = set.get(TITLE).and_then(|s| s.values.first()).and_then(value::text).or(old.text(TITLE));
        out.extend(note::adopt_dangling(vault, &entity, put.path.as_deref(), title).await?);
    }
    Ok((entity, out))
}

/// Retract every stored fact of the entity an href names (SPEC §3.5).
pub async fn delete(vault: &Vault, href: &str, trusted: bool) -> Result<Entity> {
    let entity = resolve(vault, href).await?;
    let facts = load(vault, &entity).await?;
    if facts.facts.is_empty() {
        return Err(Error::not_found(href));
    }
    if facts.is_protected() && !trusted {
        return Err(Error::protected(href));
    }
    let all = vault.claims(ArtifactSelector::new().of(entity.clone())).await?;
    vault.write(all.into_iter().map(Instruction::Retract).collect()).await?;
    Ok(entity)
}

/// Instructions that make `the` of `of` hold exactly `new`, written under
/// `pick`. Several values under a one-value pick are a conflict (SPEC §6):
/// a write settles it by retracting every value it doesn't keep.
pub fn replace(of: &Entity, the: &str, old: &[Value], new: &[Value], pick: &Pick) -> Result<Vec<Instruction>> {
    let mut out = Vec::new();
    let relation = vault::relation(the)?;
    let many = *pick == Pick::All;
    let conflicted = !many && old.len() > 1;
    for v in old {
        if !new.contains(v) && (many || conflicted || new.is_empty()) {
            out.push(Instruction::Retract(Artifact { the: relation.clone(), of: of.clone(), is: v.clone(), cause: None }));
        }
    }
    for v in new.iter().filter(|v| !old.contains(v)) {
        // Over a conflict every old value is retracted above; `all:` adds
        // without electing one more to retract.
        out.push(assert(of, the, v.clone(), if conflicted { Pick::All } else { pick.clone() })?);
    }
    Ok(out)
}

/// Refuse writes to relations no client may name.
pub fn writable(the: &str, trusted: bool) -> Result<()> {
    vault::relation(the)?;
    if the.starts_with("dialog.") || the.starts_with("dreams.deploy/") || the.starts_with("dreams.version/") {
        return Err(Error::protected(the));
    }
    if MANAGED.contains(&the) || ((the == PROTECTED || the.starts_with("dreams.pack/")) && !trusted) {
        return Err(Error::invalid(format!("{the} is maintained by dreams; write content, path or title instead")));
    }
    Ok(())
}

/// When each entity was last written, as `dreams.note/updated` reads under
/// its pick (`max:`): one value per entity.
pub async fn updated(vault: &Vault) -> Result<Vec<(Entity, u64)>> {
    let rows = vault.members(dialog_query::Query::<concepts::note::Updated>::default()).await?;
    Ok(rows.into_iter().map(|r| { let (of, is, _) = r.into_parts(); (of, is.0) }).collect())
}

//! Import and export (SPEC §7): documents in files to facts and back.
//!
//! A file's path is its entity's path. A document is JSON, YAML, or Markdown
//! with YAML frontmatter. A document that names its `concept` holds that
//! concept's fields by name and is written through it, typed and checked.
//! Any other document is in the shape `export` and `get` write: keys grouped
//! by domain, with `dreams:///<path>` links; keys outside a group go in the
//! import's domain, and are written untyped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dialog_artifacts::{Entity, Pick, Value};
use dialog_repository::schema::EntityExt as _;
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::error::{Error, Result};
use crate::markdown;
use crate::concept;
use crate::entity::{self, Set};
use crate::note;
use crate::value;
use crate::vault::{self, Vault};

/// The domain for keys with no better home.
pub const DEFAULT_DOMAIN: &str = "dreams.json";

/// How a document that names no entity, at a path where none is, gets one.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Ids {
    /// A new random entity: the path is only a name.
    #[default]
    Random,
    /// Derived from (namespace, path), for a namespace that owns its paths,
    /// such as the seed or a pack: vaults that import apart converge.
    Namespace(String),
}

#[derive(Debug, Clone)]
pub struct Options {
    /// The domain for unmapped keys of untyped documents.
    pub domain: String,
    pub ids: Ids,
    /// Prepended to each document's path where it is written. Ids and links
    /// between the documents use the path as given.
    pub prefix: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { domain: DEFAULT_DOMAIN.into(), ids: Ids::Random, prefix: String::new() }
    }
}

#[derive(Debug, Serialize)]
pub struct FileResult {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Keys that were not imported, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Parse a document by its path's extension. Unknown extensions are
/// Markdown. A `.lua` file is a plugin module: its text is its content, whole.
pub fn parse(path: &str, text: &str) -> Result<Map<String, Json>> {
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("lua") => Ok(Map::from_iter([("content".to_string(), json!(text))])),
        Some("json") => match serde_json::from_str::<Json>(text)? {
            Json::Object(m) => Ok(m),
            _ => Err(Error::invalid("a JSON document must be an object")),
        },
        Some("yaml" | "yml") => markdown::yaml_to_map(text),
        _ => markdown::parse(text),
    }
}

/// Every document file under `root`, skipping hidden entries, as (path, text).
pub fn read_dir(root: &Path) -> Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    walk(root, &mut files)?;
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let path = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            Ok((path, std::fs::read_to_string(&p)?))
        })
        .collect()
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk(&path, files)?;
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("md" | "markdown" | "json" | "yaml" | "yml" | "lua")) {
            files.push(path);
        }
    }
    Ok(())
}

/// A reference to resolve once every document is in: `the` of `of` names
/// the note at `href`.
struct Ref {
    of: Entity,
    the: String,
    href: String,
    file: usize,
}

/// Import documents. Concept and rule documents are defined first, so the
/// other documents of the import can use them.
pub async fn import(vault: &Vault, docs: &[(String, String)], opts: &Options) -> Result<Vec<FileResult>> {
    let (definitions, notes): (Vec<_>, Vec<_>) =
        docs.iter().partition(|(path, text)| parse(path, text).is_ok_and(|d| is_definition(&d)));
    let mut results = Vec::new();
    for (path, text) in definitions {
        let mut result = FileResult { path: format!("{}{path}", opts.prefix), entity: None, skipped: vec![], error: None };
        match define(vault, &parse(path, text)?).await {
            Ok((e, warnings)) => (result.entity, result.skipped) = (Some(e.to_string()), warnings),
            Err(e) => result.error = Some(e.to_string()),
        }
        results.push(result);
    }
    results.extend(import_notes(vault, &notes, opts).await?);
    Ok(results)
}

async fn import_notes(vault: &Vault, docs: &[&(String, String)], opts: &Options) -> Result<Vec<FileResult>> {
    let mut results = Vec::new();
    let mut refs = Vec::new();
    // Every document's entity first, so typed documents can name each other.
    let mut entities: BTreeMap<String, Entity> = BTreeMap::new();
    for (path, text) in docs {
        if let Ok(doc) = parse(path, text) {
            entities.insert(path.clone(), entity_for(vault, path, &doc, opts).await?);
        }
    }
    for (i, (path, text)) in docs.iter().enumerate() {
        let mut result = FileResult { path: format!("{}{path}", opts.prefix), entity: None, skipped: vec![], error: None };
        match import_one(vault, path, text, opts, &entities, i, &mut refs, &mut result.skipped).await {
            Ok(e) => result.entity = Some(e.to_string()),
            Err(e) => result.error = Some(e.to_string()),
        }
        results.push(result);
    }
    // Second pass: `dreams:///` links, now that every note has an entity.
    let mut changes = Vec::new();
    for r in refs {
        let current = vault.values(&r.of, &r.the).await?;
        match resolve(vault, &entities, opts, &r.href).await? {
            Some(e) if current == [Value::Entity(e.clone())] => {}
            Some(e) => changes.push(vault::assert(&r.of, &r.the, Value::Entity(e), Pick::Last)?),
            None => {
                results[r.file].skipped.push(format!("{}: {} names no note; kept as text", r.the, r.href));
                changes.push(vault::assert(&r.of, &r.the, Value::String(r.href), Pick::Last)?);
            }
        }
    }
    vault.write(changes).await?;
    Ok(results)
}

/// The entity a link in a document names: a document of this import; else,
/// under a prefix, the note at the prefixed path or the one its id derives
/// (one of the import's namespace that wasn't in it, renamed or not); else
/// the note at the path as written.
async fn resolve(vault: &Vault, entities: &BTreeMap<String, Entity>, opts: &Options, href: &str) -> Result<Option<Entity>> {
    let path = href.strip_prefix("dreams:///").unwrap_or(href);
    if let Some(e) = entities.get(path) {
        return Ok(Some(e.clone()));
    }
    if !opts.prefix.is_empty() {
        if let Some(e) = entity::find(vault, &format!("{}{path}", opts.prefix)).await? {
            return Ok(Some(e));
        }
        if let Ids::Namespace(ns) = &opts.ids {
            let e = Entity::of(&(ns.as_str(), path));
            if !entity::load(vault, &e).await?.facts.is_empty() {
                return Ok(Some(e));
            }
        }
    }
    entity::find(vault, href).await
}

/// Whether a document defines a concept or a rule, rather than a note.
pub fn is_definition(doc: &Map<String, Json>) -> bool {
    matches!(doc.get("_concept").and_then(Json::as_str), Some("concept" | "rule"))
}

/// A concept or rule document defines it (SPEC §5.2, §5.4): it has no path,
/// and its entity is the hash of its shape.
async fn define(vault: &Vault, doc: &Map<String, Json>) -> Result<(Entity, Vec<String>)> {
    let mut def = doc.clone();
    let kind = def.remove("_concept");
    def.remove("_entity");
    if kind == Some(json!("rule")) {
        let id = crate::notation::define_rule(vault, &Json::Object(def)).await?;
        return Ok((value::entity(&id)?, vec![]));
    }
    let name = match def.remove("name") {
        Some(Json::String(n)) => n,
        _ => return Err(Error::invalid("a concept document needs a `name`")),
    };
    concept::define(vault, &name, &Json::Object(def)).await
}

/// The entity a document at `path` writes: the one at its path where it is
/// written, the one it names, or a new one.
pub async fn entity_for(vault: &Vault, path: &str, doc: &Map<String, Json>, opts: &Options) -> Result<Entity> {
    Ok(match (entity::find(vault, &format!("{}{path}", opts.prefix)).await?, doc.get("_entity").and_then(Json::as_str)) {
        (Some(e), _) => e,
        (None, Some(e)) => value::entity(e)?,
        (None, None) => match &opts.ids {
            Ids::Random => Entity::new().map_err(Error::dialog)?,
            Ids::Namespace(ns) => Entity::of(&(ns.as_str(), path)),
        },
    })
}

#[allow(clippy::too_many_arguments)]
async fn import_one(
    vault: &Vault,
    path: &str,
    text: &str,
    opts: &Options,
    entities: &BTreeMap<String, Entity>,
    file: usize,
    refs: &mut Vec<Ref>,
    skipped: &mut Vec<String>,
) -> Result<Entity> {
    let doc = parse(path, text)?;
    let entity = match entities.get(path) {
        Some(e) => e.clone(),
        None => entity_for(vault, path, &doc, opts).await?,
    };
    let path = &format!("{}{path}", opts.prefix);
    if let Some(name) = doc.get("_concept").and_then(Json::as_str) {
        return import_typed(vault, path, &entity, name, &doc, entities, opts).await;
    }
    let mut raw: BTreeMap<String, Json> = BTreeMap::new();
    let mut children = Vec::new();
    for (key, v) in doc {
        if key == "_entity" {
            continue;
        }
        match (key.as_str(), &v) {
            ("title", Json::String(_)) => {
                raw.insert(note::TITLE.into(), v);
            }
            ("content", Json::String(_)) => {
                raw.insert(note::CONTENT.into(), v);
            }
            ("tags", Json::Array(_)) => {
                raw.insert(note::TAG.into(), v);
            }
            // dreams' own shape: a group of fields per domain.
            (group, Json::Object(fields)) if is_domain(group) => {
                for (name, v) in fields {
                    field(&mut raw, &entity, &format!("{group}/{name}"), v, file, refs, &mut children, skipped)?;
                }
            }
            _ => {
                let the = format!("{}/{}", opts.domain, kebab(&key));
                field(&mut raw, &entity, &the, &v, file, refs, &mut children, skipped)?;
            }
        }
    }
    let mut put = entity::Put { path: Some(path.into()), entity: Some(entity.clone()), ..Default::default() };
    for (the, v) in raw {
        put.set.insert(the.clone(), untyped(&v)?);
    }
    let entity = entity::put(vault, put, true).await?;
    vault.write(children).await?;
    Ok(entity)
}

/// The values a document key writes, read in Dialog's notation
/// (`value::from_notation`): a list is a set of values, anything else one.
fn untyped(v: &Json) -> Result<Set> {
    let values = as_list(v).iter().filter_map(value::from_notation).collect::<Result<Vec<_>>>()?;
    Ok(if v.is_array() { Set::all(values) } else { Set { values, pick: Pick::Last } })
}

/// A document that names its concept: its keys are the concept's fields,
/// written through it. A `dreams:///` link names a document of this import
/// by its entity, or a note already in the vault by its path.
async fn import_typed(
    vault: &Vault,
    path: &str,
    entity: &Entity,
    name: &str,
    doc: &Map<String, Json>,
    entities: &BTreeMap<String, Entity>,
    opts: &Options,
) -> Result<Entity> {
    let concept = concept::get(vault, name).await?;
    // An entity field names a note by path (or dreams:///path), found by
    // `resolve`; one it can't find is left as a path, for the write to report.
    let link = async |v: &Json| -> Result<Json> {
        Ok(match v.as_str() {
            Some(s) if !s.starts_with("did:") => match resolve(vault, entities, opts, s).await? {
                Some(e) => json!(e.to_string()),
                None => json!(s.strip_prefix("dreams:///").unwrap_or(s)),
            },
            _ => v.clone(),
        })
    };
    let mut put = concept::Put { path: Some(path.into()), entity: Some(entity.to_string()), ..Default::default() };
    for (key, attribute) in concept["with"].as_object().into_iter().flatten() {
        let the = attribute["the"].as_str().unwrap_or_default();
        // `_concept` carries a self-named concept's own field.
        if the == note::PATH || the == entity::CONCEPT || entity::is_managed(the) {
            continue;
        }
        // The document is the whole lens: a field it leaves out is cleared.
        let Some(v) = doc.get(key) else {
            put.fields.insert(key.clone(), Json::Null);
            continue;
        };
        let linked = value::kind(attribute["as"].as_str().unwrap_or_default()) == "entity:";
        let v = match v {
            Json::Array(items) if linked => {
                let mut out = Vec::new();
                for item in items {
                    out.push(link(item).await?);
                }
                Json::Array(out)
            }
            v if linked => link(v).await?,
            v => v.clone(),
        };
        put.fields.insert(key.clone(), v);
    }
    for key in doc.keys() {
        if !["_concept", "_entity"].contains(&key.as_str()) && !put.fields.contains_key(key) {
            put.fields.insert(key.clone(), doc[key].clone());
        }
    }
    concept::put(vault, name, put, true).await
}

/// Map one key and value onto the write.
#[allow(clippy::too_many_arguments)]
fn field(
    raw: &mut BTreeMap<String, Json>,
    of: &Entity,
    the: &str,
    v: &Json,
    file: usize,
    refs: &mut Vec<Ref>,
    children: &mut Vec<dialog_artifacts::Instruction>,
    skipped: &mut Vec<String>,
) -> Result<()> {
    if vault::relation(the).is_err() {
        skipped.push(format!("{the}: not a valid relation (lowercase kebab-case, 64 bytes at most)"));
        return Ok(());
    }
    match the {
        note::PATH => return Ok(()),
        note::TITLE | note::CONTENT => {
            raw.insert(the.into(), v.clone());
        }
        note::TAG | "dreams.note/tags" => {
            raw.insert(note::TAG.into(), Json::Array(as_list(v)));
        }
        // Maintained by dreams: derived again on write.
        the if entity::is_managed(the) => {}
        _ => match v {
            Json::Null => {}
            Json::String(s) if s.starts_with("dreams:///") => {
                refs.push(Ref { of: of.clone(), the: the.into(), href: s.clone(), file })
            }
            Json::Object(fields) if is_child(v) => {
                let c = child(of, the, None, fields, children, skipped)?;
                children.push(vault::assert(of, the, Value::Entity(c), Pick::Last)?);
            }
            Json::Array(items) if !items.is_empty() && items.iter().all(is_child) => {
                for (i, item) in items.iter().enumerate() {
                    let c = child(of, the, Some(i), item.as_object().expect("an object"), children, skipped)?;
                    children.push(vault::assert(of, the, Value::Entity(c), Pick::All)?);
                }
            }
            Json::Array(items) if items.iter().any(|i| is_child(i) || i.is_array()) => {
                skipped.push(format!("{the}: lists that mix objects, lists and values are not imported"));
            }
            _ => {
                raw.insert(the.into(), v.clone());
            }
        },
    }
    Ok(())
}

/// A nested object as a child entity of `of` (SPEC §7.2), its id derived
/// from (parent, relation) or, in a list, (parent, relation, index). Its
/// keys go under the domain `<domain>.<name>`; a list item also records
/// its `index`, so that export restores the order.
fn child(
    of: &Entity,
    the: &str,
    index: Option<usize>,
    fields: &Map<String, Json>,
    children: &mut Vec<dialog_artifacts::Instruction>,
    skipped: &mut Vec<String>,
) -> Result<Entity> {
    let me = match index {
        None => Entity::of(&(of.to_string(), the)),
        Some(i) => Entity::of(&(of.to_string(), the, i as u64)),
    };
    let (domain, name) = the.split_once('/').unwrap_or((the, ""));
    let sub = format!("{domain}.{name}");
    if let Some(i) = index {
        match vault::relation(&format!("{sub}/{INDEX}")) {
            Ok(_) => children.push(vault::assert(&me, &format!("{sub}/{INDEX}"), Value::UnsignedInt((i as u64).into()), Pick::Last)?),
            Err(_) => skipped.push(format!("{sub}/{INDEX}: not a valid relation")),
        }
    }
    for (k, v) in fields {
        let rel = format!("{sub}/{}", kebab(k));
        if vault::relation(&rel).is_err() {
            skipped.push(format!("{rel}: not a valid relation (64 bytes at most)"));
            continue;
        }
        match v {
            Json::Null => {}
            Json::Object(f) if is_child(v) => {
                let c = child(&me, &rel, None, f, children, skipped)?;
                children.push(vault::assert(&me, &rel, Value::Entity(c), Pick::Last)?);
            }
            Json::Array(items) if !items.is_empty() && items.iter().all(is_child) => {
                for (i, item) in items.iter().enumerate() {
                    let c = child(&me, &rel, Some(i), item.as_object().expect("an object"), children, skipped)?;
                    children.push(vault::assert(&me, &rel, Value::Entity(c), Pick::All)?);
                }
            }
            Json::Array(items) if items.iter().all(|i| scalar(i).is_some()) => {
                for item in items {
                    children.push(vault::assert(&me, &rel, scalar(item).expect("a scalar"), Pick::All)?);
                }
            }
            v => match scalar(v) {
                Some(value) => children.push(vault::assert(&me, &rel, value, Pick::Last)?),
                None => skipped.push(format!("{rel}: lists that mix objects, lists and values are not imported")),
            },
        }
    }
    Ok(me)
}

/// The attribute that orders the children made from a list of objects.
const INDEX: &str = "index";

fn scalar(v: &Json) -> Option<Value> {
    value::from_notation(v)?.ok()
}

/// A nested object, as opposed to a value tagged in Dialog's notation.
fn is_child(v: &Json) -> bool {
    v.is_object() && value::tagged_text(v).is_none()
}

fn as_list(v: &Json) -> Vec<Json> {
    match v {
        Json::Array(a) => a.clone(),
        other => vec![other.clone()],
    }
}

/// Whether a key names a domain: dotted, lowercase, no slash.
fn is_domain(key: &str) -> bool {
    key.contains('.') && !key.contains('/') && key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-".contains(c))
}

/// `startedAt` and `started_at` to `started-at`.
pub fn kebab(key: &str) -> String {
    let mut out = String::new();
    for (i, c) in key.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 && !out.ends_with('-') {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else if c == '_' || c == ' ' {
            out.push('-');
        } else {
            out.push(c);
        }
    }
    out
}

/// The entity as a document of one concept's fields, by name. The concept is
/// `concept` if given (None when the entity isn't one); else the concept it
/// was last written through, if it still matches; else note. Paths, values
/// dreams maintains and values only rules derive are left out; links to notes
/// are their paths.
pub async fn document(vault: &Vault, e: &Entity, concept: Option<&str>) -> Result<Option<Map<String, Json>>> {
    let (name, fields) = match concept {
        Some(name) => match concept::read(vault, name, e).await? {
            Some(f) => (name.to_string(), f),
            None => return Ok(None),
        },
        None => {
            let default = vault.values(e, entity::CONCEPT).await?.first().and_then(value::text).map(str::to_string);
            let mut found = None;
            if let Some(name) = default
                && let Ok(Some(f)) = concept::read(vault, &name, e).await
            {
                found = Some((name, f));
            }
            match found {
                Some(x) => x,
                None => match concept::read(vault, "note", e).await? {
                    Some(f) => ("note".into(), f),
                    None => return Ok(None),
                },
            }
        }
    };
    let with = concept::get(vault, &name).await?["with"].clone();
    let stored = entity::load(vault, e).await?;
    let mut doc = Map::new();
    for (field, v) in fields {
        if field.starts_with('_') {
            doc.insert(field, v);
            continue;
        }
        let a = &with[&field];
        let the = a["the"].as_str().unwrap_or_default();
        if the.is_empty() || the == note::PATH || the == entity::CONCEPT || entity::is_managed(the) || stored.values(the).is_empty() {
            continue;
        }
        let v = if value::kind(a["as"].as_str().unwrap_or_default()) == "entity:" {
            match v {
                Json::Array(items) => {
                    let mut out = Vec::new();
                    for i in items {
                        out.push(path_of(vault, i).await?);
                    }
                    Json::Array(out)
                }
                v => path_of(vault, v).await?,
            }
        } else {
            v
        };
        doc.insert(field, v);
    }
    Ok(Some(doc))
}

/// A link as its note's path, or as it is if the entity has none.
async fn path_of(vault: &Vault, v: Json) -> Result<Json> {
    let Some(e) = v.as_str().and_then(|s| value::entity(s).ok()) else { return Ok(v) };
    Ok(vault.values(&e, note::PATH).await?.first().and_then(value::text).map_or(v, |p| json!(p)))
}

/// A document as the text of a file at `path`, in the format its extension names.
pub fn format(path: &str, doc: &Map<String, Json>) -> Result<String> {
    Ok(match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("lua") => doc.get("content").and_then(Json::as_str).unwrap_or_default().to_string(),
        Some("json") => serde_json::to_string_pretty(doc)? + "\n",
        Some("yaml" | "yml") => serde_yaml_ng::to_string(doc).map_err(|e| Error::invalid(e.to_string()))?,
        _ => markdown::render(doc),
    })
}

/// Write every note under `dir` at its path, as a document of its concept
/// (see `document`). With `concept`, only that concept's instances.
pub async fn export(vault: &Vault, dir: &Path, concept: Option<&str>) -> Result<Vec<FileResult>> {
    let mut results = Vec::new();
    for a in vault.claims(dialog_artifacts::ArtifactSelector::new().the(vault::relation(note::PATH)?)).await? {
        let Some(path) = value::text(&a.is).map(str::to_string) else { continue };
        let mut result = FileResult { path: path.clone(), entity: Some(a.of.to_string()), skipped: vec![], error: None };
        let written = async {
            if path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
                return Err(Error::invalid(format!("{path} cannot be a file path")));
            }
            let Some(doc) = document(vault, &a.of, concept).await? else { return Ok(false) };
            let file = dir.join(&path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(file, format(&path, &doc)?)?;
            Ok(true)
        };
        match written.await {
            Ok(false) => continue,
            Ok(true) => {}
            Err(e) => result.error = Some(e.to_string()),
        }
        results.push(result);
    }
    results.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_relations() {
        assert_eq!(kebab("startedAt"), "started-at");
        assert_eq!(kebab("exit_code"), "exit-code");
        assert!(is_domain("dreams.note") && !is_domain("meta") && !is_domain("a/b"));
    }
}

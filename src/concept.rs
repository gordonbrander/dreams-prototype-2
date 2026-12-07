//! Concepts (SPEC §5): Dialog's lenses over entities, by name. A concept is
//! a set of fields holding attributes that share an entity; an entity is an
//! instance when every required field reads a value, stored or derived by a
//! rule. Built-in concepts are declared in `crate::concepts`; the rest are
//! named in the registry, as facts about each concept's own entity.

use std::collections::BTreeMap;

use dialog_artifacts::{Entity, Instruction, Pick, Value};
use dialog_query::{Any, Binding, ConceptDescriptor, ConceptQuery, Parameters, Term};
use serde_json::{Map, Value as Json, json};

use crate::concepts;
use crate::entity::{self, Set};
use crate::error::{Error, FieldError, Result};
use crate::value::{self, from_json, to_json};
use crate::vault::{self, Vault};

pub const NAME: &str = "dreams.concept/name";
pub const SOURCE: &str = "dreams.concept/source";

/// A concept's formal notation, parsed.
fn descriptor(name: &str, concept: &Json) -> Result<ConceptDescriptor> {
    serde_json::from_value(concept.clone()).map_err(|e| {
        Error::query(format!("{name} is not a concept: {e}"), Some("a concept has `description` and `with`, a map of fields"))
    })
}

/// A name as agents write it. `schemas/<name>.yaml` was a concept's name when
/// concepts were schema notes.
// ponytail: drop the schemas/ spelling once vaults have migrated (a release after 2026-12).
fn canonical(name: &str) -> &str {
    name.strip_prefix("schemas/").and_then(|n| n.strip_suffix(".yaml").or(n.strip_suffix(".yml"))).unwrap_or(name)
}

/// The concept named `name`, in formal notation: a built-in, or the
/// registry's definition.
pub async fn get(vault: &Vault, name: &str) -> Result<Json> {
    let name = canonical(name);
    if let Some(c) = concepts::builtin(name) {
        return Ok(c);
    }
    let named = vault.having(NAME, Value::String(name.into())).await?;
    match named.as_slice() {
        [] => Err(Error::query(format!("no concept named {name:?}"), Some("call describe to list the concepts"))),
        [one] => source(vault, one).await?.ok_or_else(|| Error::invalid(format!("concept {name} has no source"))),
        many => Err(Error::invalid(format!(
            "{} concepts are named {name}, defined at the same time on two devices: {}. Define it again to settle it.",
            many.len(),
            many.iter().map(|e| e.to_string()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

async fn source(vault: &Vault, of: &Entity) -> Result<Option<Json>> {
    let text = vault.values(of, SOURCE).await?;
    Ok(text.first().and_then(value::text).and_then(|t| serde_json::from_str(t).ok()))
}

/// Every concept's name and description: the built-ins, then the registry's.
pub async fn names(vault: &Vault) -> Result<BTreeMap<String, String>> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (name, c) in concepts::builtins() {
        out.insert(name.into(), c["description"].as_str().unwrap_or_default().into());
    }
    let mut held: BTreeMap<String, Vec<Entity>> = BTreeMap::new();
    for a in vault.claims(dialog_artifacts::ArtifactSelector::new().the(vault::relation(NAME)?)).await? {
        if let Some(name) = value::text(&a.is) {
            held.entry(name.into()).or_default().push(a.of);
        }
    }
    for (name, entities) in held {
        let description = match entities.as_slice() {
            [one] => source(vault, one).await?.and_then(|c| c["description"].as_str().map(str::to_string)).unwrap_or_default(),
            many => format!("(conflict: {} definitions; define it again to settle it)", many.len()),
        };
        out.entry(name).or_insert(description);
    }
    Ok(out)
}

/// Every attribute a concept declares: the built-ins', then the registry's.
/// One relation may be read as several attributes (another type or pick);
/// each is listed once.
pub async fn attributes(vault: &Vault) -> Result<Vec<Json>> {
    let mut concepts: Vec<Json> = concepts::builtins().into_iter().map(|(_, c)| c).collect();
    concepts.push(json!({"with": concepts::attributes().into_iter().enumerate().map(|(i, a)| (i.to_string(), a)).collect::<Map<String, Json>>()}));
    for a in vault.claims(dialog_artifacts::ArtifactSelector::new().the(vault::relation(SOURCE)?)).await? {
        if let Some(c) = value::text(&a.is).and_then(|t| serde_json::from_str::<Json>(t).ok()) {
            concepts.push(c);
        }
    }
    let mut out: Vec<Json> = Vec::new();
    for c in concepts {
        for field in c["with"].as_object().into_iter().flat_map(|w| w.values()) {
            let same = |a: &Json| a["the"] == field["the"] && reading(a) == reading(field);
            if field["the"].is_string() && !out.iter().any(same) {
                out.push(field.clone());
            }
        }
    }
    Ok(out)
}

/// The type and pick: with the relation, what makes an attribute.
fn reading(attribute: &Json) -> (String, String) {
    let as_type = attribute["as"].as_str().map(value::kind).unwrap_or_default().to_string();
    let pick = attribute["pick"].as_str().unwrap_or("last:").to_string();
    (as_type, pick)
}

/// Name a concept: state its name and source on its entity, `concept:<hash>`
/// of its attributes. Naming another shape with a name moves the name.
/// Returns warnings for fields that read a relation another way than a
/// declared attribute does: Dialog allows it, but the two read the same
/// facts differently, which is rarely what an agent means.
pub async fn define(vault: &Vault, name: &str, concept: &Json) -> Result<(Entity, Vec<String>)> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(Error::invalid(format!("concept name {name:?}: use lowercase letters, digits and -")));
    }
    if concepts::builtin(name).is_some() {
        return Err(Error::invalid(format!("{name} is a built-in concept; choose another name")));
    }
    let concept = Json::Object(crate::notation::parse(concept)?);
    if let Some(field) = concept["with"].as_object().into_iter().flatten().map(|(f, _)| f).find(|f| f.starts_with('_')) {
        return Err(Error::invalid(format!("field {field:?}: names starting with _ are reserved for documents")));
    }
    let parsed = descriptor(name, &concept)?;
    let declared = attributes(vault).await?;
    let mut warnings = Vec::new();
    for (field, attribute) in concept["with"].as_object().into_iter().flatten() {
        let Some(the) = attribute["the"].as_str() else { continue };
        let others: Vec<&Json> = declared.iter().filter(|a| a["the"] == the).collect();
        if !others.is_empty() && !others.iter().any(|a| reading(a) == reading(attribute)) {
            let ((mine, my_pick), (theirs, their_pick)) = (reading(attribute), reading(others[0]));
            let mut copy = others[0].clone();
            if let Some(o) = copy.as_object_mut() {
                o.remove("optional");
            }
            warnings.push(format!(
                "field {field} reads {the} as {mine} {my_pick}, but it is declared as {theirs} {their_pick}; \
                 the two read the same facts differently. To read them the same way, copy {copy}"
            ));
        }
    }
    let this = parsed.this();
    let mut changes = Vec::new();
    for other in vault.having(NAME, Value::String(name.into())).await? {
        if other != this {
            changes.push(Instruction::Retract(dialog_artifacts::Artifact {
                the: vault::relation(NAME)?,
                of: other,
                is: Value::String(name.into()),
                cause: None,
            }));
        }
    }
    changes.push(vault::assert(&this, NAME, Value::String(name.into()), Pick::All)?);
    changes.push(vault::assert(&this, SOURCE, Value::String(concept.to_string()), Pick::Last)?);
    vault.write(changes).await?;
    Ok((this, warnings))
}

/// A write through a concept: fields by the concept's names.
#[derive(Debug, Default, Clone)]
pub struct Put {
    pub path: Option<String>,
    pub entity: Option<String>,
    /// {field: value}. A list writes every value of an `all:` field; null removes the field's values.
    pub fields: Map<String, Json>,
    pub expect_updated: Option<u64>,
}

impl Put {
    pub fn at(path: &str) -> Put {
        Put { path: Some(path.into()), ..Default::default() }
    }

    pub fn field(mut self, name: &str, value: Json) -> Put {
        self.fields.insert(name.into(), value);
        self
    }
}

fn pick_of(attribute: &Json) -> Pick {
    match attribute["pick"].as_str() {
        Some("all:") => Pick::All,
        Some("max:") => Pick::Max,
        Some("min:") => Pick::Min,
        _ => Pick::Last,
    }
}

/// Write `put` through the concept `name`, then check what Dialog would
/// read: the entity must be an instance once the write lands, counting
/// values rules derive. Only the concept's fields can be written, each as
/// its attribute's type and under its pick.
pub async fn put(vault: &Vault, name: &str, put: Put, trusted: bool) -> Result<Entity> {
    let concept = get(vault, name).await?;
    let parsed = descriptor(name, &concept)?;
    let with = concept["with"].as_object().cloned().unwrap_or_default();
    let mut set = BTreeMap::new();
    let mut errors = Vec::new();
    for (field, json) in &put.fields {
        let Some(attribute) = with.get(field) else {
            let fields: Vec<&str> = with.keys().map(String::as_str).filter(|f| *f != "path").collect();
            return Err(Error::invalid(format!("{name} has no field {field:?}; its fields are {}", fields.join(", "))));
        };
        let the = attribute["the"].as_str().unwrap_or_default();
        if the == crate::note::PATH {
            return Err(Error::invalid("give the path as `path`, not as a field"));
        }
        if the == entity::CONCEPT {
            return Err(Error::invalid(format!("{field} is set by writing through a concept; leave it out")));
        }
        let as_type = attribute["as"].as_str();
        let pick = pick_of(attribute);
        // A JSON-text attribute takes the JSON itself, stored as its text.
        let as_text;
        let json = match json {
            Json::Null | Json::String(_) => json,
            j if concepts::JSON_TEXT.contains(&the) => {
                as_text = Json::String(j.to_string());
                &as_text
            }
            j => j,
        };
        let items: Vec<&Json> = match json {
            Json::Null => vec![],
            Json::Array(items) => items.iter().collect(),
            j => vec![j],
        };
        if items.len() > 1 && pick != Pick::All {
            errors.push(FieldError { the: the.into(), message: format!("{field} takes one value") });
            continue;
        }
        let typed = parsed.with().iter().find(|(n, _)| *n == field).map(|(_, f)| f.descriptor().clone());
        let mut values = Vec::new();
        for j in items {
            // An entity field may name its entity by path.
            let v = match (as_type.map(value::kind), j) {
                (Some("entity:"), Json::String(href)) if !href.starts_with("did:") => {
                    Value::Entity(entity::resolve(vault, href).await?)
                }
                _ => match from_json(j, as_type) {
                    Ok(v) => v,
                    Err(e) => {
                        errors.push(FieldError { the: the.into(), message: format!("{field}: {e}") });
                        continue;
                    }
                },
            };
            if let Some(d) = &typed
                && let Err(e) = d.resolve(v.clone())
            {
                errors.push(FieldError { the: the.into(), message: format!("{field}: {e}") });
                continue;
            }
            values.push(v);
        }
        set.insert(the.to_string(), Set { values, pick });
    }
    if !errors.is_empty() {
        return Err(Error::Validation { concept: name.into(), errors });
    }
    let write = entity::Put {
        path: put.path.clone(),
        entity: put.entity.as_deref().map(value::entity).transpose()?,
        set,
        expect_updated: put.expect_updated,
    };
    let (this, mut changes) = entity::changes(vault, &write, trusted).await?;
    // The entity's default view: the concept it was last written through, unless that is note.
    let name = canonical(name);
    if name != "note" && vault.values(&this, entity::CONCEPT).await? != [Value::String(name.into())] {
        changes.push(vault::assert(&this, entity::CONCEPT, Value::String(name.into()), Pick::Last)?);
    }
    if !vault.matches(&parsed, &this, &changes).await? {
        return Err(Error::Validation { concept: name.into(), errors: missing(vault, &concept, &this, &changes).await? });
    }
    vault.write(changes).await?;
    Ok(this)
}

/// The required fields of `concept` that read nothing for `this` once
/// `pending` lands: why it isn't an instance.
async fn missing(vault: &Vault, concept: &Json, this: &Entity, pending: &[Instruction]) -> Result<Vec<FieldError>> {
    let mut out = Vec::new();
    for (field, attribute) in concept["with"].as_object().into_iter().flatten() {
        if attribute["optional"] == true {
            continue;
        }
        let alone = descriptor(field, &json!({"with": {field: attribute}}))?;
        if !vault.matches(&alone, this, pending).await? {
            let the = attribute["the"].as_str().unwrap_or(field).to_string();
            out.push(FieldError { the, message: format!("{field} is required") });
        }
    }
    if out.is_empty() {
        out.push(FieldError { the: String::new(), message: "the entity would not match the concept".into() });
    }
    Ok(out)
}

/// Whether the entity is an instance of the concept `name` as the vault stands.
pub async fn is(vault: &Vault, name: &str, this: &Entity) -> Result<bool> {
    let concept = get(vault, name).await?;
    vault.matches(&descriptor(name, &concept)?, this, &[]).await
}

/// The entity as an instance of `name`: each field by its name, with values
/// rules derive; `None` when it isn't one.
pub async fn read(vault: &Vault, name: &str, this: &Entity) -> Result<Option<Map<String, Json>>> {
    let concept = get(vault, name).await?;
    let parsed = descriptor(name, &concept)?;
    let mut terms = Parameters::new();
    terms.insert("this".into(), Term::<Any>::Constant(Value::Entity(this.clone())));
    let fields: Vec<String> = concept["with"].as_object().map(|w| w.keys().cloned().collect()).unwrap_or_default();
    // A self-named concept reads only entities shown as it.
    let own = crate::notation::self_named(&concept);
    for f in &fields {
        let term = match &own {
            Some(o) if o == f => Term::<Any>::Constant(Value::String(canonical(name).into())),
            _ => Term::var(f.as_str()),
        };
        terms.insert(f.clone(), term);
    }
    let rows = vault.select(ConceptQuery { predicate: parsed, terms }, None).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut values: BTreeMap<&str, Vec<Json>> = BTreeMap::new();
    for row in &rows {
        for f in &fields {
            if let Ok(Binding::Present(v)) = row.source().lookup(&Term::<Any>::var(f.as_str())) {
                let v = shown(&with_the(&concept, f), to_json(&v));
                let seen = values.entry(f.as_str()).or_default();
                if !seen.contains(&v) {
                    seen.push(v);
                }
            }
        }
    }
    let mut out = Map::new();
    out.insert("_entity".into(), json!(this.to_string()));
    out.insert("_concept".into(), json!(canonical(name)));
    for (f, vs) in values.into_iter().filter(|(f, _)| own.as_deref() != Some(*f)) {
        let many = concept["with"][f]["pick"] == "all:";
        out.insert(f.into(), if many { Json::Array(vs) } else { vs.into_iter().next().unwrap_or(Json::Null) });
    }
    Ok(Some(out))
}

fn with_the(concept: &Json, field: &str) -> String {
    concept["with"][field]["the"].as_str().unwrap_or_default().to_string()
}

/// A JSON-text attribute's value as its JSON, when that JSON prints back as
/// exactly the stored text; any other value as it is.
fn shown(the: &str, v: Json) -> Json {
    match &v {
        Json::String(s) if concepts::JSON_TEXT.contains(&the) => match serde_json::from_str::<Json>(s) {
            Ok(j) if serde_json::to_string(&j).ok().as_deref() == Some(s.as_str()) => j,
            _ => v,
        },
        _ => v,
    }
}

/// The schema notes concepts used to be: each `schemas/` note whose content
/// is a concept is defined under its file's stem, then deleted.
pub async fn migrate_schema_notes(vault: &Vault) -> Result<Vec<String>> {
    let mut moved = Vec::new();
    // ponytail: scans every path once per seeding; is_starting_with("schemas/") found none here.
    let paths = vault.claims(dialog_artifacts::ArtifactSelector::new().the(vault::relation(crate::note::PATH)?)).await?;
    for a in paths {
        let Some(path) = value::text(&a.is).map(str::to_string) else { continue };
        let name = canonical(&path).to_string();
        if name == path {
            continue;
        }
        let content = vault.values(&a.of, crate::note::CONTENT).await?;
        let Some(c) = content.first().and_then(value::text).and_then(|t| crate::markdown::yaml_to_map(t).ok()) else { continue };
        if !c.contains_key("with") {
            continue;
        }
        define(vault, &name, &Json::Object(c)).await?;
        entity::delete(vault, &path, true).await?;
        moved.push(name);
    }
    Ok(moved)
}

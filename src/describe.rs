//! `describe` (SPEC §8.2): the map of the vault. The concepts by name and
//! description, every attribute in use (and every one a rule derives), and
//! the installed rules.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use dialog_artifacts::{ArtifactSelector, Entity, Value};
use dialog_query::{ConceptDescriptor, ConceptQuery, DeductiveRule, Parameters, Term};
use serde_json::{Value as Json, json};

use crate::concept;
use crate::error::Result;
use crate::value;
use crate::vault::{self, Vault};

/// Concepts, attributes in use or derived, and rules; attributes limited to
/// relations starting with `domain`.
// ponytail: scans every claim; cache counts beside the search index if vaults get big.
pub async fn describe(vault: &Vault, domain: Option<&str>) -> Result<Json> {
    let prefix = domain.unwrap_or("");

    // Per relation: fact count, value types seen, facts per entity.
    type Stats = (usize, BTreeSet<&'static str>, HashMap<Entity, usize>);
    let mut stats: BTreeMap<String, Stats> = BTreeMap::new();
    for a in vault.claims(ArtifactSelector::new().the_starting_with(prefix)).await? {
        let the = a.the.to_string();
        if the.starts_with("dialog.") && !prefix.starts_with("dialog.") {
            continue;
        }
        let s = stats.entry(the).or_default();
        s.0 += 1;
        s.1.insert(value::type_of(&a.is));
        *s.2.entry(a.of).or_default() += 1;
    }
    // A relation read as several attributes lists each; `count` is the relation's.
    let declared = concept::attributes(vault).await?;
    let mut attributes: Vec<Json> = Vec::new();
    for (the, (count, types, per_entity)) in stats {
        let multi = per_entity.values().any(|n| *n > 1);
        let readings: Vec<&Json> = declared.iter().filter(|a| a["the"] == the.as_str()).collect();
        if readings.is_empty() {
            attributes.push(json!({"the": the, "undeclared": true, "types": types, "multi": multi, "count": count}));
        }
        attributes.extend(readings.into_iter().map(|a| tidy(a.clone(), json!(count))));
    }

    // Attributes rules derive: they read like stored ones, so list them too.
    let (rules, quarantined) = rules(vault).await?;
    for rule in &rules {
        for a in rule["deduce"]["with"].as_object().into_iter().flat_map(|w| w.values()) {
            let Some(the) = a["the"].as_str() else { continue };
            if !the.starts_with(prefix) {
                continue;
            }
            let same = |x: &&mut Json| x["the"] == the && x["as"] == a["as"] && x["pick"] == a.get("pick").cloned().unwrap_or(json!("last:"));
            match attributes.iter_mut().find(same) {
                Some(x) => x["derived"] = json!(true),
                None => {
                    let mut d = tidy(a.clone(), Json::Null);
                    d["derived"] = json!(true);
                    attributes.push(d);
                }
            }
        }
    }

    Ok(json!({
        "concepts": concept::names(vault).await?,
        "attributes": attributes,
        "rules": rules,
        "quarantined": quarantined,
    }))
}

/// An attribute as `describe` lists it: its pick spelled out, its count of
/// stored facts when it has any.
fn tidy(mut d: Json, count: Json) -> Json {
    if let Some(o) = d.as_object_mut() {
        o.remove("optional");
        o.entry("pick").or_insert(json!("last:"));
        if !count.is_null() {
            o.insert("count".into(), count);
        }
    }
    d
}

/// Installed rules in formal notation, and the ones Dialog set aside.
async fn rules(vault: &Vault) -> Result<(Vec<Json>, Vec<String>)> {
    let mut rules = Vec::new();
    for a in vault.claims(ArtifactSelector::new().the(vault::relation("dialog.rule/source")?)).await? {
        if let Value::Bytes(bytes) = &a.is
            && let Ok(rule) = DeductiveRule::decode(bytes)
        {
            let mut d = serde_json::to_value(rule.descriptor()).unwrap_or(Json::Null);
            d["entity"] = json!(a.of.to_string());
            rules.push(d);
        }
    }
    let predicate: ConceptDescriptor =
        serde_json::from_value(json!({"with": {"concept": {"the": "dialog.rule/quarantined", "as": "entity:"}}}))?;
    let mut terms = Parameters::new();
    terms.insert("this".into(), Term::var("this"));
    terms.insert("concept".into(), Term::var("concept"));
    let quarantined = vault
        .select(ConceptQuery { predicate, terms }, None)
        .await
        .map(|rows| rows.iter().map(|r| r.entity().to_string()).collect())
        .unwrap_or_default();
    Ok((rules, quarantined))
}

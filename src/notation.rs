//! The `query` tool (SPEC §8.3) and installing rules, in Dialog's formal
//! notation.
//!
//! A query is premises with blanks, and its answer is every binding:
//! `{"find": [...], "when": [...], "unless": [...], "reduce": {...}}`. A
//! rule is the same body under a concept head, `deduce`; `query` with a
//! `deduce` is a dry run of the rule, returning its conclusions.
//! - `{"assert": {"concept": "<name>"}}` names a concept instead of inlining it.
//! - Dialog evaluates a body under a head that binds `this`. For `find`,
//!   dreams writes that head, renaming the first entity variable (one bound
//!   at a premise's `this`) to `this`.
//! - `reduce` is Dialog's fold over the solutions. Dialog refuses it in an
//!   installed rule, which is open to facts arriving; a query is closed.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use dialog_query::{Aggregator, Any, Binding, DeductiveRule, DeductiveRuleDescriptor, Match, Reduce, ReduceEntry, Term};
use serde_json::{Map, Value as Json, json};

use crate::error::{Error, Result};
use crate::markdown;
use crate::value::to_json;
use crate::vault::Vault;

pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 1000;
pub const TIMEOUT: Duration = Duration::from_secs(5);

pub type Row = Map<String, Json>;

/// Run `rule` once against the vault and return at most `limit` rows.
pub async fn query(vault: &Vault, rule: &Json, limit: usize) -> Result<Vec<Row>> {
    let (plan, compiled) = prepare(vault, rule).await?;
    let matches = tokio::time::timeout(TIMEOUT, vault.solve(compiled)).await.map_err(|_| too_long())??;
    finish(&plan, matches, limit).await
}

pub fn too_long() -> Error {
    Error::query("the query ran longer than 5 s", Some("bind more of its terms to constants"))
}

/// `rule`, planned and compiled: what to run, and how to read its rows.
pub async fn prepare(vault: &Vault, rule: &Json) -> Result<(Plan, DeductiveRule)> {
    let rule = parse(rule)?;
    let concepts = resolve_concepts(vault, &rule).await?;
    let plan = plan(rule, &concepts)?;
    let compiled = plan.descriptor.clone().compile().map_err(|e| Error::query(&e, hint(&e.to_string())))?;
    Ok((plan, compiled))
}

/// The rows of `matches`, the bindings of a planned rule's body: distinct,
/// folded when the rule reduces, at most `limit`.
pub async fn finish(plan: &Plan, matches: Vec<Match>, limit: usize) -> Result<Vec<Row>> {
    // Distinct rows: one derivation of a row counts once.
    let mut seen = HashSet::new();
    let matches: Vec<Match> = matches.into_iter().filter(|m| seen.insert(Json::Object(read(m, &plan.read)).to_string())).collect();
    let mut out = match &plan.reduce {
        Some(reduce) => fold(matches, plan, reduce).await?,
        None => matches.iter().map(|m| project(read(m, &plan.read), &plan.columns)).collect(),
    };
    out.truncate(limit);
    Ok(out)
}

/// The query for `task add --tag/--glob/--type`
/// (SPEC §10.2): notes matching every filter given. `updated` is a column so
/// that an edit to a matching note changes the rows, which is what wakes a task.
pub fn filter_query(tag: Option<&str>, glob: Option<&str>, concept: Option<&str>) -> Json {
    let note = json!({"?": {"name": "note"}});
    let attr = |the: &str, as_type: &str, pick: &str, is: Json| {
        json!({"assert": {"with": {"is": {"the": the, "as": as_type, "pick": pick}}}, "where": {"this": note, "is": is}})
    };
    let mut when = vec![
        attr("dreams.note/path", "text:", "last:", json!({"?": {"name": "path"}})),
        attr("dreams.note/updated", "natural:", "max:", json!({"?": {"name": "updated"}})),
    ];
    if let Some(tag) = tag {
        when.push(attr("dreams.note/tag", "text:", "all:", json!(tag)));
    }
    if let Some(glob) = glob {
        when.push(json!({"assert": "text/like", "where": {"text": {"?": {"name": "path"}}, "pattern": glob, "is": {"?": {}}}}));
    }
    if let Some(concept) = concept {
        when.push(json!({"assert": {"concept": concept}, "where": {"this": note}}));
    }
    json!({"find": ["note", "path", "updated"], "when": when})
}

/// Accept a rule as a JSON object, or as JSON or YAML text.
pub fn parse(input: &Json) -> Result<Map<String, Json>> {
    match input {
        Json::Object(m) => Ok(m.clone()),
        Json::String(s) => markdown::yaml_to_map(s),
        _ => Err(Error::invalid("a query is an object with `find` and `when`; a rule, with `deduce` and `when`")),
    }
}

async fn resolve_concepts(vault: &Vault, rule: &Map<String, Json>) -> Result<BTreeMap<String, Json>> {
    let mut out = BTreeMap::new();
    for premise in premises(rule) {
        if let Some(name) = premise["assert"]["concept"].as_str()
            && !out.contains_key(name)
        {
            out.insert(name.to_string(), crate::concept::get(vault, name).await?);
        }
    }
    Ok(out)
}

fn premises(rule: &Map<String, Json>) -> impl Iterator<Item = &Json> {
    ["when", "unless"].into_iter().filter_map(|k| rule.get(k)?.as_array()).flatten()
}

/// What `query` runs: the rule, with its head and `this` settled.
#[derive(Debug)]
pub struct Plan {
    pub descriptor: DeductiveRuleDescriptor,
    /// Each column to read from a solution, and the rule variable it reads.
    pub read: Vec<(String, String)>,
    /// The columns the caller asked for, in order.
    pub columns: Vec<String>,
    pub reduce: Option<Map<String, Json>>,
}

/// Replace each `{"assert": {"concept": name}}` with the concept inline. A
/// concept with a field on `dreams.entity/concept` names itself: that field
/// is bound to `name`, so only entities shown as `name` match.
fn expand_concepts(rule: &mut Map<String, Json>, concepts: &BTreeMap<String, Json>) {
    for key in ["when", "unless"] {
        if let Some(Json::Array(list)) = rule.get_mut(key) {
            for premise in list {
                if let Some(name) = premise["assert"]["concept"].as_str().map(str::to_string) {
                    let concept = concepts[&name].clone();
                    if let Some(field) = self_named(&concept) {
                        if !premise["where"].is_object() {
                            premise["where"] = json!({});
                        }
                        if premise["where"].get(&field).is_none() {
                            premise["where"][field.as_str()] = json!(name);
                        }
                    }
                    premise["assert"] = concept;
                }
            }
        }
    }
}

/// The field of `concept` on `dreams.entity/concept`, when it has one.
pub fn self_named(concept: &Json) -> Option<String> {
    concept["with"].as_object()?.iter().find(|(_, a)| a["the"] == crate::entity::CONCEPT).map(|(f, _)| f.clone())
}

/// Install a deductive rule (SPEC §5.4). Its head must be a full concept;
/// it is stored expanded, so later edits to a named concept don't change it.
pub async fn define_rule(vault: &Vault, rule: &Json) -> Result<String> {
    let mut rule = parse(rule)?;
    if rule.contains_key("reduce") {
        return Err(Error::query("an installed rule cannot `reduce`", Some("fold in a query instead")));
    }
    if rule.get("deduce").and_then(|d| d.get("with")).is_none() {
        return Err(Error::query("an installed rule needs a full head", Some(r#""deduce": {"description": ..., "with": {...}} in your own domain"#)));
    }
    if constrains_a_variable(&Json::Object(rule.clone())) {
        return Err(Error::query("constraints inside a variable are not supported yet", Some("use a constraint premise")));
    }
    let concepts = resolve_concepts(vault, &rule).await?;
    expand_concepts(&mut rule, &concepts);
    let compiled = descriptor(rule)?.compile().map_err(|e| Error::query(&e, hint(&e.to_string())))?;
    let id = compiled.this().to_string();
    vault.install(compiled).await?;
    Ok(id)
}

pub fn plan(mut rule: Map<String, Json>, concepts: &BTreeMap<String, Json>) -> Result<Plan> {
    if rule.get("deduce").is_some_and(|d| d.get("find").is_some()) {
        return Err(Error::query("`find` goes at the top level, not in `deduce`", Some(r#"{"find": ["note", "path"], "when": [...]}"#)));
    }
    let find = rule.remove("find");
    if find.is_some() && rule.contains_key("deduce") {
        return Err(Error::query("give `find` or `deduce`, not both", Some("`find` for bindings; `deduce` to dry-run a rule")));
    }
    if constrains_a_variable(&Json::Object(rule.clone())) {
        // Dialog parses `{"?": {"where": ...}}` at this tag but ignores it.
        return Err(Error::query(
            "constraints inside a variable are not supported yet",
            Some(r#"use a premise instead: {"assert": ">=", "where": {"of": {"?": {"name": "x"}}, "with": 5}}, or text/like for a prefix"#),
        ));
    }
    expand_concepts(&mut rule, concepts);
    let reduce = match rule.remove("reduce") {
        Some(Json::Object(r)) => Some(r),
        Some(_) => return Err(Error::query("`reduce` must be an object", None)),
        None => None,
    };
    let Some(find) = find else {
        // A rule's head: a dry run returns its conclusions, `this` and the fields.
        let deduce = rule.get("deduce").cloned().unwrap_or(Json::Null);
        let fields: Vec<String> = deduce["with"].as_object().map(|w| w.keys().cloned().collect()).unwrap_or_default();
        let descriptor = descriptor(rule)?;
        let mut columns = vec!["this".to_string()];
        columns.extend(fields);
        let read = columns.iter().map(|c| (c.clone(), c.clone())).collect();
        return Ok(Plan { descriptor, read, columns, reduce });
    };
    let columns: Vec<String> = find
        .as_array()
        .ok_or_else(|| Error::query("`find` must be a list of variable names", None))?
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or_else(|| Error::query("`find` must be a list of variable names", None)))
        .collect::<Result<_>>()?;
    if columns.is_empty() {
        return Err(Error::query("`find` is empty", Some("name at least one variable from `when`")));
    }
    let mut needed: Vec<String> = Vec::new();
    for c in &columns {
        if reduce.as_ref().is_none_or(|r| !r.contains_key(c)) {
            needed.push(c.clone());
        }
    }
    for spec in reduce.iter().flat_map(|r| r.values()) {
        let of = spec["of"]["?"]["name"].as_str().ok_or_else(|| {
            Error::query("each `reduce` entry needs `apply` and `of`, a variable", Some(r#"{"count": {"apply": "count", "of": {"?": {"name": "note"}}}}"#))
        })?;
        if !needed.iter().any(|n| n == of) {
            needed.push(of.to_string());
        }
    }

    let this = entity_variable(&rule).ok_or_else(|| {
        Error::query(
            "a query needs an entity to hang its rows on",
            Some(r#"give at least one premise a variable `this`, e.g. "where": {"this": {"?": {"name": "note"}}, ...}"#),
        )
    })?;
    if this != "this" {
        for key in ["when", "unless"] {
            if let Some(v) = rule.get_mut(key) {
                rename(v, &this, "this");
            }
        }
    }
    let fields: Vec<String> = needed.iter().filter(|n| **n != this).cloned().collect();
    let mut with = Map::new();
    for (i, f) in fields.iter().enumerate() {
        // The head is scaffolding (rows are read from the body), so a field
        // fed by an optional premise must not make the rule refuse.
        with.insert(f.clone(), json!({"the": format!("dreams.query/{}", slug(f, i)), "optional": true}));
    }
    {
        // Dialog's head needs one required field: carry `this` through an equality.
        with.insert("dreams-this".into(), json!({"the": "dreams.query/this", "as": "entity:"}));
        if let Some(w) = rule.get_mut("when").and_then(Json::as_array_mut) {
            w.push(json!({"assert": "==", "where": {"this": {"?": {"name": "this"}}, "is": {"?": {"name": "dreams-this"}}}}));
        }
    }
    rule.insert("deduce".into(), json!({"with": with}));
    let read = needed.iter().map(|n| (n.clone(), if *n == this { "this".into() } else { n.clone() })).collect();
    Ok(Plan { descriptor: descriptor(rule)?, read, columns, reduce })
}

fn descriptor(rule: Map<String, Json>) -> Result<DeductiveRuleDescriptor> {
    serde_json::from_value(Json::Object(rule)).map_err(|e| {
        Error::query(
            format!("not a rule in formal notation: {e}"),
            Some("see the dialog skill: a rule has `deduce` and `when`; each premise has `assert` and `where`"),
        )
    })
}

/// The variable at the `this` of the first premise that matches facts:
/// the entity each row is about.
fn entity_variable(rule: &Map<String, Json>) -> Option<String> {
    if mentions(&Json::Object(rule.clone()), "this") {
        return Some("this".into());
    }
    rule.get("when")?.as_array()?.iter().find_map(|p| {
        p["assert"].is_object().then(|| p["where"]["this"]["?"]["name"].as_str().map(str::to_string)).flatten()
    })
}

fn constrains_a_variable(v: &Json) -> bool {
    match v {
        Json::Object(m) => m.get("?").is_some_and(|q| q.get("where").is_some()) || m.values().any(constrains_a_variable),
        Json::Array(a) => a.iter().any(constrains_a_variable),
        _ => false,
    }
}

fn mentions(v: &Json, name: &str) -> bool {
    match v {
        Json::Object(m) => m.get("?").is_some_and(|q| q["name"] == name) || m.values().any(|v| mentions(v, name)),
        Json::Array(a) => a.iter().any(|v| mentions(v, name)),
        _ => false,
    }
}

fn rename(v: &mut Json, from: &str, to: &str) {
    match v {
        Json::Object(m) => {
            if let Some(q) = m.get_mut("?")
                && q["name"] == from
            {
                q["name"] = json!(to);
            }
            m.values_mut().for_each(|v| rename(v, from, to));
        }
        Json::Array(a) => a.iter_mut().for_each(|v| rename(v, from, to)),
        _ => {}
    }
}

/// A variable name as a Dialog relation name: lowercase kebab-case.
fn slug(name: &str, i: usize) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.trim_matches('-').to_string();
    if s.starts_with(|c: char| c.is_ascii_lowercase()) && !s.contains("--") { s } else { format!("v{i}") }
}

fn project(mut row: Row, columns: &[String]) -> Row {
    columns.iter().map(|c| (c.clone(), row.remove(c).unwrap_or(Json::Null))).collect()
}

/// One row of a solution: each column, read from its variable.
fn read(m: &Match, read: &[(String, String)]) -> Row {
    read.iter()
        .map(|(column, var)| {
            let v = match m.lookup(&Term::<Any>::var(var.as_str())) {
                Ok(Binding::Present(v)) => to_json(&v),
                _ => Json::Null,
            };
            (column.clone(), v)
        })
        .collect()
}

/// Dialog's fold: group by the columns not reduced, and fold each group.
async fn fold(matches: Vec<Match>, plan: &Plan, reduce: &Map<String, Json>) -> Result<Vec<Row>> {
    let var = |column: &str| plan.read.iter().find(|(c, _)| c == column).map_or(column.to_string(), |(_, v)| v.clone());
    let groups = plan.columns.iter().filter(|c| !reduce.contains_key(*c)).map(|c| var(c)).collect();
    let entries = reduce
        .iter()
        .map(|(field, spec)| {
            let apply: Aggregator = serde_json::from_value(spec["apply"].clone()).map_err(|_| {
                Error::query(format!("unknown fold {}", spec["apply"]), Some("use count, count-distinct, sum, min, max or avg"))
            })?;
            let of = var(spec["of"]["?"]["name"].as_str().unwrap_or_default());
            Ok(ReduceEntry::new(field.as_str(), apply, Term::var(of.as_str())))
        })
        .collect::<Result<_>>()?;
    let folded = Reduce::new(groups, entries)
        .fold(futures_util::stream::iter(matches.into_iter().map(Ok)))
        .await
        .map_err(|e| Error::query(e, None))?;
    let columns: Vec<(String, String)> =
        plan.columns.iter().map(|c| (c.clone(), if reduce.contains_key(c) { c.clone() } else { var(c) })).collect();
    Ok(folded.iter().map(|m| read(m, &columns)).collect())
}

/// Turn a Dialog error message into advice an agent can act on.
fn hint(message: &str) -> Option<&'static str> {
    if message.contains("does not bind variable") {
        Some("every variable in `find` must appear in a `when` premise")
    } else if message.contains("unknown") || message.contains("formula") {
        Some("check the operator or formula name against the dialog skill")
    } else {
        Some("call describe and copy attribute descriptors exactly; tags, links and dangling need \"pick\": \"all:\"")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_becomes_a_head_and_this_is_renamed() {
        let old = parse(&json!({"deduce": {"find": ["note"]}, "when": []})).unwrap();
        assert!(plan(old, &BTreeMap::new()).unwrap_err().to_string().contains("top level"));
        let rule = parse(&json!({
            "find": ["note", "path"],
            "when": [{"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}},
                      "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "path"}}}}]
        }))
        .unwrap();
        let p = plan(rule, &BTreeMap::new()).unwrap();
        assert_eq!(p.read, vec![("note".to_string(), "this".to_string()), ("path".to_string(), "path".to_string())]);
        assert_eq!(p.columns, vec!["note", "path"]);
    }
}

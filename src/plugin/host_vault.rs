//! `@dreams/vault` (SPEC §10.7): reads inside the manifest's `read` grant,
//! writes inside its `write` grant and never into the plugin's own folder.
//! Every path is checked where the entity actually lives, so an href by
//! entity id or a put that renames can't reach past a grant. Writes are
//! stamped with the invocation's vault session, the caller's.

use std::future::Future;

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;
use serde_json::{Map, Value as Json};

use crate::concept;
use crate::entity;
use crate::plugin::Scope;
use crate::plugin::runtime::{Host, fail, tidy};
use crate::search::Search;

/// Runs a vault call from the invocation's thread, which `block_in_place` lent us.
fn wait<F: Future>(f: F) -> F::Output {
    tokio::runtime::Handle::current().block_on(f)
}

fn json(lua: &Lua, v: Value) -> mlua::Result<Json> {
    lua.from_value(v).map(tidy).map_err(|e| fail(lua, &e.to_string()))
}

/// Refuse a path with `..` or a leading `/`: vault paths are relative.
fn plain(lua: &Lua, path: &str) -> mlua::Result<()> {
    if path.starts_with('/') || path.split('/').any(|c| c == "..") {
        return Err(fail(lua, &format!("{path}: paths are relative to the vault, without ..")));
    }
    Ok(())
}

impl Host<'_> {
    fn readable(&self, lua: &Lua, path: &str) -> mlua::Result<()> {
        if self.inv.code.manifest.read.allows(path) {
            return Ok(());
        }
        Err(self.violate(lua, &format!("{path} is outside the plugin's read grant")))
    }

    fn writable(&self, lua: &Lua, path: &str) -> mlua::Result<()> {
        if !self.inv.code.manifest.write.allows(path) {
            return Err(self.violate(lua, &format!("{path} is outside the plugin's write grant")));
        }
        if path.starts_with(self.inv.folder) {
            return Err(self.violate(lua, &format!("{path} is in the plugin's own folder")));
        }
        Ok(())
    }

    /// The entity `href` names and its current path, if it exists. One
    /// without a path is outside every grant.
    fn locate(&self, lua: &Lua, href: &str) -> mlua::Result<Option<(dialog_artifacts::Entity, Option<String>)>> {
        let vault = self.inv.vault;
        let found = wait(async {
            let Some(e) = entity::find(vault, href).await? else { return Ok(None) };
            let path = entity::load(vault, &e).await?.path().map(str::to_string);
            crate::error::Result::Ok(Some((e, path)))
        });
        found.map_err(|e: crate::error::Error| fail(lua, &e.to_string()))
    }

    /// Where `href` lives now; a pathless entity is a violation.
    fn place(&self, lua: &Lua, href: &str, what: &str) -> mlua::Result<Option<(dialog_artifacts::Entity, String)>> {
        match self.locate(lua, href)? {
            None => Ok(None),
            Some((e, Some(p))) => Ok(Some((e, p))),
            Some((_, None)) => {
                Err(self.violate(lua, &format!("{href} has no path: it is outside the plugin's {what} grant")))
            }
        }
    }

    fn record(&self, line: String) {
        self.shared.borrow_mut().writes.push(line);
    }
}

/// `vault.get(path [, {concept=}])`: the document `note get` shows, or nil.
pub(crate) fn get(lua: &Lua, host: &Host, (href, opts): (String, Option<Table>)) -> mlua::Result<Value> {
    host.guard(lua)?;
    plain(lua, &href)?;
    let Some((e, path)) = host.place(lua, &href, "read")? else {
        host.readable(lua, &href)?;
        return Ok(Value::Nil);
    };
    host.readable(lua, &path)?;
    let concept: Option<String> = opts.map(|o| o.get("concept")).transpose()?.flatten();
    let doc =
        wait(crate::import::document(host.inv.vault, &e, concept.as_deref())).map_err(|e| fail(lua, &e.to_string()))?;
    match doc {
        Some(d) => lua.to_value(&Json::Object(d)),
        None => Ok(Value::Nil),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Find {
    prefix: Option<String>,
    tag: Option<String>,
    limit: Option<usize>,
}

/// Hits for `q` (empty: newest first) inside the read grant.
fn find(lua: &Lua, host: &Host, q: &str, opts: Option<Table>) -> mlua::Result<Vec<crate::search::Hit>> {
    host.guard(lua)?;
    let o: Find = match opts {
        Some(t) => lua.from_value(Value::Table(t)).map_err(|e| fail(lua, &e.to_string()))?,
        None => Find::default(),
    };
    let read = &host.inv.code.manifest.read;
    if let Some(p) = &o.prefix
        && !read.reaches(p)
    {
        return Err(host.violate(lua, &format!("{p} is outside the plugin's read grant")));
    }
    if *read == Scope::None {
        return Err(host.violate(lua, "the plugin has no read grant"));
    }
    let limit = o.limit.unwrap_or(100).min(1000);
    let vault = host.inv.vault;
    let hits = wait(async {
        let search = Search::open(&vault.dir)?;
        search.catch_up(vault).await?;
        // ponytail: hits outside the grant are dropped after the search; a
        // narrow grant over a big vault can come back short. Search per allowed prefix if it matters.
        search.search(q, o.tag.as_deref(), o.prefix.as_deref(), (limit * 10).min(10_000))
    })
    .map_err(|e| fail(lua, &e.to_string()))?;
    Ok(hits.into_iter().filter(|h| read.allows(&h.path)).take(limit).collect())
}

/// `vault.list{prefix, tag, limit}`: `{path, title, tags, updated}`, newest first.
pub(crate) fn list(lua: &Lua, host: &Host, opts: Option<Table>) -> mlua::Result<Value> {
    let rows: Vec<Json> = find(lua, host, "", opts)?
        .into_iter()
        .map(|h| serde_json::json!({"path": h.path, "title": h.title, "tags": h.tags, "updated": h.updated}))
        .collect();
    lua.to_value(&rows)
}

/// `vault.search(q [, {prefix, tag, limit}])`: `{path, title, snippet}`, best first.
pub(crate) fn search(lua: &Lua, host: &Host, (q, opts): (String, Option<Table>)) -> mlua::Result<Value> {
    let rows: Vec<Json> = find(lua, host, &q, opts)?
        .into_iter()
        .map(|h| serde_json::json!({"path": h.path, "title": h.title, "snippet": h.snippet}))
        .collect();
    lua.to_value(&rows)
}

/// `vault.query(rule [, limit])`: rows. Only with `read: all`: a query can
/// join across any path.
pub(crate) fn query(lua: &Lua, host: &Host, (rule, limit): (Value, Option<usize>)) -> mlua::Result<Value> {
    host.guard(lua)?;
    if host.inv.code.manifest.read != Scope::All {
        return Err(host.violate(lua, "vault.query needs read: all"));
    }
    let rule = json(lua, rule)?;
    let rows = wait(crate::notation::query(host.inv.vault, &rule, limit.unwrap_or(100).min(1000)))
        .map_err(|e| fail(lua, &e.to_string()))?;
    lua.to_value(&rows)
}

/// `vault.put(path, doc)`: writes `doc`'s fields through `doc._concept`
/// (default note), partially, as MCP put does. Returns the entity id.
pub(crate) fn put(lua: &Lua, host: &Host, (path, doc): (String, Value)) -> mlua::Result<Value> {
    host.guard(lua)?;
    plain(lua, &path)?;
    host.writable(lua, &path)?;
    let Json::Object(mut doc) = json(lua, doc)? else {
        return Err(fail(lua, "vault.put: the document must be a table of fields"));
    };
    let text = |v: Option<Json>| v.and_then(|v| v.as_str().map(str::to_string));
    let name = text(doc.remove("_concept")).unwrap_or_else(|| "note".into());
    let entity = text(doc.remove("_entity"));
    if let Some(href) = &entity
        && let Some((_, now)) = host.place(lua, href, "write")?
    {
        host.writable(lua, &now)?;
    }
    let fields: Map<String, Json> = doc.into_iter().filter(|(k, _)| !k.starts_with('_')).collect();
    let line = format!("put {path} ({name})");
    if host.inv.dry_run {
        host.record(line);
        return Ok(Value::Nil);
    }
    let put = concept::Put { path: Some(path), entity, fields, expect_updated: None };
    let e = wait(concept::put(host.inv.vault, &name, put, false)).map_err(|e| fail(lua, &e.to_string()))?;
    host.record(line);
    lua.to_value(&e.to_string())
}

/// `vault.delete(path)`: true. Deleting what isn't there is an error.
pub(crate) fn delete(lua: &Lua, host: &Host, href: String) -> mlua::Result<bool> {
    host.guard(lua)?;
    plain(lua, &href)?;
    let Some((_, path)) = host.place(lua, &href, "write")? else {
        host.writable(lua, &href)?;
        return Err(fail(lua, &format!("{href} not found")));
    };
    host.writable(lua, &path)?;
    if !host.inv.dry_run {
        wait(crate::feed::delete(host.inv.vault, &path, false)).map_err(|e| fail(lua, &e.to_string()))?;
    }
    host.record(format!("delete {path}"));
    Ok(true)
}

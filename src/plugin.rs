//! Plugins (SPEC §10.7): sandboxed Luau code that lives in the vault as
//! `.lua` notes beside a `plugin.yaml` manifest, the Plugin concept. The
//! manifest grants what the code may reach: hosts, secrets bound to hosts,
//! and path prefixes to read and write. A plugin runs only where a person
//! deployed it: a deploy freezes the manifest and every module as a
//! PluginVersion, and every invocation runs that version, never the live
//! notes. Tasks invoke plugins on a schedule; `serve` offers their tools.

pub mod host_vault;
pub mod http;
pub mod runtime;
pub mod schema;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use dialog_artifacts::{ArtifactSelector, Changes, Entity};
use dialog_query::{Query, Statement};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::concepts::{
    self,
    deploy::{self, PluginDeploy},
};
use crate::entity;
use crate::error::{Error, Result};
use crate::note;
use crate::runner::parse_duration;
use crate::value;
use crate::vault::{self, Vault};

pub use runtime::{Caller, Invocation, Outcome, Policy};

pub const NAME: &str = "dreams.plugin/name";
pub const API: &str = "dreams.plugin/api";
pub const HOSTS: &str = "dreams.plugin/hosts";
pub const SECRETS: &str = "dreams.plugin/secrets";
pub const READ: &str = "dreams.plugin/read";
pub const WRITE: &str = "dreams.plugin/write";
pub const LIMITS: &str = "dreams.plugin/limits";
pub const MAIN: &str = "dreams.plugin/main";
pub const TOOLS: &str = "dreams.plugin/tools";
pub const MODULES: &str = "dreams.plugin/modules";

/// A plugin's manifest is this file in its folder.
pub const MANIFEST: &str = "plugin.yaml";
/// Every module of a plugin together, at most.
pub const MAX_MODULE_BYTES: usize = 1 << 20;

// ---- the manifest ---------------------------------------------------------

/// What a plugin may read or write, by path prefix.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Scope {
    /// No access: the grant is absent.
    #[default]
    None,
    /// The whole vault, queries included (`read: all`).
    All,
    Paths {
        allow: Vec<String>,
        deny: Vec<String>,
    },
}

impl Scope {
    /// Whether `path` is inside the grant.
    pub fn allows(&self, path: &str) -> bool {
        match self {
            Scope::None => false,
            Scope::All => true,
            Scope::Paths { allow, deny } => {
                allow.iter().any(|p| path.starts_with(p.as_str())) && !deny.iter().any(|p| path.starts_with(p.as_str()))
            }
        }
    }

    /// Whether a listing under `prefix` can find anything inside the grant.
    pub fn reaches(&self, prefix: &str) -> bool {
        match self {
            Scope::None => false,
            Scope::All => true,
            Scope::Paths { allow, .. } => allow.iter().any(|p| prefix.starts_with(p.as_str()) || p.starts_with(prefix)),
        }
    }

    /// The grant as a person reads it.
    fn text(&self, all: &str) -> String {
        match self {
            Scope::None => "none".into(),
            Scope::All => all.into(),
            Scope::Paths { allow, deny } => {
                let shown = |p: &String| if p.is_empty() { "(every path)".to_string() } else { p.clone() };
                let mut t = allow.iter().map(shown).collect::<Vec<_>>().join(", ");
                if !deny.is_empty() {
                    let _ = write!(t, " (except {})", deny.iter().map(shown).collect::<Vec<_>>().join(", "));
                }
                t
            }
        }
    }

    /// One line per grant, for comparing two versions.
    fn lines(&self, kind: &str) -> Vec<String> {
        match self {
            Scope::None => vec![],
            Scope::All => vec![format!("{kind}: the whole vault")],
            Scope::Paths { allow, deny } => allow
                .iter()
                .map(|p| format!("{kind}: {p}"))
                .chain(deny.iter().map(|p| format!("{kind} except: {p}")))
                .collect(),
        }
    }
}

/// A plugin's budget.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    /// Seconds.
    pub timeout: u64,
    pub timeout_text: String,
    /// Bytes.
    pub memory: usize,
    pub requests: u32,
    /// Bytes per response.
    pub response: usize,
}

/// One entry: `main` or a tool.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(default)]
    pub description: String,
    pub input: Option<Json>,
    pub output: Option<Json>,
}

/// A manifest, parsed and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub api: u64,
    pub hosts: Vec<String>,
    /// Secret name to the one host it may be sent to.
    pub secrets: BTreeMap<String, String>,
    pub read: Scope,
    pub write: Scope,
    pub limits: Limits,
    /// The `main` entry's schemas, when declared.
    pub main: Option<Entry>,
    pub tools: BTreeMap<String, Entry>,
}

/// A manifest's fields as stored: text, JSON in most.
#[derive(Default)]
struct Raw<'a> {
    name: &'a str,
    api: u64,
    hosts: Option<&'a str>,
    secrets: Option<&'a str>,
    read: Option<&'a str>,
    write: Option<&'a str>,
    limits: Option<&'a str>,
    main: Option<&'a str>,
    tools: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathsJson {
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LimitsJson {
    timeout: Option<String>,
    memory: Option<Json>,
    requests: Option<u32>,
    response: Option<Json>,
}

const MAX_TIMEOUT: u64 = 600;
const MAX_MEMORY: usize = 256 << 20;
const MAX_REQUESTS: u32 = 1000;
const MAX_RESPONSE: usize = 50 << 20;

fn is_name(s: &str, extra: char) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == extra)
}

/// `32MiB`, `512KiB`, `1GiB` or a number of bytes.
pub fn parse_size(v: &Json) -> Result<usize> {
    let bad = || Error::invalid(format!("bad size {v}: use a number of bytes, or KiB, MiB or GiB"));
    if let Some(n) = v.as_u64() {
        return Ok(n as usize);
    }
    let s = v.as_str().ok_or_else(bad)?.trim();
    let (digits, mult) = match s {
        s if s.ends_with("GiB") => (&s[..s.len() - 3], 1 << 30),
        s if s.ends_with("MiB") => (&s[..s.len() - 3], 1 << 20),
        s if s.ends_with("KiB") => (&s[..s.len() - 3], 1 << 10),
        s => (s, 1),
    };
    digits.trim().parse::<usize>().map(|n| n * mult).map_err(|_| bad())
}

impl Manifest {
    fn parse(raw: Raw) -> Result<Manifest> {
        let bad = |what: &str, e: &dyn std::fmt::Display| Error::invalid(format!("plugin {}: {what}: {e}", raw.name));
        if !is_name(raw.name, '-') || raw.name.starts_with('-') {
            return Err(Error::invalid(format!("plugin name {:?}: use lowercase letters, digits and -", raw.name)));
        }
        if raw.api != 1 {
            return Err(bad("api", &format!("{} isn't supported; use 1", raw.api)));
        }
        let hosts: Vec<String> = match raw.hosts {
            Some(h) => serde_json::from_str(h).map_err(|e| bad("hosts must be a list of hostnames", &e))?,
            None => vec![],
        };
        for h in &hosts {
            let ok = !h.is_empty()
                && h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
                && !h.starts_with('.')
                && !h.ends_with('.');
            if !ok {
                return Err(bad(
                    "hosts",
                    &format!("{h:?} must be an exact lowercase hostname, without a scheme, port or wildcard"),
                ));
            }
        }
        let secrets: BTreeMap<String, String> = match raw.secrets {
            Some(s) => serde_json::from_str(s).map_err(|e| bad("secrets must map NAME to a host", &e))?,
            None => BTreeMap::new(),
        };
        for (name, host) in &secrets {
            let ok = name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
                && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if !ok {
                return Err(bad("secrets", &format!("{name} must be uppercase letters, digits and _")));
            }
            if !hosts.contains(host) {
                return Err(bad("secrets", &format!("{name} is bound to {host}, which isn't in hosts")));
            }
        }
        let scope = |text: Option<&str>, all_ok: bool, what: &str| -> Result<Scope> {
            let Some(t) = text else { return Ok(Scope::None) };
            if t == "all" && all_ok {
                return Ok(Scope::All);
            }
            let p: PathsJson = serde_json::from_str(t).map_err(|e| {
                bad(&format!("{what} must be {}{{allow: [...], deny: [...]}}", if all_ok { "all or " } else { "" }), &e)
            })?;
            for prefix in p.allow.iter().chain(&p.deny) {
                if prefix.starts_with('/') || prefix.split('/').any(|s| s == ".." || s == ".") {
                    return Err(bad(
                        what,
                        &format!("{prefix:?} must be a vault path prefix, with no leading / and no .."),
                    ));
                }
            }
            Ok(Scope::Paths { allow: p.allow, deny: p.deny })
        };
        let read = scope(raw.read, true, "read")?;
        let write = scope(raw.write, false, "write")?;
        let l: LimitsJson = match raw.limits {
            Some(t) => serde_json::from_str(t).map_err(|e| bad("limits", &e))?,
            None => LimitsJson::default(),
        };
        let timeout_text = l.timeout.unwrap_or_else(|| "30s".into());
        let limits = Limits {
            timeout: parse_duration(&timeout_text)?,
            timeout_text,
            memory: l.memory.as_ref().map(parse_size).transpose()?.unwrap_or(32 << 20),
            requests: l.requests.unwrap_or(20),
            response: l.response.as_ref().map(parse_size).transpose()?.unwrap_or(5 << 20),
        };
        if limits.timeout > MAX_TIMEOUT {
            return Err(bad("limits", &"timeout is at most 10m"));
        }
        if limits.memory > MAX_MEMORY || limits.memory < 1 << 20 {
            return Err(bad("limits", &"memory is between 1MiB and 256MiB"));
        }
        if limits.requests > MAX_REQUESTS {
            return Err(bad("limits", &"requests is at most 1000"));
        }
        if limits.response > MAX_RESPONSE {
            return Err(bad("limits", &"response is at most 50MiB"));
        }
        let main: Option<Entry> = match raw.main {
            Some(t) => Some(serde_json::from_str(t).map_err(|e| bad("main must be {input, output}", &e))?),
            None => None,
        };
        let tools: BTreeMap<String, Entry> = match raw.tools {
            Some(t) => {
                serde_json::from_str(t).map_err(|e| bad("tools must map a name to {description, input, output}", &e))?
            }
            None => BTreeMap::new(),
        };
        for name in tools.keys() {
            if !is_name(name, '_') {
                return Err(bad("tools", &format!("{name:?} must be lowercase letters, digits and _")));
            }
        }
        for (entry, e) in main.iter().map(|e| ("main", e)).chain(tools.iter().map(|(n, e)| (n.as_str(), e))) {
            for s in e.input.iter().chain(&e.output) {
                schema::check(s).map_err(|m| bad(entry, &m))?;
            }
        }
        Ok(Manifest { name: raw.name.into(), api: raw.api, hosts, secrets, read, write, limits, main, tools })
    }

    /// The entry `name`: `main` or a declared tool.
    pub fn entry(&self, name: &str) -> Result<Entry> {
        match name {
            "main" if self.main.is_some() || self.tools.is_empty() => Ok(self.main.clone().unwrap_or_default()),
            "main" => Err(Error::invalid(format!(
                "plugin {} has no main entry; its tools are {}",
                self.name,
                self.tool_list()
            ))),
            tool => self.tools.get(tool).cloned().ok_or_else(|| {
                Error::invalid(format!("plugin {} has no tool {tool}; its tools are {}", self.name, self.tool_list()))
            }),
        }
    }

    fn tool_list(&self) -> String {
        if self.tools.is_empty() { "none".into() } else { self.tools.keys().cloned().collect::<Vec<_>>().join(", ") }
    }

    /// Grants, one line each: what `added` compares between versions.
    fn grant_lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.hosts.iter().map(|h| format!("network: https://{h}")).collect();
        out.extend(self.secrets.iter().map(|(n, h)| format!("secret: {n} → {h}")));
        out.extend(self.read.lines("read"));
        out.extend(self.write.lines("write"));
        out
    }

    /// It can read the vault and reach the network: what it reads could leave.
    pub fn exfil(&self) -> bool {
        self.read != Scope::None && !self.hosts.is_empty()
    }
}

fn raw_of_plugin(p: &concepts::Plugin) -> Raw<'_> {
    Raw {
        name: &p.name.0,
        api: p.api.0,
        hosts: p.hosts.as_ref().map(|x| x.0.as_str()),
        secrets: p.secrets.as_ref().map(|x| x.0.as_str()),
        read: p.read.as_ref().map(|x| x.0.as_str()),
        write: p.write.as_ref().map(|x| x.0.as_str()),
        limits: p.limits.as_ref().map(|x| x.0.as_str()),
        main: p.main.as_ref().map(|x| x.0.as_str()),
        tools: p.tools.as_ref().map(|x| x.0.as_str()),
    }
}

/// Frozen code: a manifest and its modules, by path from the plugin's root.
#[derive(Debug, Clone)]
pub struct Code {
    pub manifest: Manifest,
    pub modules: BTreeMap<String, String>,
}

impl Code {
    pub fn of(v: &concepts::PluginVersion) -> Result<Code> {
        let raw = Raw {
            name: &v.name.0,
            api: v.api.0,
            hosts: v.hosts.as_ref().map(|x| x.0.as_str()),
            secrets: v.secrets.as_ref().map(|x| x.0.as_str()),
            read: v.read.as_ref().map(|x| x.0.as_str()),
            write: v.write.as_ref().map(|x| x.0.as_str()),
            limits: v.limits.as_ref().map(|x| x.0.as_str()),
            main: v.main.as_ref().map(|x| x.0.as_str()),
            tools: v.tools.as_ref().map(|x| x.0.as_str()),
        };
        let modules = serde_json::from_str(&v.modules.0)
            .map_err(|e| Error::invalid(format!("plugin version {}: modules: {e}", v.this)))?;
        Ok(Code { manifest: Manifest::parse(raw)?, modules })
    }
}

// ---- plugins in the vault ---------------------------------------------------

/// A plugin as it is now: its manifest note, folder and manifest.
#[derive(Debug, Clone)]
pub struct Plugin {
    pub concept: concepts::Plugin,
    /// The manifest's path minus `plugin.yaml`, ending in `/`.
    pub folder: String,
    pub manifest: Manifest,
}

impl Plugin {
    pub fn path(&self) -> &str {
        &self.concept.path.0
    }
}

/// The folder of a manifest at `path`, ending in `/`; None unless it is a `plugin.yaml`.
pub fn folder_of(path: &str) -> Option<String> {
    path.strip_suffix(MANIFEST).filter(|f| f.is_empty() || f.ends_with('/')).map(str::to_string)
}

/// The plugin whose manifest is `entity`, when it is one.
pub async fn of(vault: &Vault, entity: &Entity) -> Result<Option<Plugin>> {
    let found =
        vault.members(Query::<concepts::Plugin> { this: entity.clone().into(), ..Default::default() }).await?.pop();
    let Some(concept) = found else { return Ok(None) };
    let folder = folder_of(&concept.path.0).ok_or_else(|| {
        Error::invalid(format!("{}: a plugin's manifest must be a file named {MANIFEST}", concept.path.0))
    })?;
    let manifest = Manifest::parse(raw_of_plugin(&concept))?;
    Ok(Some(Plugin { concept, folder, manifest }))
}

/// The manifest entity an href names: the plugin's folder (`plugins/exa`,
/// `plugins/exa/`), its manifest's path, or an entity.
pub async fn entity_of(vault: &Vault, href: &str) -> Result<Entity> {
    if !href.ends_with(MANIFEST) && !href.starts_with("did:") {
        let manifest = format!("{}/{MANIFEST}", href.trim_end_matches('/'));
        if let Some(e) = entity::find(vault, &manifest).await? {
            return Ok(e);
        }
    }
    entity::resolve(vault, href).await
}

/// The plugin an href names.
pub async fn find(vault: &Vault, href: &str) -> Result<Plugin> {
    let e = entity_of(vault, href).await?;
    of(vault, &e).await?.ok_or_else(|| {
        Error::invalid(format!("{href} is not a plugin: a plugin is a folder with a {MANIFEST} of `_concept: plugin`"))
    })
}

/// Every plugin in the vault, by path. One whose manifest doesn't parse is
/// listed with its error.
pub async fn all(vault: &Vault) -> Result<Vec<(String, Entity, Result<Plugin>)>> {
    let mut out = Vec::new();
    for c in vault.members(Query::<concepts::Plugin>::default()).await? {
        let found = of(vault, &c.this).await.and_then(|p| p.ok_or_else(|| Error::not_found(c.path.0.clone())));
        out.push((c.path.0.clone(), c.this.clone(), found));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The live plugin's modules, by path from its folder, and the paths of any
/// other manifest below it.
pub async fn snapshot(vault: &Vault, plugin: &Plugin) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    let (mut modules, mut nested) = (BTreeMap::new(), Vec::new());
    // ponytail: scans every path; add a prefix index if vaults get large.
    for a in vault.claims(ArtifactSelector::new().the(vault::relation(note::PATH)?)).await? {
        let Some(path) = value::text(&a.is) else { continue };
        let Some(rel) = path.strip_prefix(plugin.folder.as_str()) else { continue };
        if rel.ends_with(".lua") {
            let content = vault.values(&a.of, note::CONTENT).await?;
            modules.insert(rel.to_string(), content.first().and_then(value::text).unwrap_or_default().to_string());
        } else if (rel == MANIFEST || rel.ends_with(&format!("/{MANIFEST}"))) && path != plugin.path() {
            nested.push(path.to_string());
        }
    }
    Ok((modules, nested))
}

/// Every check a deploy makes, on the live plugin: its modules if they pass.
pub async fn check(vault: &Vault, plugin: &Plugin) -> Result<BTreeMap<String, String>> {
    let (modules, nested) = snapshot(vault, plugin).await?;
    if let Some(n) = nested.first() {
        return Err(Error::invalid(format!(
            "{n} is a plugin inside the plugin at {}; move one of them",
            plugin.path()
        )));
    }
    check_code(vault, &Code { manifest: plugin.manifest.clone(), modules: modules.clone() })?;
    Ok(modules)
}

/// The checks on frozen code: its modules compile, and `main.lua` exports
/// the entries the manifest declares.
fn check_code(vault: &Vault, code: &Code) -> Result<()> {
    let name = &code.manifest.name;
    if !code.modules.contains_key("main.lua") {
        return Err(Error::invalid(format!("plugin {name} has no main.lua")));
    }
    let total: usize = code.modules.values().map(String::len).sum();
    if total > MAX_MODULE_BYTES {
        return Err(Error::invalid(format!(
            "plugin {name}: its modules are {total} bytes; at most {MAX_MODULE_BYTES}"
        )));
    }
    let lua = mlua::Lua::new();
    for (path, src) in &code.modules {
        lua.load(src.as_str())
            .set_name(format!("@{path}"))
            .set_mode(mlua::ChunkMode::Text)
            .into_function()
            .map_err(|e| Error::invalid(format!("plugin {name}: {}", runtime::message(&e))))?;
    }
    let exports = runtime::exports(code, vault).map_err(|e| Error::invalid(format!("plugin {name}: {e}")))?;
    if (code.manifest.main.is_some() || code.manifest.tools.is_empty()) && !exports.main {
        return Err(Error::invalid(format!("plugin {name}: main.lua must return a table with a function `main`")));
    }
    let declared: Vec<String> = code.manifest.tools.keys().cloned().collect();
    if exports.tools != declared {
        return Err(Error::invalid(format!(
            "plugin {name}: main.lua's tools are [{}], but the manifest declares [{}]",
            exports.tools.join(", "),
            declared.join(", ")
        )));
    }
    Ok(())
}

/// The version `modules` of `plugin` make.
pub fn version(plugin: &Plugin, modules: &BTreeMap<String, String>) -> concepts::PluginVersion {
    concepts::PluginVersion::of(&plugin.concept, serde_json::to_string(modules).expect("strings serialize"))
}

/// The plugin version `id`, refused unless its facts still hash to it.
pub async fn load_version(vault: &Vault, id: &Entity) -> Result<concepts::PluginVersion> {
    let found =
        vault.members(Query::<concepts::PluginVersion> { this: id.clone().into(), ..Default::default() }).await?;
    found
        .into_iter()
        .find(concepts::PluginVersion::intact)
        .ok_or_else(|| Error::invalid(format!("plugin version {id} is missing or was altered; deploy again")))
}

/// The facts that write a version.
pub fn version_changes(v: concepts::PluginVersion) -> Vec<dialog_artifacts::Instruction> {
    let mut changes = Changes::new();
    Statement::assert(v, &mut changes);
    changes.into_iter().collect()
}

// ---- deploys (local repository) ---------------------------------------------

/// This device's deploy of a plugin: (version, enabled).
pub async fn deploy_state(vault: &Vault, plugin: &Entity) -> Result<Option<(String, bool)>> {
    let query = Query::<PluginDeploy> { this: deploy::plugin_entity(plugin).into(), ..Default::default() };
    Ok(vault.local_members(query).await?.pop().map(|d| (d.version.0, d.enabled.0)))
}

async fn save_deploy(vault: &Vault, plugin: &Entity, version: &str, enabled: bool) -> Result<()> {
    let d = PluginDeploy {
        this: deploy::plugin_entity(plugin),
        plugin: deploy::Plugin(plugin.clone()),
        version: deploy::Version(version.into()),
        enabled: deploy::Enabled(enabled),
    };
    let mut changes = Changes::new();
    Statement::assert(d, &mut changes);
    vault.write_local(changes.into_iter().collect()).await
}

/// A deployed plugin: its live manifest's place, and the version that runs.
#[derive(Debug, Clone)]
pub struct Deployed {
    pub entity: Entity,
    pub path: String,
    pub folder: String,
    pub version: Entity,
    pub code: Code,
}

/// Every plugin deployed and enabled here whose manifest note still exists,
/// with its intact version.
pub async fn deployed(vault: &Vault) -> Result<Vec<Deployed>> {
    let mut out = Vec::new();
    for d in vault.local_members(Query::<PluginDeploy>::default()).await? {
        if !d.enabled.0 {
            continue;
        }
        let entity = d.plugin.0;
        let Some(path) = vault.values(&entity, note::PATH).await?.first().and_then(value::text).map(str::to_string)
        else {
            continue;
        };
        let Some(folder) = folder_of(&path) else { continue };
        let Ok(id) = value::entity(&d.version.0) else { continue };
        let Ok(v) = load_version(vault, &id).await else { continue };
        let Ok(code) = Code::of(&v) else { continue };
        out.push(Deployed { entity, path, folder, version: id, code });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The deployed, enabled plugin an href names.
pub async fn deployed_one(vault: &Vault, href: &str) -> Result<Option<Deployed>> {
    let e = entity_of(vault, href).await?;
    Ok(deployed(vault).await?.into_iter().find(|d| d.entity == e))
}

/// One plugin to deploy: exactly what will run, for a person to confirm.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct PluginPlan {
    pub path: String,
    pub entity: String,
    /// The plugin version a deploy freezes.
    pub version: String,
    /// dormant, deployed, disabled, or changed (another version is deployed).
    pub now: String,
    pub name: String,
    /// The text a person confirms: grants, then every module's source.
    pub text: String,
    /// Grants the deployed version doesn't have.
    pub added: Vec<String>,
    /// It can read the vault and reach the network.
    pub exfil: bool,
    /// Declared secrets the env file doesn't set; filled when one is given.
    pub missing_secrets: Vec<String>,
}

/// What deploying `href` would change; empty when it is deployed as it is.
pub async fn plan(vault: &Vault, href: &str, env: Option<&std::path::Path>) -> Result<Vec<PluginPlan>> {
    let plugin = find(vault, href).await?;
    let modules = check(vault, &plugin).await?;
    let version = version(&plugin, &modules).this.to_string();
    let state = deploy_state(vault, &plugin.concept.this).await?;
    let now = match &state {
        None => "dormant",
        Some((v, true)) if *v == version => return Ok(vec![]),
        Some((v, _)) if !v.is_empty() && *v != version => "changed",
        Some((_, true)) => "deployed",
        Some((_, false)) => "disabled",
    };
    let old = match &state {
        Some((v, _)) if !v.is_empty() => match value::entity(v) {
            Ok(id) => load_version(vault, &id).await.ok().and_then(|v| Code::of(&v).ok()).map(|c| c.manifest),
            Err(_) => None,
        },
        _ => None,
    };
    let added = match &old {
        Some(old) => {
            let had = old.grant_lines();
            plugin.manifest.grant_lines().into_iter().filter(|l| !had.contains(l)).collect()
        }
        None => vec![],
    };
    let missing_secrets = match env {
        Some(file) => {
            let set = crate::runner::env_file(file)?;
            plugin
                .manifest
                .secrets
                .keys()
                .filter(|n| !set.iter().any(|(k, v)| k == *n && !v.is_empty()))
                .cloned()
                .collect()
        }
        None => vec![],
    };
    let mut p = PluginPlan {
        path: plugin.path().to_string(),
        entity: plugin.concept.this.to_string(),
        version,
        now: now.into(),
        name: plugin.manifest.name.clone(),
        text: String::new(),
        exfil: plugin.manifest.exfil(),
        added,
        missing_secrets,
    };
    p.text = describe(&p, &plugin.manifest, &modules, env);
    Ok(vec![p])
}

/// The confirmation text: grants, warnings, then every module's source.
fn describe(p: &PluginPlan, m: &Manifest, modules: &BTreeMap<String, String>, env: Option<&std::path::Path>) -> String {
    let code = Code { manifest: m.clone(), modules: modules.clone() };
    describe_code(&p.path, &p.now, &code, &p.added, &p.missing_secrets, env)
}

/// What a person confirms before code runs: the manifest's grants and
/// budget, warnings, grants new since the deployed version, and every module.
pub fn describe_code(
    path: &str,
    now: &str,
    code: &Code,
    added: &[String],
    missing: &[String],
    env: Option<&std::path::Path>,
) -> String {
    let (m, modules) = (&code.manifest, &code.modules);
    let mut t = format!("{path}  (now {now})\n");
    let _ = writeln!(t, "  name:     {}  (api {})", m.name, m.api);
    let hosts = if m.hosts.is_empty() {
        "none".into()
    } else {
        m.hosts.iter().map(|h| format!("https://{h}")).collect::<Vec<_>>().join(", ")
    };
    let _ = writeln!(t, "  network:  {hosts}");
    for (n, h) in &m.secrets {
        let _ = writeln!(t, "  secrets:  {n} → {h}");
    }
    let _ = writeln!(t, "  reads:    {}", m.read.text("the whole vault (including queries)"));
    let _ = writeln!(t, "  writes:   {}", m.write.text("the whole vault"));
    if m.main.is_some() || m.tools.is_empty() {
        let _ = writeln!(t, "  main:     yes");
    }
    for (name, e) in &m.tools {
        let _ = writeln!(t, "  tools:    {}_{name}: {}", m.name, crate::text::truncate(&e.description, 80));
    }
    let l = &m.limits;
    let _ = writeln!(
        t,
        "  limits:   timeout {}, memory {}, {} requests, {} per response",
        l.timeout_text,
        runtime::size_text(l.memory),
        l.requests,
        runtime::size_text(l.response)
    );
    if m.exfil() {
        let _ = writeln!(
            t,
            "  WARNING:  it can read your vault and reach the network: what it reads could be sent to {}",
            m.hosts.join(", ")
        );
    }
    for n in missing {
        let _ =
            writeln!(t, "  missing secret: {n} (not in {})", env.map(|e| e.display().to_string()).unwrap_or_default());
    }
    if !added.is_empty() {
        let _ = writeln!(t, "  new since the deployed version:");
        for a in added {
            let _ = writeln!(t, "    + {a}");
        }
    }
    let sizes: Vec<String> = modules.iter().map(|(path, src)| format!("{path} ({})", byte_text(src.len()))).collect();
    let _ = writeln!(t, "  modules:  {}", sizes.join(", "));
    for (path, src) in modules {
        let _ = writeln!(t, "---- {path}");
        t.push_str(src);
        if !src.ends_with('\n') {
            t.push('\n');
        }
    }
    t
}

fn byte_text(n: usize) -> String {
    if n < 1024 { format!("{n} B") } else { format!("{:.1} KiB", n as f64 / 1024.0) }
}

impl PluginPlan {
    pub fn describe(&self) -> &str {
        &self.text
    }
}

/// Deploy a confirmed plan: refused when the plugin changed since it was
/// shown, or when another deployed plugin has its name.
pub async fn apply(vault: &Vault, plans: &[PluginPlan]) -> Result<Vec<String>> {
    for p in plans {
        let plugin = find(vault, &p.entity).await?;
        let modules = check(vault, &plugin).await?;
        let v = version(&plugin, &modules);
        if v.this.to_string() != p.version {
            return Err(Error::invalid("a plugin changed since you confirmed; deploy again"));
        }
        for other in deployed(vault).await? {
            if other.entity != plugin.concept.this && other.code.manifest.name == plugin.manifest.name {
                return Err(Error::invalid(format!(
                    "a deployed plugin is already named {}; rename one",
                    plugin.manifest.name
                )));
            }
        }
        let builtin = crate::mcp::builtin_tools();
        for tool in plugin.manifest.tools.keys() {
            let n = format!("{}_{tool}", plugin.manifest.name);
            if builtin.contains(&n) {
                return Err(Error::invalid(format!("tool name {n} is taken by a built-in tool")));
            }
        }
        vault.write_unstamped(version_changes(v)).await?;
        save_deploy(vault, &plugin.concept.this, &p.version, true).await?;
    }
    Ok(plans.iter().map(|p| p.path.clone()).collect())
}

/// Stop running a plugin on this device.
pub async fn disable(vault: &Vault, href: &str) -> Result<()> {
    let e = entity_of(vault, href).await?;
    let (version, _) =
        deploy_state(vault, &e).await?.ok_or_else(|| Error::invalid(format!("{href} is not deployed here")))?;
    save_deploy(vault, &e, &version, false).await
}

/// dormant, deployed, disabled, or changed: how `plugin list` shows a plugin.
pub async fn status(vault: &Vault, plugin: &Plugin) -> Result<String> {
    let state = deploy_state(vault, &plugin.concept.this).await?;
    let changed = match &state {
        Some((v, _)) if !v.is_empty() => match check(vault, plugin).await {
            Ok(modules) => version(plugin, &modules).this.to_string() != *v,
            Err(_) => true,
        },
        _ => false,
    };
    let s = match state {
        None => "dormant",
        Some((_, true)) => "deployed",
        Some((_, false)) => "disabled",
    };
    Ok(if changed { format!("{s} (changed)") } else { s.into() })
}

// ---- invocation -------------------------------------------------------------

/// How to invoke a plugin, beyond the entry and input.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The env file's pairs; empty without one.
    pub env: Vec<(String, String)>,
    pub dry_run: bool,
    pub policy: Policy,
    /// `ctx.id`; a fresh uuid when None.
    pub id: Option<String>,
}

/// Invoke the plugin `href` names: its deployed version; or, in a dry run
/// of a plugin not deployed here, the live one, with no network at all.
pub async fn invoke(
    vault: &Vault,
    href: &str,
    entry: &str,
    input: Json,
    caller: Caller,
    opts: Options,
) -> Result<Outcome> {
    let (code, folder, network) = match deployed_one(vault, href).await? {
        Some(d) => (d.code, d.folder, true),
        None if opts.dry_run => {
            let plugin = find(vault, href).await?;
            let modules = check(vault, &plugin).await?;
            (Code { manifest: plugin.manifest, modules }, plugin.folder, false)
        }
        None => {
            let path = match find(vault, href).await {
                Ok(p) => p.path().to_string(),
                Err(_) => href.to_string(),
            };
            return Err(Error::invalid(format!(
                "{path} is not deployed on this device; ask the person to run: dreams plugin deploy {path}"
            )));
        }
    };
    Ok(run(vault, &code, &folder, entry, input, caller, opts, network).await)
}

/// Run frozen code.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    vault: &Vault,
    code: &Code,
    folder: &str,
    entry: &str,
    input: Json,
    caller: Caller,
    opts: Options,
    network: bool,
) -> Outcome {
    let inv = Invocation {
        code,
        folder,
        entry,
        input,
        caller,
        id: opts.id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        vault,
        env: if network { opts.env } else { Vec::new() },
        dry_run: opts.dry_run,
        network,
        policy: opts.policy,
    };
    runtime::invoke(inv).await
}

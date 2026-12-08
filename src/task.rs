//! Scheduled tasks (SPEC §10): notes with the Task concept's attributes
//! that wake an agent every interval, or when the rows of their `when`
//! query change. A task syncs, but runs only where it is deployed.
//!
//! A deploy freezes the task and its runner as **versions**: entities whose
//! id is the hash of their own facts, linked to what they freeze by
//! `dreams.version/source`. The deploy, in the local repository, points
//! at the task version, and the scheduler runs that version, never the
//! live note. An edit marks the task `changed`; the deployed version keeps
//! running until the next deploy. Each run writes a receipt, a Run entity
//! linking the version that ran, which syncs.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use dialog_artifacts::{ArtifactSelector, Changes, Entity, Instruction, Pick, Value};
use dialog_repository::Subscription;
use dialog_repository::schema::EntityExt as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use dialog_query::{Query, Statement};

use crate::concepts::{self, deploy::{self, Schedule}};
use crate::error::{Error, Result};
use crate::notation::{self, MAX_LIMIT};
use crate::concept::{self, Put};
use crate::entity::{self, Facts};
use crate::note;
use crate::plugin;
use crate::runner::{self, Context, Outcome, Runner};
use crate::webhook::{self, Webhook};
use crate::text::truncate_bytes;
use crate::value;
use crate::vault::{self, Body, Vault, assert, now_ms};

pub const RUNNER: &str = "dreams.task/runner";
pub const EVERY: &str = "dreams.task/every";
pub const PROMPT: &str = "dreams.task/prompt";
pub const WHEN: &str = "dreams.task/when";
pub const CWD: &str = "dreams.task/cwd";
pub const SKILLS: &str = "dreams.task/skills";
pub const ENTRY: &str = "dreams.task/entry";
pub const INPUT: &str = "dreams.task/input";
pub const RUN_TASK: &str = "dreams.run/task";
pub const RUN_VERSION: &str = "dreams.run/version";
pub const RUN_ERROR: &str = "dreams.run/error";

/// Agent output above this is cut, and the run records the cut.
pub const MAX_CONTENT_BYTES: usize = 512 * 1024;
/// A scheduler that has not ticked for this long is taken as stopped.
pub const STALE_AFTER_MS: u64 = 5 * 60 * 1000;
/// How often a lease is re-read and re-tried when another process races for it.
const CLAIM_TRIES: u32 = 8;

pub use crate::concepts::Task;

/// Every task in the vault: every member of the Task concept. A deploy's
/// frozen versions have no path, so they are not tasks.
pub async fn entities(vault: &Vault) -> Result<Vec<Entity>> {
    Ok(vault.members(Query::<Task>::default()).await?.into_iter().map(|t| t.this).collect())
}

/// What a task's `runner` links: a command that runs an agent, a webhook,
/// or a plugin.
#[derive(Debug, Clone)]
pub enum Executor {
    Command(Runner),
    Webhook(Webhook),
    Plugin(Box<PluginRun>),
}

/// A plugin a task runs: the manifest's place, and the code that runs,
/// checked, with the version it makes.
#[derive(Debug, Clone)]
pub struct PluginRun {
    pub path: String,
    pub folder: String,
    pub code: plugin::Code,
    pub version: concepts::PluginVersion,
}

impl Executor {
    /// The runner, webhook or plugin `entity`, when it is one. A plugin
    /// that fails its checks is an error.
    pub async fn of(vault: &Vault, entity: &Entity) -> Result<Option<Executor>> {
        if let Some(r) = runner::of(vault, entity).await? {
            return Ok(Some(Executor::Command(r)));
        }
        if let Some(h) = webhook::of(vault, entity).await? {
            return Ok(Some(Executor::Webhook(h)));
        }
        let Some(p) = plugin::of(vault, entity).await? else { return Ok(None) };
        let modules = plugin::check(vault, &p).await?;
        let version = plugin::version(&p, &modules);
        let code = plugin::Code { manifest: p.manifest.clone(), modules };
        Ok(Some(Executor::Plugin(Box::new(PluginRun { path: p.path().to_string(), folder: p.folder, code, version }))))
    }

    pub fn path(&self) -> &str {
        match self {
            Executor::Command(r) => &r.path.0,
            Executor::Webhook(h) => &h.path.0,
            Executor::Plugin(p) => &p.path,
        }
    }

    pub fn timeout(&self) -> &str {
        match self {
            Executor::Command(r) => r.timeout(),
            Executor::Webhook(h) => h.timeout(),
            Executor::Plugin(p) => &p.code.manifest.limits.timeout_text,
        }
    }

    pub fn timeout_secs(&self) -> Result<u64> {
        match self {
            Executor::Command(r) => r.timeout_secs(),
            Executor::Webhook(h) => h.timeout_secs(),
            Executor::Plugin(p) => Ok(p.code.manifest.limits.timeout),
        }
    }

    pub fn check(&self) -> Result<()> {
        match self {
            Executor::Command(r) => r.check(),
            Executor::Webhook(h) => h.check(),
            Executor::Plugin(_) => Ok(()),
        }
    }
}

/// A live task and its runner, and the version they make.
pub struct Loaded {
    pub task: Task,
    pub runner: std::result::Result<Executor, String>,
    /// The task version, and the facts that write it with its runner
    /// version. None when the runner is missing or broken.
    pub version: Option<(Entity, Vec<Instruction>)>,
}

pub async fn load(vault: &Vault, entity: &Entity) -> Result<Loaded> {
    let task = vault.members(Query::<Task> { this: entity.clone().into(), ..Default::default() }).await?;
    let task = task.into_iter().next().ok_or_else(|| Error::not_found(entity.to_string()))?;
    task.check()?;
    let runner = match Executor::of(vault, &task.runner.0).await {
        Ok(Some(r)) => r.check().map(|()| r).map_err(|e| e.to_string()),
        Ok(None) => Err(format!("the runner of {} does not exist, or is not a runner, a webhook or a plugin", task.path.0)),
        Err(e) => Err(e.to_string()),
    };
    let version = runner.as_ref().ok().map(|r| make_version(&task, r));
    Ok(Loaded { task, runner, version })
}

// ---- versions -------------------------------------------------------------

/// Links a version to the task or runner it freezes.
pub const SOURCE: &str = "dreams.version/source";

/// The task version of `task` with `runner`, and the facts that write it
/// and the runner's or webhook's version.
fn make_version(task: &Task, runner: &Executor) -> (Entity, Vec<Instruction>) {
    let mut changes = Changes::new();
    let r = match runner {
        Executor::Command(r) => {
            let v = concepts::RunnerVersion::of(r);
            let id = v.this.clone();
            Statement::assert(v, &mut changes);
            id
        }
        Executor::Webhook(h) => {
            let v = concepts::WebhookVersion::of(h);
            let id = v.this.clone();
            Statement::assert(v, &mut changes);
            id
        }
        Executor::Plugin(p) => {
            let id = p.version.this.clone();
            Statement::assert(p.version.clone(), &mut changes);
            id
        }
    };
    let t = concepts::TaskVersion::of(task, &r);
    let id = t.this.clone();
    Statement::assert(t, &mut changes);
    (id, changes.into_iter().collect())
}

/// The task version `version`, refused when its facts no longer hash to its id.
async fn task_version(vault: &Vault, version: &Entity) -> Result<Option<concepts::TaskVersion>> {
    let found = vault.members(Query::<concepts::TaskVersion> { this: version.clone().into(), ..Default::default() }).await?;
    Ok(found.into_iter().find(concepts::TaskVersion::intact))
}

/// The task and runner (or webhook) a version froze, with the live task's
/// entity, path and title, so runs keep its session and receipt folder,
/// and the live runner's. A deleted runner stops the version too.
async fn load_version(vault: &Vault, version: &Entity, live: &Task) -> Result<(Task, Executor)> {
    let altered = || Error::invalid(format!("version {version} is missing or was altered; deploy again"));
    let v = task_version(vault, version).await?.ok_or_else(altered)?;
    let this = || v.runner.0.clone().into();
    let r = vault.members(Query::<concepts::RunnerVersion> { this: this(), ..Default::default() }).await?;
    let runner = match r.into_iter().find(concepts::RunnerVersion::intact) {
        Some(r) => {
            let source = runner::of(vault, &r.source.0).await?.ok_or_else(|| Error::invalid("its runner was deleted"))?;
            Executor::Command(Runner { command: r.command, timeout: r.timeout, ..source })
        }
        None => {
            let h = vault.members(Query::<concepts::WebhookVersion> { this: this(), ..Default::default() }).await?;
            match h.into_iter().find(concepts::WebhookVersion::intact) {
                Some(h) => {
                    let source = webhook::of(vault, &h.source.0).await?.ok_or_else(|| Error::invalid("its webhook was deleted"))?;
                    Executor::Webhook(Webhook { url: h.url, method: h.method, header: h.header, body: h.body, timeout: h.timeout, ..source })
                }
                None => {
                    let version = plugin::load_version(vault, &v.runner.0).await.map_err(|_| altered())?;
                    // The live task's runner is the plugin's manifest: its folder is where the plugin lives now.
                    let path = vault.values(&live.runner.0, note::PATH).await?.first().and_then(value::text).map(str::to_string);
                    let (path, folder) = path
                        .and_then(|p| plugin::folder_of(&p).map(|f| (p, f)))
                        .ok_or_else(|| Error::invalid("its plugin was deleted"))?;
                    Executor::Plugin(Box::new(PluginRun { path, folder, code: plugin::Code::of(&version)?, version }))
                }
            }
        }
    };
    let task = Task {
        this: live.this.clone(),
        path: live.path.clone(),
        title: live.title.clone(),
        runner: v.runner,
        every: v.every,
        prompt: v.prompt,
        when: v.when,
        cwd: v.cwd,
        skills: v.skills,
        entry: v.entry,
        input: v.input,
    };
    task.check()?;
    runner.check()?;
    Ok((task, runner))
}

// ---- deploy state (local repository) -----------------------------------

const LAST_TICK: &str = "dreams.scheduler/last-tick";

/// This device's schedule for one task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct State {
    /// The task version this device runs; empty before a deploy.
    pub version: String,
    pub enabled: bool,
    /// Unix ms. The schedule counts from here until the first run.
    pub enabled_at: u64,
    /// Unix ms when the last run started; 0 before the first.
    pub last_run: u64,
    /// Unix ms; a run holds the task until then.
    pub lease_until: u64,
    /// The next tick fires the task, whatever its schedule says.
    pub requested: bool,
    /// The `when` query's rows at the last run.
    #[serde(skip)]
    pub rows: Vec<Json>,
    /// The DID the task's runs write as.
    #[serde(skip)]
    pub session: String,
    /// The run in progress: what to record when its receipt exists.
    #[serde(skip)]
    pub pending: Option<Pending>,
    /// Runs in a row that failed. A failed run keeps its rows for the next
    /// one; the `MAX_ATTEMPTS`th gives up on them.
    pub failures: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub run: String,
    pub started: u64,
    pub rows: Vec<Json>,
}

pub async fn state(vault: &Vault, task: &Entity) -> Result<Option<State>> {
    let query = Query::<Schedule> { this: deploy::entity(task).into(), ..Default::default() };
    vault.local_members(query).await?.pop().map(Schedule::state).transpose()
}

/// Every fact of `s`, as assertions.
fn state_changes(task: &Entity, s: &State) -> Result<Vec<Instruction>> {
    let mut changes = Changes::new();
    Statement::assert(Schedule::new(task, s)?, &mut changes);
    Ok(changes.into_iter().collect())
}

async fn save(vault: &Vault, task: &Entity, s: &State) -> Result<()> {
    vault.write_local(state_changes(task, s)?).await
}

// ---- deploy -------------------------------------------------------------

/// One task to deploy: exactly what will run, for a person to confirm.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Deploy {
    pub path: String,
    pub entity: String,
    /// The task version a deploy freezes: the id of exactly what is shown.
    pub version: String,
    pub runner: String,
    /// A runner's argv; empty for a webhook.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// A webhook's request, as written: `$VARS` unexpanded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook: Option<Request>,
    /// A plugin's entry, input, grants and code, as a person confirms them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    pub every: String,
    pub when: Option<String>,
    pub prompt: Option<String>,
    pub cwd: Option<String>,
    /// The skills its agent gets; None for every skill.
    pub skills: Option<Vec<String>>,
    pub timeout: String,
    /// What is deployed now: dormant, deployed, disabled, or changed (another version is deployed).
    pub now: String,
}

/// A webhook's request, as a deploy shows it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Request {
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl Deploy {
    /// The text a person confirms.
    pub fn describe(&self) -> String {
        let mut text = format!("{}  (now {})\n", self.path, self.now);
        let _ = writeln!(text, "  every:   {}", self.every);
        if let Some(w) = &self.when {
            let _ = writeln!(text, "  when:    {}", w.replace('\n', " "));
        }
        let _ = writeln!(text, "  runner:  {}", self.runner);
        match &self.webhook {
            _ if self.plugin.is_some() => {
                for line in self.plugin.iter().flat_map(|p| p.lines()) {
                    let _ = writeln!(text, "  | {line}");
                }
            }
            Some(w) => {
                let _ = writeln!(text, "  request: {} {}", w.method, w.url);
                if let Some(h) = &w.header {
                    let _ = writeln!(text, "  headers: {h}");
                }
                if let Some(b) = &w.body {
                    let _ = writeln!(text, "  body:    {b}");
                }
            }
            None => {
                let _ = writeln!(text, "  command: {}", self.command.join(" "));
            }
        }
        let _ = writeln!(text, "  cwd:     {}", self.cwd.as_deref().unwrap_or("workspace (default)"));
        if self.webhook.is_none() && self.plugin.is_none() {
            let _ = writeln!(text, "  skills:  {}", self.skills.as_ref().map_or("all".into(), |s| s.join(", ")));
        }
        let _ = writeln!(text, "  timeout: {}", self.timeout);
        if let Some(prompt) = &self.prompt {
            text.push_str("  prompt:\n");
            for line in prompt.lines() {
                let _ = writeln!(text, "    {line}");
            }
        }
        text
    }
}

/// dormant (never deployed here), deployed, or disabled.
fn status(state: Option<&State>) -> &'static str {
    match state {
        None => "dormant",
        Some(s) if s.version.is_empty() => "dormant",
        Some(s) if s.enabled => "deployed",
        Some(_) => "disabled",
    }
}

/// Whether the live task makes a version other than the deployed one.
fn changed(state: Option<&State>, live: Option<&str>) -> bool {
    state.is_some_and(|s| !s.version.is_empty() && live != Some(s.version.as_str()))
}

/// What a deploy would change: one task, or every task that is not
/// deployed and enabled as it is now.
pub async fn plan(vault: &Vault, href: Option<&str>) -> Result<Vec<Deploy>> {
    let entities = match href {
        Some(h) => vec![entity::resolve(vault, h).await?],
        None => entities(vault).await?,
    };
    let mut out = Vec::new();
    for entity in entities {
        let Loaded { task, runner, version } = load(vault, &entity).await?;
        let runner = runner.map_err(Error::invalid)?;
        let version = version.map(|(v, _)| v.to_string()).unwrap_or_default();
        let current = state(vault, &entity).await?;
        if current.as_ref().is_some_and(|s| s.enabled && s.version == version) {
            continue;
        }
        if let Some(when) = &task.when {
            notation::parse(&Json::String(when.0.clone()))?;
        }
        let now = if changed(current.as_ref(), Some(&version)) { "changed" } else { status(current.as_ref()) };
        let skills = task.skills()?;
        let plugin = match &runner {
            Executor::Plugin(p) => {
                let mut t = format!("entry:    {}\n", task.entry());
                if let Some(i) = &task.input {
                    let _ = writeln!(t, "input:    {}", i.0);
                }
                t.push_str(&plugin::describe_code(&p.path, "frozen with this task", &p.code, &[], &[], None));
                Some(t)
            }
            _ => None,
        };
        out.push(Deploy {
            path: task.path.0,
            entity: entity.to_string(),
            now: now.into(),
            version,
            command: match &runner {
                Executor::Command(r) => r.argv()?,
                Executor::Webhook(_) | Executor::Plugin(_) => Vec::new(),
            },
            plugin,
            webhook: match &runner {
                Executor::Webhook(h) => Some(Request {
                    method: h.method().to_string(),
                    url: h.url.0.clone(),
                    header: h.header.as_ref().map(|x| x.0.clone()),
                    body: h.body.as_ref().map(|x| x.0.clone()),
                }),
                Executor::Command(_) | Executor::Plugin(_) => None,
            },
            timeout: runner.timeout().to_string(),
            skills,
            runner: runner.path().to_string(),
            every: task.every.0,
            when: task.when.map(|w| w.0),
            prompt: task.prompt.map(|p| p.0),
            cwd: task.cwd.map(|c| c.0),
        });
    }
    Ok(out)
}

/// Whether every task in `plan` still makes the version shown.
pub async fn is_current(vault: &Vault, plan: &[Deploy]) -> Result<bool> {
    for d in plan {
        match load(vault, &value::entity(&d.entity)?).await {
            Ok(l) if l.version.as_ref().is_some_and(|(v, _)| v.to_string() == d.version) => {}
            Ok(_) | Err(Error::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Deploy a confirmed plan: write each version to the vault, and point
/// this device's deploy at it. Fails when a task or runner changed since
/// the plan was made. A first deploy starts the schedule now, and takes
/// the `when` query's current rows as seen, so it does not fire on
/// history; a redeploy keeps the rows unless `when` changed.
pub async fn apply(vault: &Vault, plan: &[Deploy]) -> Result<Vec<String>> {
    if !is_current(vault, plan).await? {
        return Err(Error::invalid("a task or runner changed since you confirmed; deploy again"));
    }
    for d in plan {
        let entity = value::entity(&d.entity)?;
        if let Some((_, facts)) = load(vault, &entity).await?.version {
            vault.write_unstamped(facts).await?;
        }
        let mut s = state(vault, &entity).await?.unwrap_or(State { enabled_at: now_ms(), ..Default::default() });
        let old_when = match value::entity(&s.version) {
            Ok(v) if !s.version.is_empty() => task_version(vault, &v).await?.and_then(|v| v.when.map(|w| w.0)),
            _ => None,
        };
        if s.version.is_empty() || old_when != d.when {
            s.rows = match &d.when {
                Some(w) => rows(vault, w).await?,
                None => Vec::new(),
            };
        }
        s.version = d.version.clone();
        s.enabled = true;
        save(vault, &entity, &s).await?;
    }
    Ok(plan.iter().map(|d| d.path.clone()).collect())
}

/// Stop running a task on this device. It keeps its rows.
pub async fn disable(vault: &Vault, href: &str) -> Result<()> {
    let entity = entity::resolve(vault, href).await?;
    let mut s = state(vault, &entity).await?.ok_or_else(|| Error::invalid(format!("{href} is not deployed here")))?;
    s.enabled = false;
    save(vault, &entity, &s).await
}

/// Ask the scheduler to fire a deployed task on its next tick.
pub async fn request_run(vault: &Vault, href: &str) -> Result<()> {
    let entity = entity::resolve(vault, href).await?;
    let mut s = state(vault, &entity)
        .await?
        .filter(|s| s.enabled)
        .ok_or_else(|| Error::invalid(format!("{href} is not deployed here; deploy it first")))?;
    s.requested = true;
    save(vault, &entity, &s).await
}

// ---- evaluation -----------------------------------------------------------

/// A `when` query's rows, sorted so that two runs compare.
/// `when`'s rows now, run once.
async fn rows(vault: &Vault, when: &str) -> Result<Vec<Json>> {
    let rows = notation::query(vault, &Json::String(when.into()), MAX_LIMIT).await?;
    Ok(sorted(rows))
}

fn sorted(rows: Vec<notation::Row>) -> Vec<Json> {
    let mut rows: Vec<Json> = rows.into_iter().map(Json::Object).collect();
    rows.sort_by_key(|r| r.to_string());
    rows
}

/// The `when` queries the scheduler keeps standing: one Dialog
/// subscription per task. A poll that finds no write touching what a query
/// reads reuses its rows; a fresh `Watches` runs every query in full.
#[derive(Default)]
pub struct Watches(HashMap<Entity, Watch>);

struct Watch {
    when: String,
    plan: notation::Plan,
    sub: Subscription<Body>,
    rows: Vec<Json>,
}

impl Watches {
    async fn rows(&mut self, vault: &Vault, task: &Entity, when: &str) -> Result<Vec<Json>> {
        if self.0.get(task).is_none_or(|w| w.when != when) {
            let (plan, rule) = notation::prepare(vault, &Json::String(when.into())).await?;
            let watch = Watch { when: when.into(), plan, sub: vault.subscribe(rule), rows: Vec::new() };
            self.0.insert(task.clone(), watch);
        }
        let w = self.0.get_mut(task).expect("inserted above");
        let moved = tokio::time::timeout(notation::TIMEOUT, vault.poll(&mut w.sub)).await.map_err(|_| notation::too_long());
        if moved.and_then(|m| m).inspect_err(|_| {
            self.0.remove(task);
        })? {
            let w = self.0.get_mut(task).expect("kept");
            let matches = w.sub.results().iter().map(|s| s.row.clone()).collect();
            w.rows = sorted(notation::finish(&w.plan, matches, MAX_LIMIT).await?);
        }
        Ok(self.0[task].rows.clone())
    }
}

/// Everything `task list` shows and `tick` decides on.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Evaluation {
    pub path: String,
    pub entity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// dormant (never deployed here), deployed, or disabled.
    pub status: String,
    /// The task or its runner was edited since the deploy. The deployed
    /// version keeps running; the edit runs after the next deploy.
    pub changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    pub running: bool,
    /// The interval has passed since the last run.
    pub time_due: bool,
    /// The next tick fires it.
    pub due: bool,
    /// Rows of the `when` query that appeared since the last run.
    pub added: Vec<Json>,
    /// Rows that went away.
    pub removed: Vec<Json>,
    /// Why it cannot run: its runner or its query.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip)]
    #[schemars(skip)]
    pub task: Option<Task>,
    #[serde(skip)]
    #[schemars(skip)]
    pub runner: Option<Executor>,
    /// The task version that runs: the deployed one, or for a task not
    /// deployed here, the one the live task makes. Empty without a runner.
    #[serde(skip)]
    #[schemars(skip)]
    pub version: String,
    /// `version` is stored already; else firing writes it first.
    #[serde(skip)]
    #[schemars(skip)]
    pub stored: bool,
    /// The query's rows now, when they were read: the next `rows` once a run finishes.
    #[serde(skip)]
    #[schemars(skip)]
    pub rows: Option<Vec<Json>>,
}

/// Whether any entity in `row` was last written by `session`.
async fn written_by(vault: &Vault, row: &Json, session: &str) -> Result<bool> {
    for v in row.as_object().into_iter().flat_map(|r| r.values()) {
        if let Some(s) = v.as_str()
            && s.starts_with("did:")
            && let Ok(e) = value::entity(s)
            && vault.values(&e, vault::BY).await?.iter().any(|b| value::text(b) == Some(session))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn evaluate(vault: &Vault, entity: &Entity, now: u64) -> Result<Evaluation> {
    evaluate_with(vault, &mut Watches::default(), entity, now).await
}

async fn evaluate_with(vault: &Vault, watches: &mut Watches, entity: &Entity, now: u64) -> Result<Evaluation> {
    let note = entity::load(vault, entity).await?;
    if note.facts.is_empty() {
        return Err(Error::not_found(entity.to_string()));
    }
    let state = state(vault, entity).await?;
    let live = load(vault, entity).await;
    let live_version = live.as_ref().ok().and_then(|l| l.version.as_ref()).map(|(v, _)| v.to_string());
    let deployed = state.as_ref().map(|s| s.version.clone()).filter(|v| !v.is_empty());
    // A deployed task runs its version; any other runs as it is now.
    let (run, version, stored) = match &deployed {
        Some(v) => {
            let run = match (value::entity(v), &live) {
                (Ok(e), Ok(l)) => load_version(vault, &e, &l.task).await,
                (Err(e), _) => Err(e),
                (_, Err(e)) => Err(Error::invalid(e.to_string())),
            };
            (run.map_err(|e| e.to_string()), v.clone(), true)
        }
        None => {
            let run = match &live {
                Ok(l) => l.runner.clone().map(|r| (l.task.clone(), r)),
                Err(e) => Err(e.to_string()),
            };
            (run, live_version.clone().unwrap_or_default(), false)
        }
    };
    let mut error = run.as_ref().err().cloned();
    let (task, runner) = match run {
        Ok((t, r)) => (Some(t), Some(r)),
        Err(_) => (live.as_ref().ok().map(|l| l.task.clone()), None),
    };
    let status = status(state.as_ref());
    let (mut running, mut time_due, mut due) = (false, false, false);
    let (mut added, mut removed, mut rows_now) = (Vec::new(), Vec::new(), None);
    if let (Some(s), Some(task)) = (&state, &task) {
        running = s.lease_until > now;
        let since = if s.last_run > 0 { s.last_run } else { s.enabled_at };
        time_due = now.saturating_sub(since) >= task.every_secs()? * 1000;
        let mut changed = true;
        if let Some(when) = task.when.as_ref().map(|w| w.0.as_str())
            && status == "deployed"
            && error.is_none()
            && (time_due || s.requested)
        {
            match watches.rows(vault, entity, when).await {
                Ok(now_rows) => {
                    for r in now_rows.iter().filter(|r| !s.rows.contains(r)) {
                        if s.session.is_empty() || !written_by(vault, r, &s.session).await? {
                            added.push(r.clone());
                        }
                    }
                    for r in s.rows.iter().filter(|r| !now_rows.contains(r)) {
                        if s.session.is_empty() || !written_by(vault, r, &s.session).await? {
                            removed.push(r.clone());
                        }
                    }
                    changed = !added.is_empty() || !removed.is_empty();
                    rows_now = Some(now_rows);
                }
                Err(e) => error = Some(format!("the when query failed: {e}")),
            }
        }
        due = status == "deployed" && !running && error.is_none() && (s.requested || (time_due && changed));
    }
    Ok(Evaluation {
        path: note.path().unwrap_or_default().into(),
        entity: entity.to_string(),
        title: note.text(note::TITLE).map(str::to_string),
        status: status.into(),
        changed: changed(state.as_ref(), live_version.as_deref()),
        state,
        running,
        time_due,
        due,
        added,
        removed,
        error,
        task,
        runner,
        version,
        stored,
        rows: rows_now,
    })
}

/// The prompt as the agent receives it: the task's text, then, for a task
/// with `when`, the rows that changed.
pub fn prompt_text(eval: &Evaluation) -> String {
    let Some(task) = &eval.task else { return String::new() };
    let mut text = task.prompt.as_ref().map(|p| p.0.clone()).unwrap_or_default();
    if task.when.is_none() {
        return text;
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("\n---\nChanged since last run:\n");
    for r in &eval.added {
        let _ = writeln!(text, "+ {r}");
    }
    for r in &eval.removed {
        let _ = writeln!(text, "- {r}");
    }
    text
}

// ---- firing -------------------------------------------------------------

/// The result of one firing.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Fired {
    pub task: String,
    pub run: String,
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Take the lease: a compare-and-swap on the local repository. `None` when
/// another process holds it, or ran the task since `eval`. `force` takes
/// it anyway. A task with no state gets a disabled one, so a manual run of
/// a dormant task does not start its schedule.
async fn claim(vault: &Vault, eval: &Evaluation, task: &Task, now: u64, force: bool) -> Result<Option<Pending>> {
    // A webhook or plugin runs once per new row: the lease covers each.
    let times = match &eval.runner {
        Some(Executor::Webhook(_) | Executor::Plugin(_)) => eval.added.len().max(1) as u64,
        _ => 1,
    };
    let lease = eval.runner.as_ref().map_or(Ok(0), Executor::timeout_secs)? * times * 1000 + 60_000;
    for _ in 0..CLAIM_TRIES {
        let current = state(vault, &task.this).await?;
        let mut s = current.clone().unwrap_or(State { enabled_at: now, ..Default::default() });
        let seen = eval.state.as_ref().map_or(0, |s| s.last_run);
        if !force && (s.lease_until > now || s.last_run != seen) {
            return Ok(None);
        }
        let pending = Pending {
            run: format!("{}{}.md", task.runs_prefix(), uuid::Uuid::now_v7()),
            started: now,
            rows: eval.rows.clone().unwrap_or_else(|| s.rows.clone()),
        };
        s.lease_until = now + lease;
        s.requested = false;
        s.pending = Some(pending.clone());
        if vault.swap_local(state_changes(&task.this, &s)?).await? {
            return Ok(Some(pending));
        }
    }
    Ok(None)
}

/// How many runs in a row may fail before the last gives up on the rows
/// it was sent: its receipt is tagged `dead-letter` and lists them.
pub const MAX_ATTEMPTS: u64 = 3;
pub const DEAD_LETTER: &str = "dead-letter";

/// How a run ended, for its schedule.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ended {
    /// It worked: its rows are seen.
    Ok,
    /// It failed: its rows stay unseen, so the next run gets them again.
    Failed,
    /// It failed `MAX_ATTEMPTS` times: its rows are seen, and its receipt is a dead letter.
    Dead,
}

/// Record a finished run in the local repository, and release the lease.
/// A run that worked or gave up makes its rows the ones seen; one that
/// failed leaves them, so the next run is sent them again. A webhook or
/// plugin delivers row by row: a failed run of one also sees the rows it
/// delivered, and the rows that went away, so only the rest come back.
async fn settle(vault: &Vault, task: &Entity, pending: &Pending, session: Option<String>, ended: Ended, delivered: Option<&[Json]>) -> Result<()> {
    let mut s = state(vault, task).await?.unwrap_or_default();
    s.last_run = pending.started;
    if ended == Ended::Failed {
        s.failures += 1;
        if let Some(delivered) = delivered {
            let mut rows: Vec<Json> = s.rows.iter().filter(|r| pending.rows.contains(r)).cloned().collect();
            rows.extend(delivered.iter().filter(|r| !rows.contains(r)).cloned().collect::<Vec<_>>());
            s.rows = rows;
        }
    } else {
        s.rows = pending.rows.clone();
        s.failures = 0;
    }
    s.lease_until = 0;
    s.pending = None;
    if let Some(session) = session {
        s.session = session;
    }
    save(vault, task, &s).await
}

/// Run a runner's command: its last message, why it failed, and its exit code.
async fn run_command(
    vault: &Vault,
    eval: &Evaluation,
    task: &Task,
    r: &Runner,
    run: &str,
    env: Option<&std::path::Path>,
) -> Result<(String, Vec<String>, Option<i32>)> {
    let context = task.this.to_string();
    // The agent's tools run plugins with the daemon's secrets.
    let env_file = env.map(std::path::absolute).transpose()?;
    let ctx = Context::new(&vault.dir, &task.path.0, run, &context, task.skills()?, env_file)?;
    ctx.write_skills(&crate::skill::list(vault).await?)?;
    let cwd = runner::work_dir(&vault.dir, task.cwd.as_ref().map(|c| c.0.as_str()));
    let (outcome, timeout) = match std::fs::create_dir_all(&cwd) {
        Err(e) => (Outcome::failed(format!("creating {}: {e}", cwd.display())), Duration::ZERO),
        Ok(()) => match (r.timeout_secs(), r.argv()) {
            (Ok(secs), Ok(argv)) => {
                let timeout = Duration::from_secs(secs);
                (runner::spawn(&ctx.resolve(&argv), &ctx.env(), &cwd, &prompt_text(eval), timeout).await, timeout)
            }
            (Err(e), _) | (_, Err(e)) => (Outcome::failed(e.to_string()), Duration::ZERO),
        },
    };
    let (content, cut) = truncate_bytes(&runner::last_message(&ctx.out, &outcome.stdout), MAX_CONTENT_BYTES);
    ctx.clean();
    let mut errors = outcome.failures(timeout);
    if cut {
        errors.push(format!("output truncated to {MAX_CONTENT_BYTES} bytes"));
    }
    Ok((content, errors, outcome.exit_code))
}

/// Make a webhook's requests: one per row the `when` query gained, or one
/// for a task without `when`. Each body is filled from the row's columns,
/// then `task`, `run` and `prompt`.
async fn run_webhook(eval: &Evaluation, task: &Task, hook: &Webhook, run: &str, env: Option<&std::path::Path>) -> (String, Vec<String>, Vec<Json>) {
    let env = match env.map(runner::env_file).transpose() {
        Ok(env) => env.unwrap_or_default(),
        Err(e) => return (String::new(), vec![e.to_string()], vec![]),
    };
    let mut base = Map::new();
    base.insert("task".into(), json!(task.path.0));
    base.insert("run".into(), json!(run));
    base.insert("prompt".into(), json!(task.prompt.as_ref().map(|p| p.0.as_str()).unwrap_or_default()));
    let with_base = |row: &Json| {
        let mut vars = row.as_object().cloned().unwrap_or_default();
        vars.extend(base.clone());
        vars
    };
    let requests = match &task.when {
        Some(_) => eval.added.iter().map(with_base).collect(),
        None => vec![base.clone()],
    };
    let sent = webhook::send(hook, requests, &env).await;
    let delivered = if task.when.is_some() { eval.added.iter().take(sent.delivered).cloned().collect() } else { vec![] };
    let (content, cut) = truncate_bytes(sent.content.as_bytes(), MAX_CONTENT_BYTES);
    let mut errors: Vec<String> = sent.error.into_iter().collect();
    if cut {
        errors.push(format!("output truncated to {MAX_CONTENT_BYTES} bytes"));
    }
    (content, errors, delivered)
}

/// Invoke a plugin: once per row the `when` query gained, its input filled
/// from the row's columns, then `task` and `run`; or once, with the task's
/// input, for a task without `when`. A failed row doesn't stop the rest.
/// It writes as `agent`, the task's own session, so its writes don't wake it.
async fn run_plugin(agent: &Vault, eval: &Evaluation, task: &Task, p: &PluginRun, run: &str, env: Option<&std::path::Path>) -> (String, Vec<String>, Vec<Json>) {
    let (env, template) = match (env.map(runner::env_file).transpose(), task.input()) {
        (Ok(env), Ok(t)) => (env.unwrap_or_default(), t),
        (Err(e), _) | (_, Err(e)) => return (String::new(), vec![e.to_string()], vec![]),
    };
    let mut base = Map::new();
    base.insert("task".into(), json!(task.path.0));
    base.insert("run".into(), json!(run));
    let calls: Vec<(Option<&Json>, Json)> = match &task.when {
        Some(_) => eval
            .added
            .iter()
            .map(|row| {
                let mut vars = row.as_object().cloned().unwrap_or_default();
                vars.extend(base.clone());
                (Some(row), webhook::fill(&template, &vars))
            })
            .collect(),
        None => vec![(None, template)],
    };
    let (mut content, mut errors, mut delivered) = (String::new(), Vec::new(), Vec::new());
    if calls.is_empty() {
        content.push_str("Nothing to invoke.\n");
    }
    for (i, (row, input)) in calls.into_iter().enumerate() {
        let _ = writeln!(content, "→ {} {input}", task.entry());
        let opts = plugin::Options { env: env.clone(), id: Some(format!("{run}#{i}")), ..Default::default() };
        let o = plugin::run(agent, &p.code, &p.folder, task.entry(), input, plugin::Caller::Task, opts, true).await;
        for line in &o.logs {
            let _ = writeln!(content, "  {line}");
        }
        match (o.output, o.error) {
            (_, Some(e)) => {
                let _ = writeln!(content, "✗ {e}");
                errors.push(if row.is_some() { format!("row {i}: {e}") } else { e });
            }
            (out, None) => {
                let _ = writeln!(content, "← {}", out.unwrap_or_default());
                delivered.extend(row.cloned());
            }
        }
    }
    let (content, cut) = truncate_bytes(content.as_bytes(), MAX_CONTENT_BYTES);
    if cut {
        errors.push(format!("output truncated to {MAX_CONTENT_BYTES} bytes"));
    }
    (content, errors, delivered)
}

/// Claim, run, record. `None` when another process claimed the task
/// first. Every failure after the claim lands in the receipt's `error`.
/// `env` is the env file a webhook's `$VARS` come from; agents never see it.
pub async fn fire(vault: &Vault, eval: &Evaluation, now: u64, force: bool, env: Option<&std::path::Path>) -> Result<Option<Fired>> {
    let task = eval.task.as_ref().ok_or_else(|| Error::invalid(eval.error.clone().unwrap_or_default()))?;
    let Some(pending) = claim(vault, eval, task, now, force).await? else {
        return Ok(None);
    };
    // A task not deployed here runs as it is now: store that version, so
    // the receipt can link it.
    if !eval.stored
        && let Ok(Loaded { version: Some((v, facts)), .. }) = load(vault, &task.this).await
        && v.to_string() == eval.version
    {
        vault.write_unstamped(facts).await?;
    }
    // The run writes as the task's own session, so its writes don't wake it.
    let agent = Vault::open_as(&vault.dir, &task.this.to_string()).await?;
    // Webhooks and plugins deliver row by row: `delivered` is the rows that went.
    let (mut content, errors, exit_code, delivered) = match &eval.runner {
        None => (String::new(), vec![eval.error.clone().unwrap_or_default()], None, None),
        Some(Executor::Command(r)) => {
            let (content, errors, code) = run_command(vault, eval, task, r, &pending.run, env).await?;
            (content, errors, code, None)
        }
        Some(Executor::Webhook(h)) => {
            let (content, errors, delivered) = run_webhook(eval, task, h, &pending.run, env).await;
            (content, errors, None, Some(delivered))
        }
        Some(Executor::Plugin(p)) => {
            let (content, errors, delivered) = run_plugin(&agent, eval, task, p, &pending.run, env).await;
            (content, errors, None, Some(delivered))
        }
    };
    let error = (!errors.is_empty()).then(|| errors.join("; "));
    let failures = state(vault, &task.this).await?.map_or(0, |s| s.failures);
    let ended = match &error {
        None => Ended::Ok,
        Some(_) if task.when.is_some() && failures + 1 >= MAX_ATTEMPTS => Ended::Dead,
        Some(_) => Ended::Failed,
    };
    let mut tags = vec!["run"];
    if ended == Ended::Dead {
        tags.push(DEAD_LETTER);
        let _ = write!(content, "\n\n---\nNot delivered, after {MAX_ATTEMPTS} attempts:\n");
        for r in eval.added.iter().filter(|r| !delivered.as_ref().is_some_and(|d| d.contains(r))) {
            let _ = writeln!(content, "+ {r}");
        }
        // A webhook or plugin is sent nothing for a row that went away.
        for r in eval.removed.iter().filter(|_| delivered.is_none()) {
            let _ = writeln!(content, "- {r}");
        }
    }
    let mut fields = Map::new();
    fields.insert("task".into(), json!(task.this.to_string()));
    if !eval.version.is_empty() {
        fields.insert("version".into(), json!(eval.version));
    }
    fields.insert("peer".into(), json!(vault.session()));
    fields.insert("started".into(), json!(pending.started));
    fields.insert("finished".into(), json!(now_ms()));
    fields.insert("exit-code".into(), json!(exit_code));
    fields.insert("error".into(), json!(error));
    fields.insert("protected".into(), json!(true));
    fields.insert("title".into(), json!(format!("{} run", task.title.as_ref().map_or(&task.path.0, |t| &t.0))));
    fields.insert("content".into(), json!(content));
    fields.insert("tag".into(), json!(tags));
    let receipt = Put { path: Some(pending.run.clone()), fields, ..Default::default() };
    concept::put(&agent, "run", receipt, true).await?;
    settle(vault, &task.this, &pending, Some(agent.session()), ended, delivered.as_deref()).await?;
    Ok(Some(Fired { task: task.path.0.clone(), run: pending.run, exit_code, error }))
}

/// Finish runs whose receipt was written before a crash: the next tick
/// settles them as the receipt says, without running again.
async fn recover(vault: &Vault, entity: &Entity) -> Result<()> {
    if let Some(s) = state(vault, entity).await?
        && let Some(p) = &s.pending
        && let Some(receipt) = entity::find(vault, &p.run).await?
    {
        let receipt = entity::load(vault, &receipt).await?;
        let ended = match receipt.text(RUN_ERROR) {
            None | Some("") => Ended::Ok,
            Some(_) if receipt.texts(note::TAG).iter().any(|t| t == DEAD_LETTER) => Ended::Dead,
            Some(_) => Ended::Failed,
        };
        settle(vault, entity, p, None, ended, None).await?;
    }
    Ok(())
}

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct TickReport {
    pub fired: Vec<Fired>,
    /// Due tasks another process claimed first.
    pub skipped: Vec<String>,
    /// Tasks whose firing failed before a receipt could record it.
    pub errors: Vec<(String, String)>,
}

/// One pass over every task. Sequential; one failure never stops the others.
pub async fn tick(vault: &Vault) -> Result<TickReport> {
    tick_with(vault, &mut Watches::default(), None).await
}

/// `tick`, keeping the `when` queries standing in `watches` between ticks,
/// with webhooks' `$VARS` from the env file `env`.
pub async fn tick_with(vault: &Vault, watches: &mut Watches, env: Option<&std::path::Path>) -> Result<TickReport> {
    let mut report = TickReport::default();
    let now = now_ms();
    for entity in entities(vault).await? {
        recover(vault, &entity).await?;
        let eval = match evaluate_with(vault, watches, &entity, now).await {
            Ok(e) if e.due => e,
            Ok(_) => continue,
            Err(e) => {
                report.errors.push((entity.to_string(), e.to_string()));
                continue;
            }
        };
        match fire(vault, &eval, now, false, env).await {
            Ok(Some(f)) => report.fired.push(f),
            Ok(None) => report.skipped.push(eval.path.clone()),
            Err(e) => report.errors.push((eval.path.clone(), e.to_string())),
        }
    }
    let of = Entity::of(&("dreams", "scheduler"));
    vault.write_local(vec![assert(&of, LAST_TICK, Value::UnsignedInt(now_ms().into()), Pick::Last)?]).await?;
    Ok(report)
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Scheduler {
    /// Unix ms of the last tick on this device; absent when it never ticked.
    pub last_tick: Option<u64>,
    /// No tick in five minutes: deployed tasks do not fire.
    pub stale: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskList {
    pub tasks: Vec<Evaluation>,
    pub scheduler: Scheduler,
}

pub async fn scheduler(vault: &Vault) -> Result<Scheduler> {
    let of = Entity::of(&("dreams", "scheduler"));
    let claims = vault.local_claims(ArtifactSelector::new().of(of).the(vault::relation(LAST_TICK)?)).await?;
    let last_tick = claims.first().and_then(|a| value::natural(&a.is));
    Ok(Scheduler { last_tick, stale: last_tick.is_none_or(|t| now_ms().saturating_sub(t) > STALE_AFTER_MS) })
}

/// Every task, evaluated now, with the scheduler's status.
pub async fn list(vault: &Vault) -> Result<TaskList> {
    let now = now_ms();
    let mut tasks = Vec::new();
    for entity in entities(vault).await? {
        tasks.push(evaluate(vault, &entity, now).await?);
    }
    tasks.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(TaskList { tasks, scheduler: scheduler(vault).await? })
}

/// The receipts of a task, newest first.
pub async fn runs(vault: &Vault, href: &str) -> Result<Vec<Facts>> {
    let entity = entity::resolve(vault, href).await?;
    let mut out = Vec::new();
    for run in vault.members(Query::<concepts::Run> { task: entity.into(), ..Default::default() }).await? {
        out.push(entity::load(vault, &run.this).await?);
    }
    out.sort_by_key(|n| std::cmp::Reverse(n.path().unwrap_or_default().to_string()));
    Ok(out)
}


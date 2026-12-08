//! This device's schedule for one task: the Schedule concept. It lives in
//! the local repository, so it never syncs and agents never see it.

use dialog_query::{Attribute, Concept, Entity};
use dialog_repository::schema::EntityExt as _;

use crate::error::Result;
use crate::task::State;

/// The task this schedule is for
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Task(pub Entity);

/// The task version this device runs
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Version(pub String);

/// Whether the task runs on this device
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Enabled(pub bool);

/// Unix ms; the schedule counts from here until the first run
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct EnabledAt(pub u64);

/// Unix ms when the last run started
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct LastRun(pub u64);

/// Unix ms; a run holds the task until then
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct LeaseUntil(pub u64);

/// The next tick fires the task, whatever its schedule says
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Requested(pub bool);

/// The `when` query's rows at the last run, as JSON
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Rows(pub String);

/// The DID the task's runs write as
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Session(pub String);

/// The run in progress, as JSON; empty when none
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Pending(pub String);

/// Runs in a row that failed; reset by a run that succeeds or gives up
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Failures(pub u64);

/// This device's schedule for one task. Every field but `task` is
/// optional, so a schedule written before a field existed still reads.
#[derive(Concept, Clone, Debug)]
pub struct Schedule {
    pub this: Entity,
    pub task: Task,
    pub version: Option<Version>,
    pub enabled: Option<Enabled>,
    pub enabled_at: Option<EnabledAt>,
    pub last_run: Option<LastRun>,
    pub lease_until: Option<LeaseUntil>,
    pub requested: Option<Requested>,
    pub rows: Option<Rows>,
    pub session: Option<Session>,
    pub pending: Option<Pending>,
    pub failures: Option<Failures>,
}

/// The plugin this deploy is for
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.deploy")]
pub struct Plugin(pub Entity);

/// This device's deploy of one plugin: the version it runs, and whether it
/// runs. Like a schedule, it lives in the local repository.
#[derive(Concept, Clone, Debug)]
pub struct PluginDeploy {
    pub this: Entity,
    pub plugin: Plugin,
    pub version: Version,
    pub enabled: Enabled,
}

/// A plugin deploy's entity, derived from its plugin's manifest.
pub fn plugin_entity(plugin: &Entity) -> Entity {
    Entity::of(&("dreams.deploy-plugin", plugin.to_string()))
}

/// A schedule's entity, derived from its task.
pub fn entity(task: &Entity) -> Entity {
    Entity::of(&("dreams.deploy", task.to_string()))
}

impl Schedule {
    // ponytail: writes every field, rows included, on each change; split rows out if they grow large.
    pub fn new(task: &Entity, s: &State) -> Result<Schedule> {
        let pending = match &s.pending {
            Some(p) => serde_json::to_string(p)?,
            None => String::new(),
        };
        Ok(Schedule {
            this: entity(task),
            task: Task(task.clone()),
            version: Some(Version(s.version.clone())),
            enabled: Some(Enabled(s.enabled)),
            enabled_at: Some(EnabledAt(s.enabled_at)),
            last_run: Some(LastRun(s.last_run)),
            lease_until: Some(LeaseUntil(s.lease_until)),
            requested: Some(Requested(s.requested)),
            rows: Some(Rows(serde_json::to_string(&s.rows)?)),
            session: Some(Session(s.session.clone())),
            pending: Some(Pending(pending)),
            failures: Some(Failures(s.failures)),
        })
    }

    pub fn state(self) -> Result<State> {
        let text = |t: Option<String>| t.unwrap_or_default();
        let rows = text(self.rows.map(|r| r.0));
        let pending = text(self.pending.map(|p| p.0));
        Ok(State {
            version: text(self.version.map(|v| v.0)),
            enabled: self.enabled.is_some_and(|e| e.0),
            enabled_at: self.enabled_at.map_or(0, |n| n.0),
            last_run: self.last_run.map_or(0, |n| n.0),
            lease_until: self.lease_until.map_or(0, |n| n.0),
            requested: self.requested.is_some_and(|r| r.0),
            rows: if rows.is_empty() { Vec::new() } else { serde_json::from_str(&rows)? },
            session: text(self.session.map(|s| s.0)),
            pending: if pending.is_empty() { None } else { Some(serde_json::from_str(&pending)?) },
            failures: self.failures.map_or(0, |n| n.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Pending as Run;

    #[test]
    fn a_state_round_trips_through_the_concept() {
        let task = Entity::of(&("t",));
        let s = State {
            version: "v1".into(),
            enabled: true,
            enabled_at: 1,
            last_run: 2,
            lease_until: 3,
            requested: true,
            rows: vec![serde_json::json!({"a": 1})],
            session: "did:key:z".into(),
            pending: Some(Run { run: "runs/t/1.md".into(), started: 4, rows: vec![] }),
            failures: 2,
        };
        assert_eq!(Schedule::new(&task, &s).unwrap().state().unwrap(), s);
    }
}

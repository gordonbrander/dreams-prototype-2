//! A scheduled task: its attributes, and the Task and TaskVersion concepts.

use dialog_artifacts::Value;
use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};
use std::path::Path as FsPath;

use crate::error::{Error, Result};
use crate::runner::parse_duration;

/// The runner that executes this task
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Runner(pub Entity);

/// Interval, e.g. 30m, 1d
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Every(pub String);

/// What the agent is asked to do. Optional: a webhook or the feeds runner reads none
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Prompt(pub String);

/// A query (Dialog notation, JSON) whose result changes wake the task
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct When(pub String);

/// Working directory, relative to the vault folder
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Cwd(pub String);

/// Names of the skills the agent gets, as a JSON list. Left out, it gets every skill
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Skills(pub String);

/// A plugin task's entry: main (the default) or a tool's name
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Entry(pub String);

/// A plugin task's input, as JSON; {name} in its strings is filled from each new row
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.task")]
pub struct Input(pub String);

/// A scheduled agent. Fires every interval, or when its `when` query's results change.
#[derive(Concept, Clone, Debug)]
pub struct Task {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub runner: Runner,
    pub every: Every,
    pub prompt: Option<Prompt>,
    pub when: Option<When>,
    pub cwd: Option<Cwd>,
    pub skills: Option<Skills>,
    pub entry: Option<Entry>,
    pub input: Option<Input>,
}

/// A task frozen by a deploy. Its id is the hash of its facts; it never changes. It has no path: it is not a task.
#[derive(Concept, Clone, Debug)]
pub struct TaskVersion {
    pub this: Entity,
    pub source: version::Source,
    pub runner: Runner,
    pub every: Every,
    pub prompt: Option<Prompt>,
    pub when: Option<When>,
    pub cwd: Option<Cwd>,
    pub skills: Option<Skills>,
    pub entry: Option<Entry>,
    pub input: Option<Input>,
}

/// A version freezes a task with its runner's version: its id is the hash
/// of its facts, so it covers the runner's command, or the webhook's
/// request, too. `runner` is that version's id.
impl TaskVersion {
    pub fn of(task: &Task, runner: &Entity) -> TaskVersion {
        let mut v = TaskVersion {
            this: task.this.clone(),
            source: version::Source(task.this.clone()),
            runner: Runner(runner.clone()),
            every: task.every.clone(),
            prompt: task.prompt.clone(),
            when: task.when.clone(),
            cwd: task.cwd.clone(),
            skills: task.skills.clone(),
            entry: task.entry.clone(),
            input: task.input.clone(),
        };
        v.this = version::id(&v.facts());
        v
    }

    fn facts(&self) -> Vec<(String, Value)> {
        let text = |s: &String| Value::String(s.clone());
        let mut facts = vec![
            version::fact(version::Source::the(), Value::Entity(self.source.0.clone())),
            version::fact(Runner::the(), Value::Entity(self.runner.0.clone())),
            version::fact(Every::the(), text(&self.every.0)),
        ];
        facts.extend(self.prompt.as_ref().map(|p| version::fact(Prompt::the(), text(&p.0))));
        facts.extend(self.when.as_ref().map(|w| version::fact(When::the(), text(&w.0))));
        facts.extend(self.cwd.as_ref().map(|c| version::fact(Cwd::the(), text(&c.0))));
        facts.extend(self.skills.as_ref().map(|s| version::fact(Skills::the(), text(&s.0))));
        facts.extend(self.entry.as_ref().map(|e| version::fact(Entry::the(), text(&e.0))));
        facts.extend(self.input.as_ref().map(|i| version::fact(Input::the(), text(&i.0))));
        facts
    }

    /// Whether its facts still hash to its id.
    pub fn intact(&self) -> bool {
        version::id(&self.facts()) == self.this
    }
}

/// What a task's type can't say: `every` is a duration. `check` runs when
/// a task is loaded, so a task that reaches the scheduler parses.
impl Task {
    pub fn every_secs(&self) -> Result<u64> {
        parse_duration(&self.every.0)
    }

    pub fn check(&self) -> Result<()> {
        self.every_secs()?;
        self.input()?;
        self.skills().map(|_| ())
    }

    /// A plugin task's entry: main unless it names a tool.
    pub fn entry(&self) -> &str {
        self.entry.as_ref().map_or("main", |e| e.0.as_str())
    }

    /// A plugin task's input template; `{}` when it has none.
    pub fn input(&self) -> Result<serde_json::Value> {
        let Some(i) = &self.input else { return Ok(serde_json::json!({})) };
        serde_json::from_str(&i.0).map_err(|e| Error::invalid(format!("task {}: input must be JSON: {e}", self.path.0)))
    }

    /// The names of the skills its agent gets; None for every skill.
    pub fn skills(&self) -> Result<Option<Vec<String>>> {
        let Some(s) = &self.skills else { return Ok(None) };
        serde_json::from_str(&s.0)
            .map(Some)
            .map_err(|_| Error::invalid(format!("task {}: skills must be a JSON list of skill names", self.path.0)))
    }

    /// Where its receipts go: `runs/<path without extension>/`.
    pub fn runs_prefix(&self) -> String {
        let stem = FsPath::new(&self.path.0).with_extension("");
        format!("runs/{}/", stem.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::concepts::RunnerVersion;
    use crate::concepts::runner::{Command, Runner as RunnerConcept, Timeout};
    use dialog_repository::schema::EntityExt as _;

    /// Ids made before versions were built from the concepts: a deployed
    /// task keeps its id, so it doesn't read as altered.
    #[test]
    fn version_ids_match_the_ones_already_deployed() {
        let mut runner = RunnerConcept {
            this: Entity::of(&("runner",)),
            path: note::Path("runners/r.json".into()),
            title: None,
            command: Command("[\"echo\"]".into()),
            timeout: Some(Timeout("5m".into())),
        };
        let mut task = Task {
            this: Entity::of(&("task",)),
            path: note::Path("tasks/t.json".into()),
            title: Some(note::Title("T".into())),
            runner: Runner(runner.this.clone()),
            every: Every("1h".into()),
            prompt: Some(Prompt("go".into())),
            when: Some(When("{}".into())),
            cwd: Some(Cwd("w".into())),
            skills: None,
            entry: None,
            input: None,
        };
        let v = TaskVersion::of(&task, &RunnerVersion::of(&runner).this);
        assert_eq!(v.this.to_string(), "did:key:z6MkA6hRjaaJsVQbXcFEduEmonRyfZCLCs4kQrS1jf1nuHzy");
        assert!(v.intact());

        (task.when, task.cwd, runner.timeout) = (None, None, None);
        let v = TaskVersion::of(&task, &RunnerVersion::of(&runner).this);
        assert_eq!(v.this.to_string(), "did:key:z6Mk8NPRuVMCGngQdENjuW4dTUKKFdLtDMwuaDyWpvpfVoWc");

        let altered = TaskVersion { prompt: Some(Prompt("stop".into())), ..v };
        assert!(!altered.intact());
    }
}

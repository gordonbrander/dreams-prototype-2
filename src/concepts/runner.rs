//! A runner: its attributes, and the Runner and RunnerVersion concepts.

use dialog_artifacts::Value;
use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};
use crate::error::{Error, Result};
use crate::runner::parse_duration;

pub const DEFAULT_TIMEOUT: &str = "10m";

/// The argv, as a JSON array of strings
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.runner")]
pub struct Command(pub String);

/// Longest run, e.g. 10m
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.runner")]
pub struct Timeout(pub String);

/// A command that runs an agent. The prompt arrives on stdin; the last message is read from stdout.
#[derive(Concept, Clone, Debug)]
pub struct Runner {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub command: Command,
    pub timeout: Option<Timeout>,
}

/// A runner frozen by a deploy. Its id is the hash of its facts; it never changes. It has no path: it is not a runner.
#[derive(Concept, Clone, Debug)]
pub struct RunnerVersion {
    pub this: Entity,
    pub source: version::Source,
    pub command: Command,
    pub timeout: Option<Timeout>,
}

/// A version freezes a runner: its id is the hash of its facts, so an
/// edit to the runner makes a new version and an edit to the version is
/// caught.
impl RunnerVersion {
    pub fn of(runner: &Runner) -> RunnerVersion {
        let mut v = RunnerVersion {
            this: runner.this.clone(),
            source: version::Source(runner.this.clone()),
            command: runner.command.clone(),
            timeout: runner.timeout.clone(),
        };
        v.this = version::id(&v.facts());
        v
    }

    fn facts(&self) -> Vec<(String, Value)> {
        let mut facts = vec![
            version::fact(version::Source::the(), Value::Entity(self.source.0.clone())),
            version::fact(Command::the(), Value::String(self.command.0.clone())),
        ];
        facts.extend(self.timeout.as_ref().map(|t| version::fact(Timeout::the(), Value::String(t.0.clone()))));
        facts
    }

    /// Whether its facts still hash to its id.
    pub fn intact(&self) -> bool {
        version::id(&self.facts()) == self.this
    }
}

/// What a runner's type can't say: its command is a JSON argv, its timeout
/// a duration. `check` runs when a runner is loaded, so a runner that
/// reaches `fire` or `invoke` parses.
impl Runner {
    /// The program and its arguments, before tokens are replaced.
    pub fn argv(&self) -> Result<Vec<String>> {
        let bad = || Error::invalid(format!("runner {}: {} must be a JSON array of strings, not empty", self.path.0, Command::the()));
        let argv: Vec<String> = serde_json::from_str(&self.command.0).map_err(|_| bad())?;
        if argv.is_empty() {
            return Err(bad());
        }
        Ok(argv)
    }

    pub fn timeout(&self) -> &str {
        self.timeout.as_ref().map_or(DEFAULT_TIMEOUT, |t| t.0.as_str())
    }

    pub fn timeout_secs(&self) -> Result<u64> {
        parse_duration(self.timeout())
    }

    pub fn check(&self) -> Result<()> {
        self.argv()?;
        self.timeout_secs()?;
        Ok(())
    }
}

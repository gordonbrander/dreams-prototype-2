//! Built-in attributes and concepts (SPEC §5.1), declared as Dialog
//! concepts. Each kind of note is defined here once: the scheduler, feeds,
//! skills and runs query these types, and `builtins()` serializes the same
//! types into the formal notation that `describe`, `put_note` validation
//! and queries read. A concept's field names are its attributes' names.

use dialog_query::{ConceptDescriptor, Descriptor};
use serde_json::Value as Json;

pub const NOTE: &str = "dreams.note";

pub mod note;
pub mod task;
pub mod runner;
pub mod run;
pub mod version;
pub mod feed;
pub mod feed_item;
pub mod skill;
pub mod prompt;
pub mod bookmark;
pub mod concept;
pub mod daily;
pub mod deploy;

pub use note::Note;
pub use task::{Task, TaskVersion};
pub use runner::{Runner, RunnerVersion};
pub use run::Run;
pub use feed::Feed;
pub use feed_item::FeedItem;
pub use skill::Skill;
pub use prompt::Prompt;
pub use bookmark::Bookmark;
pub use daily::Daily;

fn notation<C: Descriptor<ConceptDescriptor>>() -> Json {
    serde_json::to_value(C::descriptor()).expect("a concept descriptor serializes")
}

/// Every built-in concept, by name, in formal notation.
pub fn builtins() -> Vec<(&'static str, Json)> {
    vec![
        ("note", notation::<Note>()),
        ("task", notation::<Task>()),
        ("runner", notation::<Runner>()),
        ("run", notation::<Run>()),
        ("task-version", notation::<TaskVersion>()),
        ("runner-version", notation::<RunnerVersion>()),
        ("feed", notation::<Feed>()),
        ("feed-item", notation::<FeedItem>()),
        ("skill", notation::<Skill>()),
        ("prompt", notation::<Prompt>()),
        ("bookmark", notation::<Bookmark>()),
        ("daily", notation::<Daily>()),
        ("concept", notation::<concept::Definition>()),
    ]
}

pub fn builtin(name: &str) -> Option<Json> {
    builtins().into_iter().find(|(n, _)| *n == name).map(|(_, c)| c)
}

/// The declared descriptor of a relation, from the built-ins.
pub fn attribute(the: &str) -> Option<Json> {
    builtins().into_iter().find_map(|(_, c)| c["with"].as_object()?.values().find(|a| a["the"] == the).cloned())
}

/// The pick a relation is declared with by a built-in: `last:` when none.
pub fn pick(the: &str) -> dialog_artifacts::Pick {
    match attribute(the).and_then(|a| a["pick"].as_str().map(str::to_string)).as_deref() {
        Some("all:") => dialog_artifacts::Pick::All,
        Some("max:") => dialog_artifacts::Pick::Max,
        Some("min:") => dialog_artifacts::Pick::Min,
        _ => dialog_artifacts::Pick::Last,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_parses_as_a_dialog_concept() {
        for (name, c) in builtins() {
            serde_json::from_value::<ConceptDescriptor>(c).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert_eq!(attribute("dreams.note/link").unwrap()["as"], "entity:");
        assert_eq!(attribute("dreams.run/exit-code").unwrap()["as"], "integer:64");
        assert_eq!(attribute("dreams.note/updated").unwrap()["pick"], "max:");
        assert_eq!(pick("dreams.note/tag"), dialog_artifacts::Pick::All);
        assert_eq!(pick("dreams.note/title"), dialog_artifacts::Pick::Last);
        let task = builtin("task").unwrap();
        assert_eq!(task["with"]["runner"]["the"], "dreams.task/runner");
        assert_eq!(task["with"]["when"]["optional"], true);
        assert!(task["with"]["prompt"].get("optional").is_none());
        assert_eq!(builtin("feed").unwrap()["with"]["item-selector"]["the"], "dreams.feed/item-selector");
    }

    /// A relation is one attribute: every built-in that reads it reads it
    /// with the same type and pick.
    #[test]
    fn every_relation_is_declared_once() {
        let mut seen: std::collections::BTreeMap<String, (Json, Json)> = Default::default();
        for (name, c) in builtins() {
            for a in c["with"].as_object().unwrap().values() {
                let reading = (a["as"].clone(), a.get("pick").cloned().unwrap_or(Json::Null));
                let the = a["the"].as_str().unwrap().to_string();
                if let Some(first) = seen.get(&the) {
                    assert_eq!(first, &reading, "{name} reads {the} differently");
                }
                seen.insert(the, reading);
            }
        }
    }

    /// The attribute names the code writes and reads by string are the
    /// concepts' names: the concept is the one definition, and a constant
    /// that drifts from it fails here. Dialog gives a derived attribute's
    /// name only at run time, so the constants stay for `const` use.
    #[test]
    fn every_name_constant_is_its_attributes_name() {
        for (constant, the) in [
            (crate::note::PATH, note::Path::the().to_string()),
            (crate::note::TITLE, note::Title::the().to_string()),
            (crate::note::CONTENT, note::Content::the().to_string()),
            (crate::note::TAG, note::Tag::the().to_string()),
            (crate::note::LINK, note::Link::the().to_string()),
            (crate::note::DANGLING, note::Dangling::the().to_string()),
            (crate::note::CREATED, note::Created::the().to_string()),
            (crate::note::PROTECTED, note::Protected::the().to_string()),
            (crate::note::XLINK, note::Xlink::the().to_string()),
            (crate::vault::UPDATED, note::Updated::the().to_string()),
            (crate::vault::BY, note::By::the().to_string()),
            (crate::task::RUNNER, task::Runner::the().to_string()),
            (crate::task::EVERY, task::Every::the().to_string()),
            (crate::task::PROMPT, task::Prompt::the().to_string()),
            (crate::task::WHEN, task::When::the().to_string()),
            (crate::task::CWD, task::Cwd::the().to_string()),
            (crate::task::RUN_TASK, run::Task::the().to_string()),
            (crate::task::RUN_VERSION, run::Version::the().to_string()),
            (crate::task::SOURCE, version::Source::the().to_string()),
            (crate::runner::COMMAND, runner::Command::the().to_string()),
            (crate::runner::TIMEOUT, runner::Timeout::the().to_string()),
        ] {
            assert_eq!(constant, the);
        }
    }
}


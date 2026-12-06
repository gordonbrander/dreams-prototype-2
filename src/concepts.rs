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

pub use note::Note;
pub use task::{Task, TaskVersion};
pub use runner::{Runner, RunnerVersion};
pub use run::Run;
pub use feed::Feed;
pub use feed_item::FeedItem;
pub use skill::Skill;
pub use prompt::Prompt;
pub use bookmark::Bookmark;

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
    ]
}

pub fn builtin(name: &str) -> Option<Json> {
    builtins().into_iter().find(|(n, _)| *n == name).map(|(_, c)| c)
}

/// The declared descriptor of a relation, from the built-ins.
pub fn attribute(the: &str) -> Option<Json> {
    builtins().into_iter().find_map(|(_, c)| c["with"].as_object()?.values().find(|a| a["the"] == the).cloned())
}

/// The value type a relation is declared with, if any.
pub fn type_of(the: &str) -> Option<String> {
    attribute(the).and_then(|a| a["as"].as_str().map(str::to_string))
}

/// Whether a relation is declared `all:`.
pub fn is_many(the: &str) -> bool {
    attribute(the).is_some_and(|a| a["pick"] == "all:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_parses_as_a_dialog_concept() {
        for (name, c) in builtins() {
            serde_json::from_value::<ConceptDescriptor>(c).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert_eq!(type_of("dreams.note/link").as_deref(), Some("entity:"));
        assert_eq!(type_of("dreams.run/exit-code").as_deref(), Some("integer:64"));
        assert_eq!(type_of("dreams.feed/limit").as_deref(), Some("natural:64"));
        assert_eq!(attribute("dreams.note/updated").unwrap()["pick"], "max:");
        assert!(is_many("dreams.note/tag"));
        assert!(!is_many("dreams.note/title"));
        let task = builtin("task").unwrap();
        assert_eq!(task["with"]["runner"]["the"], "dreams.task/runner");
        assert_eq!(task["with"]["when"]["optional"], true);
        assert!(task["with"]["prompt"].get("optional").is_none());
        assert_eq!(builtin("feed").unwrap()["with"]["item-selector"]["the"], "dreams.feed/item-selector");
    }
}


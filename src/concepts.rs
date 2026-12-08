//! Built-in attributes and concepts (SPEC §5.1), declared as Dialog
//! concepts. Each kind of note is defined here once: the scheduler, feeds,
//! skills and runs query these types, and `builtins()` serializes the same
//! types into the formal notation that `describe`, `put_note` validation
//! and queries read. A concept's field names are its attributes' names.

use dialog_query::{AttributeDescriptor, ConceptDescriptor, Descriptor};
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
pub mod entity;
pub mod http;
pub mod webhook;
pub mod pack;
pub mod plugin;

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
pub use webhook::{Webhook, WebhookVersion};
pub use plugin::{Plugin, PluginVersion};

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
        ("webhook", notation::<Webhook>()),
        ("webhook-version", notation::<WebhookVersion>()),
        ("feed", notation::<Feed>()),
        ("feed-item", notation::<FeedItem>()),
        ("skill", notation::<Skill>()),
        ("prompt", notation::<Prompt>()),
        ("bookmark", notation::<Bookmark>()),
        ("daily", notation::<Daily>()),
        ("concept", notation::<concept::Definition>()),
        ("pack", notation::<pack::Manifest>()),
        ("plugin", notation::<Plugin>()),
        ("plugin-version", notation::<PluginVersion>()),
    ]
}

/// Text attributes that hold JSON: concept reads show their values as JSON,
/// and concept writes take JSON for them.
// ponytail: a fixed list, so user concepts can't opt in; the upgrade is a
// dreams.attribute/format fact on the attribute's identity, seeded from this.
// `read` is here too: the bare string `all` stays a string, an object is stored as its JSON.
pub const JSON_TEXT: &[&str] = &[
    crate::runner::COMMAND,
    crate::task::WHEN,
    crate::task::SKILLS,
    crate::task::INPUT,
    crate::webhook::HEADER,
    crate::webhook::BODY,
    crate::plugin::HOSTS,
    crate::plugin::SECRETS,
    crate::plugin::READ,
    crate::plugin::WRITE,
    crate::plugin::LIMITS,
    crate::plugin::MAIN,
    crate::plugin::TOOLS,
    crate::plugin::MODULES,
];

/// Built-in attributes that belong to no concept, in formal notation.
pub fn attributes() -> Vec<Json> {
    fn of<A: Descriptor<AttributeDescriptor>>() -> Json {
        serde_json::to_value(A::descriptor()).expect("an attribute descriptor serializes")
    }
    vec![of::<entity::Concept>(), of::<pack::Pack>(), of::<pack::Session>()]
}

pub fn builtin(name: &str) -> Option<Json> {
    builtins().into_iter().find(|(n, _)| *n == name).map(|(_, c)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_parses_as_a_dialog_concept() {
        for (name, c) in builtins() {
            serde_json::from_value::<ConceptDescriptor>(c).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let note = builtin("note").unwrap();
        assert_eq!(note["with"]["link"]["as"], "entity:");
        assert_eq!(note["with"]["updated"]["pick"], "max:");
        assert_eq!(note["with"]["tag"]["pick"], "all:");
        assert!(note["with"]["title"].get("pick").is_none(), "last: is the default");
        assert_eq!(builtin("run").unwrap()["with"]["exit-code"]["as"], "integer:64");
        let task = builtin("task").unwrap();
        assert_eq!(task["with"]["runner"]["the"], "dreams.task/runner");
        assert_eq!(task["with"]["when"]["optional"], true);
        assert_eq!(task["with"]["prompt"]["optional"], true);
        assert_eq!(builtin("feed").unwrap()["with"]["item-selector"]["the"], "dreams.feed/item-selector");
        assert_eq!(builtin("feed").unwrap()["with"]["url"]["the"], "dreams.http/url");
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
            (crate::entity::CONCEPT, entity::Concept::the().to_string()),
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
            (crate::task::SKILLS, task::Skills::the().to_string()),
            (crate::task::RUN_TASK, run::Task::the().to_string()),
            (crate::task::RUN_VERSION, run::Version::the().to_string()),
            (crate::task::SOURCE, version::Source::the().to_string()),
            (crate::runner::COMMAND, runner::Command::the().to_string()),
            (crate::runner::TIMEOUT, runner::Timeout::the().to_string()),
            (crate::webhook::URL, http::Url::the().to_string()),
            (crate::webhook::METHOD, http::Method::the().to_string()),
            (crate::webhook::HEADER, http::Header::the().to_string()),
            (crate::webhook::BODY, http::Body::the().to_string()),
            (crate::pack::NAME, pack::Name::the().to_string()),
            (crate::pack::PACK, pack::Pack::the().to_string()),
            (crate::pack::SESSION, pack::Session::the().to_string()),
            (crate::task::ENTRY, task::Entry::the().to_string()),
            (crate::task::INPUT, task::Input::the().to_string()),
            (crate::plugin::NAME, plugin::Name::the().to_string()),
            (crate::plugin::API, plugin::Api::the().to_string()),
            (crate::plugin::HOSTS, plugin::Hosts::the().to_string()),
            (crate::plugin::SECRETS, plugin::Secrets::the().to_string()),
            (crate::plugin::READ, plugin::Read::the().to_string()),
            (crate::plugin::WRITE, plugin::Write::the().to_string()),
            (crate::plugin::LIMITS, plugin::Limits::the().to_string()),
            (crate::plugin::MAIN, plugin::Main::the().to_string()),
            (crate::plugin::TOOLS, plugin::Tools::the().to_string()),
            (crate::plugin::MODULES, plugin::Modules::the().to_string()),
        ] {
            assert_eq!(constant, the);
        }
    }
}


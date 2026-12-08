//! A plugin (SPEC §10.7): its manifest's attributes, and the Plugin and
//! PluginVersion concepts. A plugin is a folder of `.lua` notes beside a
//! `plugin.yaml` manifest; a version freezes the manifest and every module.

use dialog_artifacts::Value;
use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::{note, version};

/// Lowercase letters, digits and -; its tools are named <name>_<tool>
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Name(pub String);

/// The host API version it was written for: 1
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Api(pub u64);

/// The hosts it may reach over HTTPS, as a JSON list of exact hostnames
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Hosts(pub String);

/// Secrets from the env file, as a JSON object of NAME to the one host it may be sent to
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Secrets(pub String);

/// What it may read: all, or a JSON object {allow: [path prefix], deny: [path prefix]}
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Read(pub String);

/// What it may write: a JSON object {allow: [path prefix], deny: [path prefix]}
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Write(pub String);

/// Its budget, as a JSON object: timeout, memory, requests, response
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Limits(pub String);

/// The main entry's input and output schemas, as a JSON object
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Main(pub String);

/// Its tools, as a JSON object of name to {description, input, output}
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Tools(pub String);

/// A version's modules, as a JSON object of path (relative to the plugin's folder) to source
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.plugin")]
pub struct Modules(pub String);

/// A sandboxed Luau plugin: its manifest, plugin.yaml, beside its .lua modules. It runs only where a person deployed it.
#[derive(Concept, Clone, Debug)]
pub struct Plugin {
    pub this: Entity,
    pub path: note::Path,
    pub name: Name,
    pub api: Api,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub hosts: Option<Hosts>,
    pub secrets: Option<Secrets>,
    pub read: Option<Read>,
    pub write: Option<Write>,
    pub limits: Option<Limits>,
    pub main: Option<Main>,
    pub tools: Option<Tools>,
}

/// A plugin frozen by a deploy: its manifest and modules. Its id is the hash of its facts, not counting its source, so it does not depend on where the folder lives. It has no path: it is not a plugin.
#[derive(Concept, Clone, Debug)]
pub struct PluginVersion {
    pub this: Entity,
    pub source: version::Source,
    pub name: Name,
    pub api: Api,
    pub hosts: Option<Hosts>,
    pub secrets: Option<Secrets>,
    pub read: Option<Read>,
    pub write: Option<Write>,
    pub limits: Option<Limits>,
    pub main: Option<Main>,
    pub tools: Option<Tools>,
    pub modules: Modules,
}

impl PluginVersion {
    /// The version of `plugin` with `modules` (a JSON object, keys sorted).
    pub fn of(plugin: &Plugin, modules: String) -> PluginVersion {
        let mut v = PluginVersion {
            this: plugin.this.clone(),
            source: version::Source(plugin.this.clone()),
            name: plugin.name.clone(),
            api: plugin.api.clone(),
            hosts: plugin.hosts.clone(),
            secrets: plugin.secrets.clone(),
            read: plugin.read.clone(),
            write: plugin.write.clone(),
            limits: plugin.limits.clone(),
            main: plugin.main.clone(),
            tools: plugin.tools.clone(),
            modules: Modules(modules),
        };
        v.this = version::id(&v.facts());
        v
    }

    fn facts(&self) -> Vec<(String, Value)> {
        let text = |s: &String| Value::String(s.clone());
        let mut facts = vec![
            version::fact(Name::the(), text(&self.name.0)),
            version::fact(Api::the(), Value::UnsignedInt(self.api.0.into())),
            version::fact(Modules::the(), text(&self.modules.0)),
        ];
        facts.extend(self.hosts.as_ref().map(|x| version::fact(Hosts::the(), text(&x.0))));
        facts.extend(self.secrets.as_ref().map(|x| version::fact(Secrets::the(), text(&x.0))));
        facts.extend(self.read.as_ref().map(|x| version::fact(Read::the(), text(&x.0))));
        facts.extend(self.write.as_ref().map(|x| version::fact(Write::the(), text(&x.0))));
        facts.extend(self.limits.as_ref().map(|x| version::fact(Limits::the(), text(&x.0))));
        facts.extend(self.main.as_ref().map(|x| version::fact(Main::the(), text(&x.0))));
        facts.extend(self.tools.as_ref().map(|x| version::fact(Tools::the(), text(&x.0))));
        facts
    }

    /// Whether its facts still hash to its id.
    pub fn intact(&self) -> bool {
        version::id(&self.facts()) == self.this
    }
}

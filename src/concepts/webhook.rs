//! A webhook: the Webhook and WebhookVersion concepts. Its attributes are
//! the `dreams.http` ones, and a runner's timeout.

use dialog_artifacts::Value;
use dialog_query::{Concept, Entity};

use crate::concepts::{http, note, runner::Timeout, version};
use crate::error::{Error, Result};
use crate::runner::parse_duration;

pub const DEFAULT_METHOD: &str = "POST";
pub const DEFAULT_TIMEOUT: &str = "30s";

/// An HTTP request a task makes in place of running an agent: one per
/// changed row of its `when` query, its body filled from the row.
#[derive(Concept, Clone, Debug)]
pub struct Webhook {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub url: http::Url,
    pub method: Option<http::Method>,
    pub header: Option<http::Header>,
    pub body: Option<http::Body>,
    pub timeout: Option<Timeout>,
}

/// A webhook frozen by a deploy. Its id is the hash of its facts; it never changes. It has no path: it is not a webhook.
#[derive(Concept, Clone, Debug)]
pub struct WebhookVersion {
    pub this: Entity,
    pub source: version::Source,
    pub url: http::Url,
    pub method: Option<http::Method>,
    pub header: Option<http::Header>,
    pub body: Option<http::Body>,
    pub timeout: Option<Timeout>,
}

impl WebhookVersion {
    pub fn of(hook: &Webhook) -> WebhookVersion {
        let mut v = WebhookVersion {
            this: hook.this.clone(),
            source: version::Source(hook.this.clone()),
            url: hook.url.clone(),
            method: hook.method.clone(),
            header: hook.header.clone(),
            body: hook.body.clone(),
            timeout: hook.timeout.clone(),
        };
        v.this = version::id(&v.facts());
        v
    }

    fn facts(&self) -> Vec<(String, Value)> {
        let text = |s: &String| Value::String(s.clone());
        let mut facts = vec![
            version::fact(version::Source::the(), Value::Entity(self.source.0.clone())),
            version::fact(http::Url::the(), text(&self.url.0)),
        ];
        facts.extend(self.method.as_ref().map(|m| version::fact(http::Method::the(), text(&m.0))));
        facts.extend(self.header.as_ref().map(|h| version::fact(http::Header::the(), text(&h.0))));
        facts.extend(self.body.as_ref().map(|b| version::fact(http::Body::the(), text(&b.0))));
        facts.extend(self.timeout.as_ref().map(|t| version::fact(Timeout::the(), text(&t.0))));
        facts
    }

    /// Whether its facts still hash to its id.
    pub fn intact(&self) -> bool {
        version::id(&self.facts()) == self.this
    }
}

/// What a webhook's types can't say: its method is a token, its header a
/// JSON object of strings, its body JSON, its timeout a duration.
impl Webhook {
    pub fn method(&self) -> &str {
        self.method.as_ref().map_or(DEFAULT_METHOD, |m| m.0.as_str())
    }

    pub fn timeout(&self) -> &str {
        self.timeout.as_ref().map_or(DEFAULT_TIMEOUT, |t| t.0.as_str())
    }

    pub fn timeout_secs(&self) -> Result<u64> {
        parse_duration(self.timeout())
    }

    /// The headers, before `$VARS` are expanded.
    pub fn headers(&self) -> Result<Vec<(String, String)>> {
        let Some(h) = &self.header else { return Ok(Vec::new()) };
        let bad = || Error::invalid(format!("webhook {}: {} must be a JSON object of strings", self.path.0, http::Header::the()));
        let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&h.0).map_err(|_| bad())?;
        map.into_iter().map(|(k, v)| v.as_str().map(|v| (k, v.to_string())).ok_or_else(bad)).collect()
    }

    /// The body template, parsed.
    pub fn template(&self) -> Result<Option<serde_json::Value>> {
        let Some(b) = &self.body else { return Ok(None) };
        serde_json::from_str(&b.0)
            .map(Some)
            .map_err(|e| Error::invalid(format!("webhook {}: {} must be JSON: {e}", self.path.0, http::Body::the())))
    }

    pub fn check(&self) -> Result<()> {
        if self.url.0.trim().is_empty() {
            return Err(Error::invalid(format!("webhook {}: url is empty", self.path.0)));
        }
        let m = self.method();
        if m.is_empty() || !m.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(Error::invalid(format!("webhook {}: method {m:?} must be an uppercase word such as POST", self.path.0)));
        }
        self.headers()?;
        self.template()?;
        self.timeout_secs()?;
        Ok(())
    }
}

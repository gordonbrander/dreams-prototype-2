//! Webhooks (SPEC §10.1): entities with a `dreams.http/url`, which a task
//! can name as its runner. A run makes one HTTP request per row its `when`
//! query gained, or one request when it has no `when`. Like runner
//! commands, they are code: none runs until a person confirms a deploy that
//! shows the request.
//!
//! `$VARS` in the URL and headers come from the env file the daemon was
//! given, then the process environment; never from rows, and never in the
//! body. `{name}` in the body's strings is filled from the row after the
//! body is parsed, so row text can't change the body's shape.

use std::time::Duration;

use dialog_artifacts::Entity;
use dialog_query::Query;
use serde_json::{Map, Value as Json};

use crate::error::{Error, Result};
use crate::text::truncate_bytes;
use crate::vault::Vault;

pub use crate::concepts::Webhook;

pub const URL: &str = "dreams.http/url";
pub const METHOD: &str = "dreams.http/method";
pub const HEADER: &str = "dreams.http/header";
pub const BODY: &str = "dreams.http/body";

/// How much of each response a receipt keeps.
const MAX_RESPONSE_BYTES: usize = 4 * 1024;

/// The webhook `entity`, when it is one.
pub async fn of(vault: &Vault, entity: &Entity) -> Result<Option<Webhook>> {
    Ok(vault.members(Query::<Webhook> { this: entity.clone().into(), ..Default::default() }).await?.pop())
}

/// `$NAME` and `${NAME}` replaced from `env`, then the process
/// environment. An unset name is an error; a `$` before anything else stays.
pub fn expand_env(text: &str, env: &[(String, String)]) -> Result<String> {
    expand_with(text, |name| {
        let found = env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone()).or_else(|| std::env::var(name).ok());
        found.ok_or_else(|| Error::invalid(format!("${name} is not set; add it to the env file")))
    })
}

/// `$NAME` and `${NAME}` replaced by what `lookup` gives for NAME; a `$`
/// before anything else stays.
pub fn expand_with<E>(text: &str, mut lookup: impl FnMut(&str) -> std::result::Result<String, E>) -> std::result::Result<String, E> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, len) = match after.strip_prefix('{') {
            Some(inner) => match inner.find('}') {
                Some(end) => (&inner[..end], end + 2),
                None => ("", 0),
            },
            None => {
                let end = after.find(|c| !is_name(c)).unwrap_or(after.len());
                (&after[..end], end)
            }
        };
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) || !name.chars().all(is_name) {
            out.push('$');
            rest = after;
            continue;
        }
        out.push_str(&lookup(name)?);
        rest = &after[len..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `template` with `{name}` in each string replaced by `vars[name]`: a
/// string as it is, anything else as its JSON. One pass, so a value that
/// contains `{other}` is not filled again. Unknown names stay.
pub fn fill(template: &Json, vars: &Map<String, Json>) -> Json {
    match template {
        Json::String(s) => Json::String(fill_text(s, vars)),
        Json::Array(a) => Json::Array(a.iter().map(|v| fill(v, vars)).collect()),
        Json::Object(o) => Json::Object(o.iter().map(|(k, v)| (k.clone(), fill(v, vars))).collect()),
        other => other.clone(),
    }
}

fn fill_text(s: &str, vars: &Map<String, Json>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}').map(|end| (end, vars.get(&after[..end]))) {
            Some((end, Some(v))) => {
                match v {
                    Json::String(t) => out.push_str(t),
                    other => out.push_str(&other.to_string()),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a run of a webhook did, for its receipt.
#[derive(Debug, Default)]
pub struct Sent {
    /// One line per request, `METHOD <url as written> → status`, then the response.
    pub content: String,
    pub error: Option<String>,
    /// How many requests, from the first, succeeded.
    pub delivered: usize,
}

/// Make one request per entry of `requests` (each the vars for one body),
/// in order, stopping at the first that fails.
pub async fn send(hook: &Webhook, requests: Vec<Map<String, Json>>, env: &[(String, String)]) -> Sent {
    let (hook, env) = (hook.clone(), env.to_vec());
    tokio::task::spawn_blocking(move || send_blocking(&hook, &requests, &env))
        .await
        .unwrap_or_else(|e| Sent { error: Some(e.to_string()), ..Default::default() })
}

fn send_blocking(hook: &Webhook, requests: &[Map<String, Json>], env: &[(String, String)]) -> Sent {
    let mut sent = Sent::default();
    let prepared = (|| -> Result<_> {
        let url = expand_env(&hook.url.0, env)?;
        let headers: Vec<(String, String)> =
            hook.headers()?.into_iter().map(|(k, v)| Ok((k, expand_env(&v, env)?))).collect::<Result<_>>()?;
        Ok((url, headers, hook.template()?, Duration::from_secs(hook.timeout_secs()?)))
    })();
    let (url, headers, template, timeout) = match prepared {
        Ok(p) => p,
        Err(e) => {
            sent.error = Some(e.to_string());
            return sent;
        }
    };
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).build().into();
    if requests.is_empty() {
        sent.content.push_str("Nothing to send.\n");
    }
    for vars in requests {
        let _ = std::fmt::Write::write_fmt(&mut sent.content, format_args!("{} {} → ", hook.method(), hook.url.0));
        match request(&agent, hook.method(), &url, &headers, template.as_ref().map(|t| fill(t, vars))) {
            Ok((status, body)) => {
                sent.content.push_str(&format!("{status}\n{body}\n\n"));
                if !(200..300).contains(&status) {
                    sent.error = Some(format!("{} {} answered {status}", hook.method(), hook.url.0));
                    break;
                }
                sent.delivered += 1;
            }
            Err(e) => {
                sent.content.push_str("failed\n\n");
                sent.error = Some(format!("{} {}: {e}", hook.method(), hook.url.0));
                break;
            }
        }
    }
    sent
}

/// One request: its status and the start of its response body.
fn request(agent: &ureq::Agent, method: &str, url: &str, headers: &[(String, String)], body: Option<Json>) -> Result<(u16, String)> {
    let mut b = ureq::http::Request::builder().method(method).uri(url);
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if body.is_some() && !has("content-type") {
        b = b.header("Content-Type", "application/json");
    }
    for (k, v) in headers {
        b = b.header(k, v);
    }
    let err = |e: &dyn std::fmt::Display| Error::invalid(e.to_string());
    let response = match body {
        Some(body) => agent.run(b.body(body.to_string()).map_err(|e| err(&e))?),
        None => agent.run(b.body(()).map_err(|e| err(&e))?),
    };
    let mut response = response.map_err(|e| err(&e))?;
    let status = response.status().as_u16();
    let bytes = response.body_mut().with_config().limit(MAX_RESPONSE_BYTES as u64 * 16).read_to_vec().unwrap_or_default();
    Ok((status, truncate_bytes(&bytes, MAX_RESPONSE_BYTES).0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env() -> Vec<(String, String)> {
        vec![("A".into(), "1".into()), ("TOKEN".into(), "s3cret".into())]
    }

    #[test]
    fn env_names_expand_and_unset_ones_fail() {
        assert_eq!(expand_env("https://x/$A/${TOKEN}?q=$", &env()).unwrap(), "https://x/1/s3cret?q=$");
        assert_eq!(expand_env("cost $5 and ${A}b", &env()).unwrap(), "cost $5 and 1b");
        let e = expand_env("$DREAMS_SURELY_UNSET_VAR", &env()).unwrap_err().to_string();
        assert!(e.contains("DREAMS_SURELY_UNSET_VAR"), "{e}");
    }

    #[test]
    fn fill_keeps_the_json_whole_and_does_not_refill() {
        let vars = json!({"title": "a \"quoted\"\nline {task}", "n": 3, "task": "tasks/t.json"});
        let vars = vars.as_object().unwrap();
        let body = fill(&json!({"text": "*{title}* ({n}) {missing} $TOKEN", "list": ["{task}"]}), vars);
        assert_eq!(body["text"], "*a \"quoted\"\nline {task}* (3) {missing} $TOKEN");
        assert_eq!(body["list"][0], "tasks/t.json");
        let again: Json = serde_json::from_str(&body.to_string()).unwrap();
        assert_eq!(again, body);
    }
}

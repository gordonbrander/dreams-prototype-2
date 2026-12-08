//! `@dreams/http` (SPEC §10.7): `http.fetch`, the only way out. A request
//! goes to a host the manifest lists, over HTTPS, to a public address; a
//! secret is expanded only into a request to the one host it is bound to,
//! and only from the env file. Redirects aren't followed: the plugin sees
//! the 3xx, and a fetch of its Location is checked like any other.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;
use serde_json::Value as Json;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::plugin::runtime::{Host, fail, message};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fetch {
    method: Option<String>,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    json: Option<Json>,
    body: Option<String>,
    /// Seconds; never past the invocation's deadline.
    timeout: Option<f64>,
}

/// `http.fetch{method, url, headers, query, json, body, timeout}`.
pub(crate) fn fetch(lua: &Lua, host: &Host, args: Table) -> mlua::Result<Table> {
    host.guard(lua)?;
    let inv = host.inv;
    let manifest = &inv.code.manifest;
    let req: Fetch =
        lua.from_value(Value::Table(args)).map_err(|e| fail(lua, &format!("http.fetch: {}", message(&e))))?;
    if !inv.network {
        return Err(host.violate(lua, "no network in a dry run of a plugin that isn't deployed"));
    }
    let method = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(fail(lua, &format!("http.fetch: method {method:?} must be a word such as GET")));
    }
    if req.json.is_some() && req.body.is_some() {
        return Err(fail(lua, "http.fetch: give json or body, not both"));
    }
    // The host as written, before any secret is expanded.
    let written = url::Url::parse(&req.url).map_err(|e| fail(lua, &format!("http.fetch: {}: {e}", req.url)))?;
    let scheme_ok = written.scheme() == "https" || (written.scheme() == "http" && !inv.policy.https_only);
    if !scheme_ok {
        return Err(host.violate(lua, &format!("{}: only https is allowed", req.url)));
    }
    let to = written.host_str().unwrap_or_default().to_ascii_lowercase();
    if !manifest.hosts.contains(&to) {
        return Err(host.violate(lua, &format!("{to} is not in the plugin's hosts")));
    }
    let expand = |text: &str| -> mlua::Result<String> {
        crate::webhook::expand_with(text, |name| match manifest.secrets.get(name) {
            None => Err(host.violate(lua, &format!("${name} is not declared in secrets"))),
            Some(bound) if *bound != to => Err(host.violate(lua, &format!("${name} is bound to {bound}, not to {to}"))),
            Some(_) => match inv.env.iter().rev().find(|(k, _)| k == name) {
                Some((_, v)) => Ok(v.clone()),
                None => Err(fail(lua, &format!("${name} is not set in the env file"))),
            },
        })
    };
    let mut url = url::Url::parse(&expand(&req.url)?).map_err(|e| fail(lua, &format!("http.fetch: {e}")))?;
    if url.host_str().map(str::to_ascii_lowercase).as_deref() != Some(to.as_str()) || url.scheme() != written.scheme() {
        return Err(host.violate(lua, &format!("{}: a secret may not change where a request goes", req.url)));
    }
    if !req.query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in &req.query {
            pairs.append_pair(k, v);
        }
    }
    let mut headers = Vec::new();
    for (k, v) in &req.headers {
        headers.push((k.clone(), expand(v)?));
    }
    let line = format!("{method} {url}");
    if inv.dry_run && method != "GET" && method != "HEAD" {
        host.shared.borrow_mut().requests.push(format!("{line} (not sent: dry run)"));
        let res = lua.create_table()?;
        res.set("status", 0)?;
        res.set("ok", true)?;
        res.set("headers", lua.create_table()?)?;
        res.set("body", "")?;
        res.set("dry_run", true)?;
        return Ok(res);
    }
    {
        let mut s = host.shared.borrow_mut();
        if s.sent >= manifest.limits.requests {
            drop(s);
            return Err(host.violate(lua, &format!("more than {} requests", manifest.limits.requests)));
        }
        s.sent += 1;
    }
    let left = host.deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(host.violate(lua, &format!("timed out after {}", manifest.limits.timeout_text)));
    }
    let timeout = req.timeout.map_or(left, |t| Duration::from_secs_f64(t.max(0.0)).min(left));
    let refused = Arc::new(AtomicBool::new(false));
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .build();
    let resolver = Guarded { allow_private: inv.policy.allow_private, refused: refused.clone() };
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), resolver);
    let mut b = ureq::http::Request::builder().method(method.as_str()).uri(url.as_str());
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if req.json.is_some() && !has("content-type") {
        b = b.header("Content-Type", "application/json");
    }
    for (k, v) in &headers {
        b = b.header(k, v);
    }
    let bad = |e: &dyn std::fmt::Display| fail(lua, &format!("{line}: {e}"));
    let sent = match (&req.json, &req.body) {
        (Some(j), _) => agent.run(b.body(crate::plugin::runtime::tidy(j.clone()).to_string()).map_err(|e| bad(&e))?),
        (None, Some(body)) => agent.run(b.body(body.clone()).map_err(|e| bad(&e))?),
        (None, None) => agent.run(b.body(()).map_err(|e| bad(&e))?),
    };
    let mut response = match sent {
        Ok(r) => r,
        Err(_) if refused.load(Ordering::SeqCst) => {
            return Err(host.violate(lua, &format!("{to} resolves to a private or local address")));
        }
        Err(e) => {
            host.shared.borrow_mut().requests.push(format!("{line} → failed"));
            return Err(bad(&e));
        }
    };
    let status = response.status().as_u16();
    host.shared.borrow_mut().requests.push(format!("{line} → {status}"));
    let limit = manifest.limits.response;
    let body = match response.body_mut().with_config().limit(limit as u64).read_to_vec() {
        Ok(b) => b,
        Err(ureq::Error::BodyExceedsLimit(_)) => {
            return Err(host.violate(lua, &format!("{line}: the response is over {limit} bytes")));
        }
        Err(e) => return Err(bad(&e)),
    };
    let res = lua.create_table()?;
    res.set("status", status)?;
    res.set("ok", (200..300).contains(&status))?;
    let h = lua.create_table()?;
    for (k, v) in response.headers() {
        h.set(k.as_str().to_ascii_lowercase(), String::from_utf8_lossy(v.as_bytes()).into_owned())?;
    }
    res.set("headers", h)?;
    res.set("body", lua.create_string(body)?)?;
    Ok(res)
}

/// Resolves as ureq does, then refuses private and local addresses. ureq
/// connects to the addresses this returns, so a second lookup can't swap
/// one in.
#[derive(Debug)]
struct Guarded {
    allow_private: bool,
    refused: Arc<AtomicBool>,
}

impl Resolver for Guarded {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = DefaultResolver::default().resolve(uri, config, timeout)?;
        if !self.allow_private && addrs.iter().any(|a| is_private(a.ip())) {
            self.refused.store(true, Ordering::SeqCst);
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addrs)
    }
}

/// Loopback, private, link-local, unique-local, unspecified, multicast,
/// broadcast and CGNAT addresses: anything that isn't the public internet.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_recognized() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "224.0.0.1",
        ] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700::1111", "100.128.0.1"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }
}

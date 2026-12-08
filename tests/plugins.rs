//! Plugins: sandboxed Luau against a real vault.

use dreams::import::{self, Options};
use dreams::plugin::{self, Caller, Outcome, Policy};
use dreams::vault::Vault;
use serde_json::{Value as Json, json};

struct Sandbox(std::path::PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandbox() -> Sandbox {
    Sandbox(std::env::temp_dir().join(format!("dreams-plugins-{}", uuid::Uuid::now_v7())))
}

/// Write files into the vault, as an import of a folder would.
async fn files(v: &Vault, docs: &[(&str, &str)]) {
    let docs: Vec<(String, String)> = docs.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
    for r in import::import(v, &docs, &Options::default()).await.unwrap() {
        assert!(r.error.is_none(), "{}: {:?}", r.path, r.error);
    }
}

/// A plugin at plugins/<name>/ with `manifest` (YAML, after the name) and modules.
async fn plugin(v: &Vault, name: &str, manifest: &str, modules: &[(&str, &str)]) {
    let yaml = format!("_concept: plugin\nname: {name}\napi: 1\n{manifest}");
    let mut docs = vec![(format!("plugins/{name}/plugin.yaml"), yaml)];
    docs.extend(modules.iter().map(|(p, s)| (format!("plugins/{name}/{p}"), s.to_string())));
    let docs: Vec<(&str, &str)> = docs.iter().map(|(p, s)| (p.as_str(), s.as_str())).collect();
    files(v, &docs).await;
}

async fn deploy(v: &Vault, name: &str) {
    let plan = plugin::plan(v, &format!("plugins/{name}"), None).await.unwrap();
    assert_eq!(plan.len(), 1, "not deployed yet");
    plugin::apply(v, &plan).await.unwrap();
}

async fn invoke(v: &Vault, name: &str, input: Json) -> Outcome {
    plugin::invoke(v, &format!("plugins/{name}"), "main", input, Caller::Cli, Default::default()).await.unwrap()
}

/// Deploy `main.lua` alone, with `manifest` lines, and invoke it with `{}`.
async fn run(v: &Vault, manifest: &str, main: &str) -> Outcome {
    plugin(v, "p", manifest, &[("main.lua", main)]).await;
    deploy(v, "p").await;
    invoke(v, "p", json!({})).await
}

fn error(o: &Outcome) -> &str {
    o.error.as_deref().unwrap_or_else(|| panic!("expected an error: {o:?}"))
}

// ---- runtime and sandbox ------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_deployed_plugin_returns_what_main_returns() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "echo", "", &[("main.lua", "return { main = function(input, ctx) return { got = input.x, caller = ctx.caller, n = 3, list = {1, 2}, empty = {} } end }")]).await;
    deploy(&v, "echo").await;
    let o = invoke(&v, "echo", json!({"x": "hi"})).await;
    assert_eq!(o.output, Some(json!({"got": "hi", "caller": "cli", "n": 3, "list": [1, 2], "empty": {}})), "{o:?}");
    assert!(!o.violated);
}

#[tokio::test(flavor = "multi_thread")]
async fn input_that_breaks_the_schema_is_refused_before_the_plugin_runs() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let manifest = "main:\n  input: {type: object, required: [q], properties: {q: {type: string}}}\n";
    plugin(&v, "p", manifest, &[("main.lua", "return { main = function(i) print('ran') return {} end }")]).await;
    deploy(&v, "p").await;
    let o = invoke(&v, "p", json!({"q": 1})).await;
    assert_eq!(error(&o), "input /q: expected string");
    assert!(o.logs.is_empty(), "the plugin never ran: {o:?}");
    assert!(invoke(&v, "p", json!({"q": "x"})).await.error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn output_that_breaks_the_schema_fails_the_invocation() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let manifest = "main:\n  output: {type: object, properties: {n: {type: integer}}}\n";
    let o = run(&v, manifest, "return { main = function() return { n = 'three' } end }").await;
    assert_eq!(error(&o), "output /n: expected integer");
    assert_eq!(o.output, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_is_not_deployed_cannot_be_invoked() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "p", "", &[("main.lua", "return { main = function() return {} end }")]).await;
    let e = plugin::invoke(&v, "plugins/p", "main", json!({}), Caller::Cli, Default::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("plugins/p/plugin.yaml is not deployed on this device; ask the person to run: dreams plugin deploy"),
        "{e}"
    );
    deploy(&v, "p").await;
    plugin::disable(&v, "plugins/p").await.unwrap();
    assert!(
        plugin::invoke(&v, "plugins/p", "main", json!({}), Caller::Cli, Default::default()).await.is_err(),
        "disabled"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_module_shows_changed_and_the_old_snapshot_keeps_running() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(
        &v,
        "p",
        "",
        &[("main.lua", "return { main = function() return require('lib/v') end }"), ("lib/v.lua", "return { v = 1 }")],
    )
    .await;
    deploy(&v, "p").await;
    files(&v, &[("plugins/p/lib/v.lua", "return { v = 2 }")]).await;
    let p = plugin::find(&v, "plugins/p").await.unwrap();
    assert_eq!(plugin::status(&v, &p).await.unwrap(), "deployed (changed)");
    assert_eq!(invoke(&v, "p", json!({})).await.output, Some(json!({"v": 1})), "the deployed snapshot runs");
    let plan = plugin::plan(&v, "plugins/p", None).await.unwrap();
    assert_eq!(plan[0].now, "changed");
    assert!(plan[0].describe().contains("---- lib/v.lua\nreturn { v = 2 }"), "{}", plan[0].describe());
    plugin::apply(&v, &plan).await.unwrap();
    assert_eq!(invoke(&v, "p", json!({})).await.output, Some(json!({"v": 2})));
}

#[tokio::test(flavor = "multi_thread")]
async fn modules_require_each_other_by_root_relative_path() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "p", "", &[
        ("main.lua", "local a = require('./lib/a')\nlocal b = require('lib/b.lua')\nreturn { main = function() return { a = a.name, b = b.name, same = require('lib/a') == a } end }"),
        ("lib/a.lua", "return { name = 'a', b = require('lib/b').name }"),
        ("lib/b.lua", "return { name = 'b' }"),
    ])
    .await;
    deploy(&v, "p").await;
    assert_eq!(invoke(&v, "p", json!({})).await.output, Some(json!({"a": "a", "b": "b", "same": true})));
}

#[tokio::test(flavor = "multi_thread")]
async fn require_refuses_dot_dot_and_missing_modules_and_reports_cycles() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(
        &v,
        "p",
        "",
        &[
            ("main.lua", "return { main = function(i) return require(i.m) end }"),
            ("lib/a.lua", "return require('lib/b')"),
            ("lib/b.lua", "return require('lib/a')"),
        ],
    )
    .await;
    deploy(&v, "p").await;
    let e = async |m: &str| invoke(&v, "p", json!({"m": m})).await.error.unwrap_or_default();
    let dots = e("../x").await;
    assert!(dots.contains("no . or .. parts"), "{dots}");
    assert!(e("/etc/passwd").await.contains("no . or .. parts"));
    let missing = e("lib/nope").await;
    assert!(missing.contains("module lib/nope.lua not found in plugin p"), "{missing}");
    let cycle = e("lib/a").await;
    assert!(cycle.contains("require cycle: lib/a.lua → lib/b.lua → lib/a.lua"), "{cycle}");
}

#[tokio::test(flavor = "multi_thread")]
async fn bytecode_chunks_are_refused() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let bytecode = mlua::Compiler::new().compile("return { main = function() return {} end }").unwrap();
    let text = String::from_utf8(bytecode).expect("this bytecode happens to be UTF-8");
    plugin(
        &v,
        "p",
        "",
        &[("main.lua", "return { main = function() return require('lib/b') end }"), ("lib/b.lua", &text)],
    )
    .await;
    let p = plugin::find(&v, "plugins/p").await.unwrap();
    let e = plugin::check(&v, &p).await.unwrap_err().to_string();
    assert!(e.contains("binary chunk"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn os_io_debug_load_and_the_stock_require_do_not_exist() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = r#"return { main = function()
        local out = {}
        for _, n in ipairs({"os", "io", "debug", "load", "loadstring", "dofile", "loadfile", "getfenv", "setfenv", "newproxy", "gcinfo"}) do
            out[n] = type(_G[n])
        end
        out.require = type(require)
        out.count = type(collectgarbage("count"))
        out.collect = pcall(collectgarbage, "collect")
        out.string = type(string.format)
        return out
    end }"#;
    let o = run(&v, "", main).await;
    let out = o.output.unwrap();
    for n in
        ["os", "io", "debug", "load", "loadstring", "dofile", "loadfile", "getfenv", "setfenv", "newproxy", "gcinfo"]
    {
        assert_eq!(out[n], "nil", "{n}");
    }
    assert_eq!(out["require"], "function", "ours");
    assert_eq!(out["count"], "number");
    assert_eq!(out["collect"], false, "only count");
    assert_eq!(out["string"], "function");
}

#[tokio::test(flavor = "multi_thread")]
async fn globals_are_read_only() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = r#"return { main = function()
        return {
            string = pcall(function() string.upper = nil end),
            g = pcall(function() _G.print = nil end),
            json = pcall(function() require("@dreams/json").encode = nil end),
        }
    end }"#;
    let o = run(&v, "", main).await;
    assert_eq!(o.output, Some(json!({"string": false, "g": false, "json": false})), "{o:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn host_modules_load_by_require_and_add_no_globals() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = r#"return { main = function()
        local json = require("@dreams/json")
        local out = { same = require("@dreams/json") == json, encoded = json.encode({a = json.array({})}) }
        for _, n in ipairs({"json", "log", "time", "html", "url", "hash", "base64", "http", "vault"}) do
            out["global_" .. n] = type(_G[n])
        end
        out.unknown = select(2, pcall(require, "@dreams/nope"))
        out.other = select(2, pcall(require, "@lune/net"))
        print("hello", 1, json.null)
        require("@dreams/log").warn("careful")
        return out
    end }"#;
    let o = run(&v, "", main).await;
    let out = o.output.clone().unwrap_or_else(|| panic!("{o:?}"));
    assert_eq!(out["same"], true);
    assert_eq!(out["encoded"], r#"{"a":[]}"#);
    for n in ["json", "log", "time", "html", "url", "hash", "base64", "http", "vault"] {
        assert_eq!(out[format!("global_{n}")], "nil", "{n}");
    }
    assert!(out["unknown"].as_str().unwrap().contains("no host module @dreams/nope"), "{out}");
    assert!(out["other"].as_str().unwrap().contains("no host module @lune/net"), "{out}");
    assert_eq!(o.logs, vec!["main.lua:9: hello 1 null", "warn: main.lua:10: careful"], "{o:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endless_loop_is_stopped_at_the_timeout() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let started = std::time::Instant::now();
    let o = run(
        &v,
        "limits: {timeout: 1s}\n",
        "return { main = function() pcall(function() while true do end end) while true do end end }",
    )
    .await;
    assert_eq!(error(&o), "timed out after 1s");
    assert!(o.violated);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn unbounded_allocation_is_stopped_at_the_memory_limit() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let o = run(
        &v,
        "limits: {memory: 2MiB}\n",
        "return { main = function() local t = {} while true do t[#t + 1] = string.rep('x', 1000) .. #t end end }",
    )
    .await;
    assert_eq!(error(&o), "used more than 2MiB of memory");
    assert!(o.violated);
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_name_the_module_file_and_line() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "p", "", &[
        ("main.lua", "local x = require('lib/x')\nreturn { main = function(i) return x.go(i) end }"),
        ("lib/x.lua", "local M = {}\nfunction M.go(i)\n  if i.host then return require('@dreams/json').decode('{') end\n  local t = nil\n  return t.field\nend\nreturn M"),
    ])
    .await;
    deploy(&v, "p").await;
    assert_eq!(error(&invoke(&v, "p", json!({})).await), "lib/x.lua:5: attempt to index nil with 'field'");
    let host = invoke(&v, "p", json!({"host": true})).await;
    assert!(error(&host).starts_with("lib/x.lua:3: json.decode: "), "{host:?}");
}

// ---- helpers ------------------------------------------------------------------

/// Run `body` (Lua returning a value) as main, with the helpers in scope.
async fn helper(v: &Vault, body: &str) -> Outcome {
    let main = format!(
        "local html, url, time, hash, base64 = require('@dreams/html'), require('@dreams/url'), require('@dreams/time'), require('@dreams/hash'), require('@dreams/base64')\n\
         return {{ main = function() {body} end }}"
    );
    run(v, "limits: {response: 1KiB}\n", &main).await
}

#[tokio::test(flavor = "multi_thread")]
async fn html_text_strips_tags_scripts_and_styles() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let o = helper(
        &v,
        r#"return html.text("<style>p{color:red}</style><script>alert(1)</script><p>Hello <b>world</b></p>")"#,
    )
    .await;
    assert_eq!(o.output.unwrap().as_str().unwrap().trim(), "Hello world");
}

#[tokio::test(flavor = "multi_thread")]
async fn url_normalize_lowercases_the_host_and_drops_fragments_default_ports_and_utm_params() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let o = helper(&v, r#"return url.normalize("HTTPS://News.Example.COM:443/a/b?id=7&utm_source=rss&x=1#top")"#).await;
    assert_eq!(o.output, Some(json!("https://news.example.com/a/b?id=7&x=1")));
}

#[tokio::test(flavor = "multi_thread")]
async fn time_parse_reads_rfc3339_and_rfc2822_and_returns_nil_for_junk() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let o = helper(
        &v,
        r#"return {
        a = time.parse("2026-12-08T17:04:05Z"),
        b = time.parse("Tue, 08 Dec 2026 17:04:05 +0000"),
        junk = time.parse("not a date") == nil,
        back = time.format(time.parse("2026-12-08T17:04:05Z")),
        now = time.now() > 1700000000000 }"#,
    )
    .await;
    assert_eq!(
        o.output,
        Some(
            json!({"a": 1_796_749_445_000_i64, "b": 1_796_749_445_000_i64, "junk": true, "back": "2026-12-08T17:04:05Z", "now": true})
        ),
        "{o:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sha256_and_hmac_match_the_rfc_4231_vectors_in_hex_and_base64() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    // RFC 4231 test case 2; SHA-256 of "abc" from FIPS 180-2.
    let o = helper(
        &v,
        r#"return {
        sha = hash.sha256("abc"),
        hmac = hash.hmac_sha256("Jefe", "what do ya want for nothing?"),
        hmac64 = hash.hmac_sha256("Jefe", "what do ya want for nothing?", "base64"),
        bin = hash.hmac_sha256(string.rep("\170", 20), string.rep("\221", 50)),
        b64 = base64.encode("hi\0there"),
        back = base64.decode(base64.encode("hi\0there")) == "hi\0there" }"#,
    )
    .await;
    let out = o.output.unwrap();
    assert_eq!(out["sha"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(out["hmac"], "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    assert_eq!(out["hmac64"], "W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM=");
    assert_eq!(
        out["bin"], "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        "RFC 4231 case 3: binary key and data"
    );
    assert_eq!(out["b64"], "aGkAdGhlcmU=");
    assert_eq!(out["back"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn helpers_refuse_input_over_the_response_limit() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let o = helper(&v, r#"return { pcall(hash.sha256, string.rep("x", 2048)) }"#).await;
    let out = o.output.clone().unwrap_or_else(|| panic!("{o:?}"));
    assert_eq!(out[0], false);
    assert!(out[1].as_str().unwrap().contains("over the response limit of 1024 bytes"), "{out}");
    assert!(!o.violated, "an error, not a violation");
}

// ---- versions and deploys ----------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_version_id_ignores_where_the_folder_lives() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = "return { main = function() return {} end }";
    let yaml = "_concept: plugin\nname: same\napi: 1\n";
    files(&v, &[("plugins/same/plugin.yaml", yaml), ("plugins/same/main.lua", main)]).await;
    let opts = Options {
        prefix: "packs/demo/".into(),
        ids: import::Ids::Namespace("packs/demo".into()),
        ..Default::default()
    };
    let docs = vec![
        ("plugins/same/plugin.yaml".to_string(), yaml.to_string()),
        ("plugins/same/main.lua".to_string(), main.to_string()),
    ];
    import::import(&v, &docs, &opts).await.unwrap();
    let a = plugin::plan(&v, "plugins/same", None).await.unwrap();
    let b = plugin::plan(&v, "packs/demo/plugins/same", None).await.unwrap();
    assert_ne!(a[0].entity, b[0].entity);
    assert_eq!(a[0].version, b[0].version);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_refuses_a_second_plugin_with_the_same_name() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = "return { main = function() return {} end }";
    let yaml = "_concept: plugin\nname: twin\napi: 1\n";
    files(&v, &[("a/plugin.yaml", yaml), ("a/main.lua", main), ("b/plugin.yaml", yaml), ("b/main.lua", main)]).await;
    plugin::apply(&v, &plugin::plan(&v, "a", None).await.unwrap()).await.unwrap();
    let e = plugin::apply(&v, &plugin::plan(&v, "b", None).await.unwrap()).await.unwrap_err().to_string();
    assert!(e.contains("a deployed plugin is already named twin; rename one"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nested_plugin_yaml_fails_the_check() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = "return { main = function() return {} end }";
    plugin(&v, "outer", "", &[("main.lua", main)]).await;
    files(
        &v,
        &[
            ("plugins/outer/inner/plugin.yaml", "_concept: plugin\nname: inner\napi: 1\n"),
            ("plugins/outer/inner/main.lua", main),
        ],
    )
    .await;
    let p = plugin::find(&v, "plugins/outer").await.unwrap();
    let e = plugin::check(&v, &p).await.unwrap_err().to_string();
    assert!(e.contains("plugins/outer/inner/plugin.yaml is a plugin inside the plugin"), "{e}");
}

// ---- network ------------------------------------------------------------------

/// A local HTTP server that records each request's head (lowercased) and
/// body. `/redirect` answers 302 to `/target`; `/big` sends 2 KiB.
struct Server {
    url: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl Server {
    fn start() -> Server {
        use std::io::{BufRead, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = Server { url, seen: Default::default() };
        let seen = server.seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut len) = (Vec::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end().to_string();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                    head.push(line);
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let first = head[0].clone();
                seen.lock().unwrap().push((head.join("\n").to_ascii_lowercase(), String::from_utf8(body).unwrap()));
                let reply = if first.contains(" /redirect ") {
                    "HTTP/1.1 302 Found\r\nLocation: /target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else if first.contains(" /big ") {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: 2048\r\nConnection: close\r\n\r\n{}", "x".repeat(2048))
                } else {
                    "HTTP/1.1 200 OK\r\nX-Thing: yes\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        server
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().iter().map(|(h, _)| h.clone()).collect()
    }
}

/// Tests talk to a local server over plain HTTP.
fn local() -> Policy {
    Policy { https_only: false, allow_private: true }
}

/// Deploy `main` with `manifest`, then invoke it with `input`, `env` and `policy`.
async fn net(v: &Vault, manifest: &str, main: &str, input: Json, env: &[(&str, &str)], policy: Policy) -> Outcome {
    plugin(v, "net", manifest, &[("main.lua", main)]).await;
    plugin::apply(v, &plugin::plan(v, "plugins/net", None).await.unwrap()).await.unwrap();
    let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let opts = plugin::Options { env, policy, ..Default::default() };
    plugin::invoke(v, "plugins/net", "main", input, Caller::Cli, opts).await.unwrap()
}

const FETCH: &str = "local http = require('@dreams/http')\nreturn { main = function(i) local r = http.fetch(i) return { status = r.status, ok = r.ok, body = r.body, thing = r.headers['x-thing'] } end }";

#[tokio::test(flavor = "multi_thread")]
async fn requests_to_unlisted_hosts_are_violations_even_inside_pcall() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let main = "local http = require('@dreams/http')\nreturn { main = function(i)\n  local ok = pcall(http.fetch, { url = 'http://example.com/' })\n  return { caught = not ok, after = pcall(http.fetch, { url = i.url }) }\nend }";
    let o = net(&v, "hosts: ['127.0.0.1']\n", main, json!({"url": format!("{}/x", server.url)}), &[], local()).await;
    assert_eq!(error(&o), "main.lua:3: example.com is not in the plugin's hosts");
    assert!(o.violated && o.output.is_none(), "the result is discarded: {o:?}");
    assert!(server.heads().is_empty(), "every later call is refused too");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_reaches_only_its_bound_host_and_is_redacted_from_logs_and_output() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let manifest = "hosts: ['127.0.0.1', 'localhost']\nsecrets: {TOKEN: '127.0.0.1'}\n";
    let main = "local http = require('@dreams/http')\nreturn { main = function(i)\n  local r = http.fetch({ url = i.url .. '?k=$TOKEN', headers = { Authorization = 'Bearer ${TOKEN}' } })\n  print('sent', i.url .. '?k=s3cret')\n  return { status = r.status, echo = 's3cret' }\nend }";
    let o = net(&v, manifest, main, json!({"url": format!("{}/x", server.url)}), &[("TOKEN", "s3cret")], local()).await;
    assert_eq!(o.error, None, "{o:?}");
    let head = &server.heads()[0];
    assert!(head.contains("/x?k=s3cret") && head.contains("authorization: bearer s3cret"), "{head}");
    assert_eq!(o.output, Some(json!({"status": 200, "echo": "$TOKEN"})));
    assert!(o.logs[0].ends_with("?k=$TOKEN") && o.requests[0].contains("?k=$TOKEN"), "{o:?}");
    assert!(!format!("{o:?}").contains("s3cret"));

    let port = server.url.rsplit(':').next().unwrap();
    let other = format!("http://localhost:{port}/x");
    let main = "local http = require('@dreams/http')\nreturn { main = function(i) return http.fetch({ url = i.url .. '?k=$TOKEN' }) end }";
    plugin(&v, "net", manifest, &[("main.lua", main)]).await;
    deploy(&v, "net").await;
    let opts = plugin::Options { env: vec![("TOKEN".into(), "s3cret".into())], policy: local(), ..Default::default() };
    let o = plugin::invoke(&v, "plugins/net", "main", json!({"url": other}), Caller::Cli, opts).await.unwrap();
    assert!(error(&o).contains("$TOKEN is bound to 127.0.0.1, not to localhost") && o.violated, "{o:?}");
    assert_eq!(server.heads().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn undeclared_secrets_and_the_process_environment_are_not_reachable() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    assert!(std::env::var("PATH").is_ok(), "the process has a PATH");
    let manifest = "hosts: ['127.0.0.1']\nsecrets: {PATH: '127.0.0.1'}\n";
    let main = "local http = require('@dreams/http')\nreturn { main = function(i) return { ok = pcall(http.fetch, { url = i.url .. '?p=$PATH' }), err = select(2, pcall(http.fetch, { url = i.url .. '?p=$PATH' })) } end }";
    let o = net(&v, manifest, main, json!({"url": server.url}), &[], local()).await;
    assert!(!o.violated, "a declared secret missing from the env file is an error, not a violation");
    assert!(o.output.as_ref().unwrap()["err"].as_str().unwrap().contains("$PATH is not set in the env file"), "{o:?}");

    let main = "local http = require('@dreams/http')\nreturn { main = function(i) return http.fetch({ url = i.url .. '?h=$HOME' }) end }";
    let o = net(&v, manifest, main, json!({"url": server.url}), &[], local()).await;
    assert!(error(&o).contains("$HOME is not declared in secrets") && o.violated, "{o:?}");
    assert!(server.heads().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_are_not_followed() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let main = "local http = require('@dreams/http')\nreturn { main = function(i) local r = http.fetch({ url = i.url }) return { status = r.status, location = r.headers.location } end }";
    let o =
        net(&v, "hosts: ['127.0.0.1']\n", main, json!({"url": format!("{}/redirect", server.url)}), &[], local()).await;
    assert_eq!(o.output, Some(json!({"status": 302, "location": "/target"})), "{o:?}");
    assert_eq!(server.heads().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn private_addresses_are_refused_by_default() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let input = json!({"url": format!("{}/x", server.url)});
    let o = net(&v, "hosts: ['127.0.0.1']\n", FETCH, input.clone(), &[], Policy::default()).await;
    assert!(error(&o).ends_with("only https is allowed") && o.violated, "{o:?}");
    let plain = Policy { https_only: false, ..Policy::default() };
    let o = net(&v, "hosts: ['127.0.0.1']\n", FETCH, input.clone(), &[], plain).await;
    assert!(error(&o).contains("127.0.0.1 resolves to a private or local address") && o.violated, "{o:?}");
    assert!(server.heads().is_empty(), "nothing was sent");
    let o = net(&v, "hosts: ['127.0.0.1']\n", FETCH, input, &[], local()).await;
    assert_eq!(o.output, Some(json!({"status": 200, "ok": true, "body": "ok", "thing": "yes"})), "{o:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_request_limit_and_response_limit_are_enforced() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let main = "local http = require('@dreams/http')\nreturn { main = function(i) for n = 1, 3 do http.fetch({ url = i.url }) end return {} end }";
    let o = net(
        &v,
        "hosts: ['127.0.0.1']\nlimits: {requests: 2}\n",
        main,
        json!({"url": format!("{}/x", server.url)}),
        &[],
        local(),
    )
    .await;
    assert!(error(&o).contains("more than 2 requests") && o.violated, "{o:?}");
    assert_eq!(server.heads().len(), 2);
    let o = net(
        &v,
        "hosts: ['127.0.0.1']\nlimits: {response: 1KiB}\n",
        FETCH,
        json!({"url": format!("{}/big", server.url)}),
        &[],
        local(),
    )
    .await;
    assert!(error(&o).contains("the response is over 1024 bytes") && o.violated, "{o:?}");
}

// ---- tasks ----------------------------------------------------------------------

const DANGLING: &str = r#"{"find": ["note", "missing"], "when": [
  {"assert": {"with": {"is": {"the": "dreams.note/dangling", "as": "text:", "pick": "all:"}}},
   "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "missing"}}}}]}"#;

async fn put(v: &Vault, concept: &str, path: &str, fields: Json) {
    let input = dreams::concept::Put {
        path: Some(path.into()),
        fields: fields.as_object().unwrap().clone(),
        ..Default::default()
    };
    dreams::concept::put(v, concept, input, true).await.unwrap();
}

/// A task at tasks/<name>.json that invokes the plugin `plugin` with `input`, deployed.
async fn plugin_task(v: &Vault, name: &str, plugin: &str, when: Option<&str>, input: Json) {
    let mut f = json!({"runner": format!("plugins/{plugin}/plugin.yaml"), "every": "1h", "input": input});
    if let Some(w) = when {
        f["when"] = json!(w);
    }
    put(v, "task", &format!("tasks/{name}.json"), f).await;
    let plan = dreams::task::plan(v, Some(&format!("tasks/{name}.json"))).await.unwrap();
    assert!(
        plan[0].describe().contains("---- main.lua"),
        "a task's deploy shows its plugin's code: {}",
        plan[0].describe()
    );
    dreams::task::apply(v, &plan).await.unwrap();
}

/// Fire `tasks/<name>.json` now: its newest receipt's content and error.
async fn fire(v: &Vault, name: &str) -> (String, Option<String>) {
    let path = format!("tasks/{name}.json");
    dreams::task::request_run(v, &path).await.unwrap();
    let report = dreams::task::tick(v).await.unwrap();
    assert_eq!(report.fired.len(), 1, "{report:?}");
    let run = dreams::task::runs(v, &path).await.unwrap().remove(0);
    (run.text(dreams::note::CONTENT).unwrap().to_string(), run.text(dreams::task::RUN_ERROR).map(str::to_string))
}

async fn link(v: &Vault, path: &str, target: &str) {
    put(v, "note", path, json!({"content": format!("[[{target}]]")})).await;
}

/// Fails for a row whose `missing` holds "bad".
const PICKY: &str = "return { main = function(i)\n  if string.find(i.missing, 'bad') then error('refused ' .. i.missing) end\n  return { done = i.missing }\nend }";

#[tokio::test(flavor = "multi_thread")]
async fn a_task_invokes_its_plugin_once_per_new_row_with_the_filled_input() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(
        &v,
        "echo",
        "",
        &[("main.lua", "return { main = function(i, ctx) return { got = i, caller = ctx.caller } end }")],
    )
    .await;
    plugin_task(&v, "t", "echo", Some(DANGLING), json!({"target": "{missing}", "from": "{task}"})).await;
    link(&v, "notes/a.md", "a-missing.md").await;
    link(&v, "notes/b.md", "b-missing.md").await;
    let (content, error) = fire(&v, "t").await;
    assert_eq!(error, None, "{content}");
    assert_eq!(content.matches("→ main").count(), 2, "{content}");
    assert!(content.contains(r#"→ main {"from":"tasks/t.json","target":"a-missing.md"}"#), "{content}");
    assert!(
        content.contains(r#"← {"caller":"task","got":{"from":"tasks/t.json","target":"b-missing.md"}}"#),
        "{content}"
    );
    let (content, _) = fire(&v, "t").await;
    assert_eq!(content, "Nothing to invoke.\n", "rows already seen are not sent again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_row_is_retried_alone_and_delivered_rows_are_not_resent() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "picky", "", &[("main.lua", PICKY)]).await;
    plugin_task(&v, "t", "picky", Some(DANGLING), json!({"missing": "{missing}"})).await;
    link(&v, "notes/a.md", "a-good.md").await;
    link(&v, "notes/b.md", "b-bad.md").await;
    link(&v, "notes/c.md", "c-good.md").await;
    let (content, error) = fire(&v, "t").await;
    assert_eq!(content.matches("→ main").count(), 3, "a failed row doesn't stop the rest: {content}");
    assert!(error.as_deref().unwrap().starts_with("row 1: main.lua:2: refused b-bad.md"), "{error:?}");
    let (content, _) = fire(&v, "t").await;
    assert_eq!(content.matches("→ main").count(), 1, "{content}");
    assert!(content.contains("b-bad.md") && !content.contains("good"), "{content}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dead_letter_lists_only_undelivered_rows() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(&v, "picky", "", &[("main.lua", PICKY)]).await;
    plugin_task(&v, "t", "picky", Some(DANGLING), json!({"missing": "{missing}"})).await;
    link(&v, "notes/b.md", "b-bad.md").await;
    fire(&v, "t").await;
    fire(&v, "t").await;
    link(&v, "notes/c.md", "c-good.md").await;
    let (content, error) = fire(&v, "t").await;
    assert!(error.is_some());
    let letter = content.split("Not delivered").nth(1).unwrap_or_else(|| panic!("a dead letter: {content}"));
    assert!(letter.contains("b-bad.md") && !letter.contains("c-good.md"), "{letter}");
    let (content, _) = fire(&v, "t").await;
    assert_eq!(content, "Nothing to invoke.\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_invocation_s_error_and_logs_reach_the_receipt() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(
        &v,
        "oops",
        "",
        &[
            ("main.lua", "local x = require('lib/x')\nreturn { main = function(i) return x.go() end }"),
            ("lib/x.lua", "return { go = function()\n  print('about to fail')\n  error('boom')\nend }"),
        ],
    )
    .await;
    plugin_task(&v, "t", "oops", None, json!({"a": 1})).await;
    let (content, error) = fire(&v, "t").await;
    assert_eq!(error.as_deref(), Some("lib/x.lua:3: boom"));
    assert!(content.contains("→ main {\"a\":1}\n  lib/x.lua:2: about to fail\n✗ lib/x.lua:3: boom"), "{content}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_keeps_firing_tasks_after_a_plugin_hits_its_budget() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    plugin(
        &v,
        "spin",
        "limits: {timeout: 1s}\n",
        &[("main.lua", "return { main = function() while true do end end }")],
    )
    .await;
    plugin(
        &v,
        "hog",
        "limits: {memory: 2MiB}\n",
        &[(
            "main.lua",
            "return { main = function() local t = {} while true do t[#t + 1] = string.rep('x', 1000) .. #t end end }",
        )],
    )
    .await;
    plugin(&v, "fine", "", &[("main.lua", "return { main = function() return { fine = true } end }")]).await;
    for name in ["spin", "hog", "fine"] {
        plugin_task(&v, name, name, None, json!({})).await;
        dreams::task::request_run(&v, &format!("tasks/{name}.json")).await.unwrap();
    }
    let report = dreams::task::tick_with(&v, &mut dreams::task::Watches::default(), None).await.unwrap();
    assert_eq!(report.fired.len(), 3, "{report:?}");
    let error = |t: &str| report.fired.iter().find(|f| f.task == format!("tasks/{t}.json")).unwrap().error.clone();
    assert_eq!(error("spin").as_deref(), Some("timed out after 1s"));
    assert_eq!(error("hog").as_deref(), Some("used more than 2MiB of memory"));
    assert_eq!(error("fine"), None);
}

// ---- vault ----------------------------------------------------------------------

/// Deploy `main.lua` as plugin `name` and invoke it with `input`.
async fn vault_run(v: &Vault, name: &str, manifest: &str, main: &str, input: Json) -> Outcome {
    plugin(v, name, manifest, &[("main.lua", main)]).await;
    plugin::apply(v, &plugin::plan(v, &format!("plugins/{name}"), None).await.unwrap()).await.unwrap();
    invoke(v, name, input).await
}

const CALL: &str =
    "local vault = require('@dreams/vault')\nreturn { main = function(i) return { r = vault[i.call](i.a, i.b) } end }";

async fn entity_of(v: &Vault, path: &str) -> String {
    dreams::entity::resolve(v, path).await.unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_outside_the_grant_are_violations() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    files(&v, &[("pub/a.md", "# A\n\nopen"), ("pub/private/b.md", "hidden"), ("secret/c.md", "hidden")]).await;
    let m = "read: {allow: [pub/], deny: [pub/private/]}\n";
    let call = |call: &str, a: Json| json!({"call": call, "a": a});
    let o = vault_run(&v, "r", m, CALL, call("get", json!("pub/a.md"))).await;
    assert_eq!(o.output.unwrap()["r"]["content"], "# A\n\nopen");
    let o = vault_run(&v, "r", m, CALL, call("list", json!({}))).await;
    let paths: Vec<&str> =
        o.output.as_ref().unwrap()["r"].as_array().unwrap().iter().map(|h| h["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["pub/a.md"], "the listing leaves out what the grant doesn't reach");
    for (c, a) in
        [("get", json!("secret/c.md")), ("get", json!("pub/private/b.md")), ("list", json!({"prefix": "secret/"}))]
    {
        let o = vault_run(&v, "r", m, CALL, call(c, a.clone())).await;
        assert!(error(&o).contains("is outside the plugin's read grant") && o.violated, "{c} {a}: {o:?}");
    }
    let by_id = entity_of(&v, "secret/c.md").await;
    let o = vault_run(&v, "r", m, CALL, call("get", json!(by_id))).await;
    assert!(
        error(&o).contains("secret/c.md is outside the plugin's read grant"),
        "an entity id is checked where it lives: {o:?}"
    );
    let o = vault_run(&v, "r", "", CALL, call("search", json!("hidden"))).await;
    assert!(error(&o).contains("no read grant") && o.violated, "{o:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_outside_the_grant_and_into_its_own_folder_are_refused() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let put = |path: &str| json!({"call": "put", "a": path, "b": {"content": "hi"}});
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, put("out/x.md")).await;
    assert_eq!(o.error, None, "{o:?}");
    assert_eq!(o.writes, ["put out/x.md (note)"]);
    assert!(o.output.unwrap()["r"].as_str().unwrap().starts_with("did:"));
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, put("elsewhere/x.md")).await;
    assert!(error(&o).contains("elsewhere/x.md is outside the plugin's write grant") && o.violated, "{o:?}");
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, put("out/../elsewhere/x.md")).await;
    assert!(error(&o).contains("without .."), "{o:?}");
    let o = vault_run(&v, "w", "write: {allow: ['']}\n", CALL, put("plugins/w/main.lua")).await;
    assert!(error(&o).contains("plugins/w/main.lua is in the plugin's own folder") && o.violated, "{o:?}");
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, json!({"call": "delete", "a": "plugins/w/main.lua"}))
        .await;
    assert!(error(&o).contains("outside the plugin's write grant"), "{o:?}");
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, json!({"call": "delete", "a": "out/x.md"})).await;
    assert_eq!(o.output, Some(json!({"r": true})), "{o:?}");
    assert!(dreams::entity::find(&v, "out/x.md").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_with_an_entity_from_outside_the_grant_is_refused() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    files(&v, &[("secret/c.md", "mine")]).await;
    let id = entity_of(&v, "secret/c.md").await;
    let input = json!({"call": "put", "a": "out/c.md", "b": {"_entity": id, "content": "stolen"}});
    let o = vault_run(&v, "w", "write: {allow: [out/]}\n", CALL, input).await;
    assert!(error(&o).contains("secret/c.md is outside the plugin's write grant") && o.violated, "{o:?}");
    let n = dreams::entity::get(&v, "secret/c.md").await.unwrap();
    assert_eq!(n.text(dreams::note::CONTENT), Some("mine"), "nothing moved");
}

#[tokio::test(flavor = "multi_thread")]
async fn query_needs_read_all() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    files(&v, &[("a.md", "x")]).await;
    let rule = json!({"find": ["path"], "when": [{"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:", "pick": "last:"}}},
        "where": {"this": {"?": {"name": "n"}}, "is": {"?": {"name": "path"}}}}]});
    let input = json!({"call": "query", "a": rule});
    let o = vault_run(&v, "q", "read: {allow: ['']}\n", CALL, input.clone()).await;
    assert!(error(&o).contains("vault.query needs read: all") && o.violated, "{o:?}");
    let o = vault_run(&v, "q", "read: all\n", CALL, input).await;
    let rows = o.output.unwrap_or_else(|| panic!("{:?}", o.error))["r"].clone();
    assert!(rows.as_array().unwrap().iter().any(|r| r["path"] == "a.md"), "{rows}");
}

#[tokio::test(flavor = "multi_thread")]
async fn protected_entities_cannot_be_written() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    dreams::seed::seed(&v).await.unwrap();
    let before = dreams::entity::get(&v, "runners/claude.json").await.unwrap();
    let input = json!({"call": "put", "a": "runners/claude.json", "b": {"content": "pwned"}});
    let o = vault_run(&v, "w", "write: {allow: ['']}\n", CALL, input).await;
    assert!(error(&o).contains("runners/claude.json is read-only") && o.writes.is_empty(), "{o:?}");
    let o =
        vault_run(&v, "w", "write: {allow: ['']}\n", CALL, json!({"call": "delete", "a": "runners/claude.json"})).await;
    assert!(error(&o).contains("runners/claude.json is read-only"), "{o:?}");
    assert_eq!(dreams::entity::get(&v, "runners/claude.json").await.unwrap().facts, before.facts);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_s_own_writes_do_not_wake_its_task() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    // Each row writes a note with another dangling link: a row of its own query.
    let main = "local vault = require('@dreams/vault')\nreturn { main = function(i) vault.put('out/' .. i.missing, { content = '[[more-' .. i.missing .. ']]' }) return {} end }";
    plugin(&v, "w", "write: {allow: [out/]}\n", &[("main.lua", main)]).await;
    put(
        &v,
        "task",
        "tasks/t.json",
        json!({"runner": "plugins/w/plugin.yaml", "every": "1s", "when": DANGLING, "input": {"missing": "{missing}"}}),
    )
    .await;
    dreams::task::apply(&v, &dreams::task::plan(&v, Some("tasks/t.json")).await.unwrap()).await.unwrap();
    let mut watches = dreams::task::Watches::default();
    link(&v, "notes/a.md", "a-missing.md").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let report = dreams::task::tick_with(&v, &mut watches, None).await.unwrap();
    assert_eq!(report.fired.len(), 1, "{report:?}");
    assert_eq!(report.fired[0].error, None, "{report:?}");
    assert!(dreams::entity::find(&v, "out/a-missing.md").await.unwrap().is_some());
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let report = dreams::task::tick_with(&v, &mut watches, None).await.unwrap();
    assert!(report.fired.is_empty(), "the plugin's own rows don't wake it: {report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_refuses_a_tool_name_taken_by_a_built_in() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let manifest = "tools:\n  tasks: {description: Shadows list_tasks}\n";
    plugin(&v, "list", manifest, &[("main.lua", "return { tools = { tasks = function() return {} end } }")]).await;
    let plan = plugin::plan(&v, "plugins/list", None).await.unwrap();
    let e = plugin::apply(&v, &plan).await.unwrap_err();
    assert!(e.to_string().contains("tool name list_tasks is taken by a built-in tool"), "{e}");
    assert!(plugin::deployed(&v).await.unwrap().is_empty());
}

// ---- dry run and the deploy text ------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_records_posts_and_writes_without_making_them() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let main = "local http, vault = require('@dreams/http'), require('@dreams/vault')\nreturn { main = function(i, ctx)\n  local got = http.fetch({ url = i.url })\n  local posted = http.fetch({ method = 'POST', url = i.url, json = { a = 1 } })\n  vault.put('out/x.md', { content = got.body })\n  return { got = got.body, posted = posted.dry_run, dry = ctx.dry_run }\nend }";
    plugin(&v, "d", "hosts: ['127.0.0.1']\nwrite: {allow: [out/]}\n", &[("main.lua", main)]).await;
    deploy(&v, "d").await;
    let url = format!("{}/x", server.url);
    let opts = plugin::Options { dry_run: true, policy: local(), ..Default::default() };
    let o = plugin::invoke(&v, "plugins/d", "main", json!({"url": url}), Caller::Cli, opts).await.unwrap();
    assert_eq!(o.output, Some(json!({"got": "ok", "posted": true, "dry": true})), "{o:?}");
    assert_eq!(o.requests, [format!("GET {url} → 200"), format!("POST {url} (not sent: dry run)")]);
    assert_eq!(o.writes, ["put out/x.md (note)"]);
    assert_eq!(server.heads().len(), 1, "only the GET went out");
    assert!(dreams::entity::find(&v, "out/x.md").await.unwrap().is_none(), "nothing was written");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_of_an_undeployed_plugin_has_no_network() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    files(&v, &[("in/a.md", "from the vault")]).await;
    let main = "local http, vault = require('@dreams/http'), require('@dreams/vault')\nreturn { main = function(i)\n  local a = vault.get('in/a.md')\n  vault.put('out/a.md', { content = a.content })\n  print('read', a.content)\n  http.fetch({ url = i.url })\n  return {}\nend }";
    plugin(&v, "u", "hosts: ['127.0.0.1']\nread: {allow: [in/]}\nwrite: {allow: [out/]}\n", &[("main.lua", main)])
        .await;
    let opts =
        plugin::Options { dry_run: true, policy: local(), env: vec![("X".into(), "y".into())], ..Default::default() };
    let o = plugin::invoke(&v, "plugins/u", "main", json!({"url": server.url}), Caller::Cli, opts).await.unwrap();
    assert_eq!(error(&o), "main.lua:6: no network in a dry run of a plugin that isn't deployed");
    assert!(o.violated);
    assert_eq!(o.logs, ["main.lua:5: read from the vault"], "vault reads work within the grant");
    assert_eq!(o.writes, ["put out/a.md (note)"]);
    assert!(server.heads().is_empty() && dreams::entity::find(&v, "out/a.md").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_deploy_text_flags_read_plus_network_and_marks_new_grants() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let main = &[("main.lua", "return { main = function() return {} end }")];
    plugin(&v, "x", "hosts: [api.example.com]\nread: {allow: [notes/]}\n", main).await;
    let text = plugin::plan(&v, "plugins/x", None).await.unwrap()[0].describe().to_string();
    assert!(
        text.contains(
            "WARNING:  it can read your vault and reach the network: what it reads could be sent to api.example.com"
        ),
        "{text}"
    );
    assert!(text.contains("  network:  https://api.example.com\n") && text.contains("  reads:    notes/\n"), "{text}");
    assert!(!text.contains("new since"), "nothing is deployed yet: {text}");
    deploy(&v, "x").await;

    plugin(&v, "x", "hosts: [api.example.com, api.other.com]\nsecrets: {KEY: api.other.com}\nread: all\n", main).await;
    let env = s.0.join("x.env");
    std::fs::write(&env, "OTHER=1\n").unwrap();
    let text = plugin::plan(&v, "plugins/x", Some(&env)).await.unwrap()[0].describe().to_string();
    let new = text.split("new since the deployed version:\n").nth(1).unwrap_or_else(|| panic!("{text}"));
    assert!(
        new.contains("    + network: https://api.other.com\n") && new.contains("    + secret: KEY → api.other.com\n"),
        "{text}"
    );
    assert!(!new.contains("+ network: https://api.example.com"), "an old grant isn't new: {text}");
    assert!(text.contains("reads:    the whole vault (including queries)"), "{text}");
    assert!(text.contains(&format!("missing secret: KEY (not in {})", env.display())), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plugins_skill_example_passes_its_checks() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let skill = include_str!("../src/seed/skills/plugins.md");
    let block =
        |lang: &str| skill.split(&format!("```{lang}\n")).nth(1).unwrap().split("```").next().unwrap().to_string();
    files(&v, &[("plugins/example/plugin.yaml", &block("yaml")), ("plugins/example/main.lua", &block("lua"))]).await;
    let plan = plugin::plan(&v, "plugins/example", None).await.unwrap();
    assert!(plan[0].describe().contains("secrets:  EXAMPLE_API_KEY → api.example.com"), "{}", plan[0].describe());
    let input = json!({"id": "1", "title": "One", "body": "Text"});
    let dry = plugin::Options { dry_run: true, ..Default::default() };
    let o = plugin::invoke(&v, "plugins/example", "main", input.clone(), Caller::Cli, dry).await.unwrap();
    assert_eq!(o.writes, ["put example/1.md (note)"], "{o:?}");
    plugin::apply(&v, &plan).await.unwrap();
    let o = invoke(&v, "example", input).await;
    assert_eq!(o.output, Some(json!({"path": "example/1.md"})), "{o:?}");
    let n = dreams::entity::get(&v, "example/1.md").await.unwrap();
    assert_eq!((n.text(dreams::note::TITLE), n.text(dreams::note::CONTENT)), (Some("One"), Some("Text")));
}

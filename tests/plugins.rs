//! Plugins: sandboxed Luau against a real vault.

use dreams::import::{self, Options};
use dreams::plugin::{self, Caller, Outcome};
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

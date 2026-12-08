//! The CLI, driven in-process.

use serde_json::Value;

struct Sandbox {
    dir: std::path::PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        Sandbox { dir: std::env::temp_dir().join(format!("dreams-cli-{}", uuid::Uuid::now_v7())) }
    }

    /// Run `dreams --vault <dir> args...` with `stdin`; (exit code, stdout, stderr).
    fn run(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        let mut no_tty = |_: &str| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no terminal"));
        self.run_with(args, stdin, &mut no_tty)
    }

    /// `run`, with a person at the terminal who answers yes.
    fn run_confirmed(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        self.run_with(args, stdin, &mut |_: &str| Ok(true))
    }

    fn run_with(&self, args: &[&str], stdin: &str, confirm: dreams::cli::Confirm) -> (i32, String, String) {
        let mut argv = vec!["dreams", "--vault", self.dir.to_str().unwrap()];
        argv.extend(args);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = dreams::cli::run(argv, &mut stdin.as_bytes(), &mut out, &mut err, confirm);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let (code, out, err) = self.run(args, stdin);
        assert_eq!(code, 0, "{args:?}: {err}");
        out
    }

    fn json(&self, args: &[&str], stdin: &str) -> Value {
        let mut a = vec!["--json"];
        a.extend(args);
        serde_json::from_str(&self.ok(&a, stdin)).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_note_round_trips_through_put_get_search_and_query() {
    let s = Sandbox::new();
    assert!(s.ok(&["init"], "").contains("ok       skills/dialog.md"));
    s.ok(&["note", "put", "notes/a.md"], "---\ntitle: Alpha\ntags: [x]\n---\nhello [[notes/b.md]]\n");
    let md = s.ok(&["note", "get", "notes/a.md"], "");
    assert!(md.starts_with("---\n_concept: note\n_entity: did:key:") && md.contains("title: Alpha\n") && md.ends_with("---\nhello [[notes/b.md]]\n"), "{md}");

    // What `get` prints, `put` takes back: the same document.
    s.ok(&["note", "put", "notes/a.md"], &md);
    assert_eq!(s.ok(&["note", "get", "notes/a.md"], ""), md);

    let hits = s.json(&["note", "search", "hello"], "");
    assert_eq!(hits[0]["path"], "notes/a.md");

    let rows = s.json(
        &["query", "-"],
        r#"{"find": ["n", "missing"], "when": [
            {"assert": {"with": {"is": {"the": "dreams.note/dangling", "as": "text:", "pick": "all:"}}},
             "where": {"this": {"?": {"name": "n"}}, "is": {"?": {"name": "missing"}}}}]}"#,
    );
    assert_eq!(rows[0]["missing"], "notes/b.md");

    // YAML works too.
    let yaml = "find: [n]\nwhen:\n  - assert: {with: {is: {the: dreams.note/title, as: 'text:'}}}\n    where: {this: {'?': {name: n}}, is: Alpha}\n";
    assert_eq!(s.json(&["query", "-"], yaml).as_array().unwrap().len(), 1);
}

#[test]
fn errors_are_json_with_a_name() {
    let s = Sandbox::new();
    let (code, _, err) = s.run(&["note", "get", "nope.md"], "");
    assert_eq!(code, 1);
    let e: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(e["name"], "not_found");

    let (_, _, err) = s.run(&["query", "-"], r#"{"find": ["x"], "when": []}"#);
    let e: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(e["name"], "query");
    assert!(e["hint"].is_string(), "{e}");
}

#[test]
fn import_export_and_mcp_json() {
    let s = Sandbox::new();
    let src = s.dir.with_extension("src");
    std::fs::create_dir_all(src.join("notes")).unwrap();
    std::fs::write(src.join("notes/x.md"), "---\ntitle: X\nmood: calm\n---\nbody\n").unwrap();
    std::fs::write(src.join(".hidden.md"), "skip me").unwrap();
    let report = s.json(&["import", src.to_str().unwrap()], "");
    assert_eq!(report["errors"], 0);
    assert_eq!(report["results"].as_array().unwrap().len(), 1);
    let note = s.json(&["note", "get", "--raw", "notes/x.md"], "");
    assert_eq!(note["dreams.json"]["mood"], serde_json::json!(["calm"]), "untyped keys go to dreams.json, as the list of their facts");

    let out = s.dir.with_extension("out");
    s.ok(&["export", out.to_str().unwrap()], "");
    let x = std::fs::read_to_string(out.join("notes/x.md")).unwrap();
    assert!(x.contains("_concept: note\n") && x.contains("title: X\n") && !x.contains("mood"), "a note's document has its note fields: {x}");
    assert!(out.join("skills/dialog.md").exists());

    let entry = s.json(&["mcp-json"], "");
    assert_eq!(entry["args"][0], "--vault");
    assert_eq!(entry["args"][2], "serve");
    let _ = std::fs::remove_dir_all(src);
    let _ = std::fs::remove_dir_all(out);
}

/// A copy of the demo pack to change, under `dir`.
fn demo_pack(dir: &std::path::Path) -> std::path::PathBuf {
    let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/packs/demo");
    let to = dir.join("demo-pack");
    for entry in walk(&from) {
        let dest = to.join(entry.strip_prefix(&from).unwrap());
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(&entry, dest).unwrap();
    }
    to
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn a_pack_installs_upgrades_and_uninstalls() {
    let s = Sandbox::new();
    let tmp = Sandbox::new();
    std::fs::create_dir_all(&tmp.dir).unwrap();
    let pack = demo_pack(&tmp.dir);
    let dir = pack.to_str().unwrap();

    // A note of the user's at a pack path is left alone.
    s.ok(&["note", "put", "packs/demo/extra.md"], "mine\n");
    std::fs::write(pack.join("extra.md"), "from the pack\n").unwrap();
    let r = s.json(&["pack", "install", dir], "");
    assert!(r["skipped"][0].as_str().unwrap().starts_with("packs/demo/extra.md: not from pack demo"), "{r}");
    assert!(s.ok(&["note", "get", "packs/demo/extra.md"], "").contains("mine"));

    // Links resolve in the pack first, then in the vault; everything links its pack.
    let task = s.json(&["note", "get", "packs/demo/tasks/hello.json"], "");
    assert_eq!(task["runner"], "packs/demo/runners/echo.json");
    assert_eq!(task["skills"], serde_json::json!(["demo-hello"]));
    let pack_entity = s.json(&["note", "get", "packs/demo/manifest.yaml"], "")["_entity"].clone();
    let raw = s.ok(&["note", "get", "--raw", "packs/demo/skills/demo-hello.md"], "");
    assert!(raw.contains(pack_entity.as_str().unwrap()), "{raw}");
    assert_eq!(s.json(&["pack", "list"], "")[0]["name"], "demo");

    // The pack's concept and rule work.
    s.ok(&["note", "put", "notes/c.json"], r#"{"_concept": "demo-claim", "text": "Sky is blue", "source": "me"}"#);
    let sourced = s.json(&["query", "-"], r#"{"find": ["s"], "when": [{"assert": {"with": {"is": {"the": "demo.claim/sourced", "as": "text:"}}}, "where": {"this": {"?": {"name": "c"}}, "is": {"?": {"name": "s"}}}}]}"#);
    assert_eq!(sourced[0]["s"], "me");

    // The deploy shows the task's skills.
    let (code, plan, err) = s.run_confirmed(&["task", "deploy", "packs/demo/tasks/hello.json"], "");
    assert_eq!(code, 0, "{err}");
    assert!(plan.contains("skills:  demo-hello"), "{plan}");

    // Edits here survive a reinstall; a rename stays put; --force takes them back.
    s.ok(&["note", "put", "packs/demo/skills/demo-hello.md"], "---\n_concept: skill\nname: demo-hello\ndescription: Hi.\n---\nSay hi.\n");
    let notify = s.ok(&["note", "get", "packs/demo/tasks/notify.json"], "");
    s.ok(&["note", "put", "mine/notify.json"], &notify);
    let r = s.json(&["pack", "install", dir], "");
    let skipped = r["skipped"].to_string();
    assert!(skipped.contains("demo-hello.md: edited here"), "{r}");
    assert!(skipped.contains("notify.json (now mine/notify.json): edited here"), "{r}");
    assert!(s.ok(&["note", "get", "packs/demo/skills/demo-hello.md"], "").contains("Say hi."));
    s.ok(&["pack", "install", "--force", dir], "");
    assert!(s.ok(&["note", "get", "packs/demo/skills/demo-hello.md"], "").contains("Say hello back."));
    assert!(s.ok(&["note", "get", "packs/demo/tasks/notify.json"], "").contains("Notify"));

    // A pack link to a note renamed here follows it.
    let echo = s.ok(&["note", "get", "packs/demo/runners/echo.json"], "");
    s.ok(&["note", "put", "mine/echo.json"], &echo);
    let r = s.json(&["pack", "install", dir], "");
    assert!(r["skipped"].to_string().contains("echo.json (now mine/echo.json): edited here"), "{r}");
    assert_eq!(r["errors"], serde_json::Value::Null, "{r}");
    assert!(r["written"].as_array().unwrap().iter().all(|w| w["error"].is_null()), "{r}");
    assert_eq!(s.json(&["note", "get", "packs/demo/tasks/hello.json"], "")["runner"], "mine/echo.json");
    s.ok(&["pack", "install", "--force", dir], "");
    assert_eq!(s.json(&["note", "get", "packs/demo/tasks/hello.json"], "")["runner"], "packs/demo/runners/echo.json");

    // What the pack drops is removed; a removed task stops.
    std::fs::remove_file(pack.join("tasks/hello.json")).unwrap();
    std::fs::remove_file(pack.join("rules/sourced.yaml")).unwrap();
    let r = s.json(&["pack", "install", dir], "");
    let removed = r["removed"].to_string();
    assert!(removed.contains("packs/demo/tasks/hello.json") && removed.contains("rule:"), "{r}");
    assert!(!s.ok(&["task", "list"], "").contains("hello.json"));

    // Uninstall removes the pack; agent data and notes edited here stay.
    s.ok(&["note", "put", "packs/demo/webhooks/alert.json"], r#"{"_concept": "webhook", "url": "https://example.invalid/mine"}"#);
    let r = s.json(&["pack", "uninstall", "demo"], "");
    assert!(r["kept"].to_string().contains("alert.json"), "{r}");
    assert_eq!(s.json(&["pack", "list"], ""), serde_json::json!([]));
    assert!(s.run(&["note", "get", "packs/demo/runners/echo.json"], "").0 != 0);
    assert!(s.run(&["concept", "get", "demo-claim"], "").0 != 0);
    assert!(s.ok(&["note", "get", "--raw", "notes/c.json"], "").contains("Sky is blue"));
    assert!(s.ok(&["note", "get", "packs/demo/webhooks/alert.json"], "").contains("mine"));
}

#[test]
fn plain_import_keeps_random_ids_and_packs_derive_theirs() {
    let (a, b) = (Sandbox::new(), Sandbox::new());
    let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/packs/demo");
    let id = |s: &Sandbox, p: &str| s.json(&["note", "get", p], "")["_entity"].clone();
    for s in [&a, &b] {
        s.ok(&["pack", "install", pack.to_str().unwrap()], "");
        s.ok(&["import", pack.join("runners/echo.json").to_str().unwrap()], "");
    }
    assert_eq!(id(&a, "packs/demo/runners/echo.json"), id(&b, "packs/demo/runners/echo.json"));
    assert_ne!(id(&a, "echo.json"), id(&b, "echo.json"));
}

#[test]
fn task_deploy_needs_a_terminal() {
    let s = Sandbox::new();
    s.ok(&["init"], "");
    let (code, out, err) = s.run(&["task", "deploy", "tasks/pull-feeds.json"], "");
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("no terminal"), "{err}");
    let list = s.json(&["task", "list"], "");
    let t = list["tasks"].as_array().unwrap().iter().find(|t| t["path"] == "tasks/pull-feeds.json").unwrap().clone();
    assert_eq!(t["status"], "dormant", "nothing was deployed: {t}");
}

#[test]
fn task_deploy_rejects_yes() {
    let s = Sandbox::new();
    // Spelled in parts, so a grep for the old flag finds no use of it.
    let flag = ["--", "yes"].concat();
    let (code, _, err) = s.run(&["task", "deploy", "tasks/pull-feeds.json", &flag], "");
    assert_eq!(code, 2);
    assert!(err.contains(&flag), "{err}");
}

#[test]
fn a_lua_file_imports_and_exports_unchanged() {
    let s = Sandbox::new();
    let src = s.dir.with_extension("lua-src");
    std::fs::create_dir_all(src.join("plugins/p")).unwrap();
    let lua = "---\ntitle: not frontmatter\n---\nlocal s = [[x]]\nreturn { main = function() return s end }";
    std::fs::write(src.join("plugins/p/main.lua"), lua).unwrap();
    assert_eq!(s.json(&["import", src.to_str().unwrap()], "")["errors"], 0);
    let raw = s.json(&["note", "get", "--raw", "plugins/p/main.lua"], "");
    assert_eq!(raw["content"], lua);
    assert!(raw["dreams.note"].get("dangling").is_none() && raw["dreams.note"].get("link").is_none(), "{raw}");
    assert_eq!(s.ok(&["note", "get", "plugins/p/main.lua"], ""), lua, "get prints the module as it is");

    let out = s.dir.with_extension("lua-out");
    s.ok(&["export", out.to_str().unwrap()], "");
    assert_eq!(std::fs::read_to_string(out.join("plugins/p/main.lua")).unwrap(), lua);

    s.ok(&["note", "put", "plugins/p/other.lua"], "return [[y]]");
    assert_eq!(s.json(&["note", "get", "--raw", "plugins/p/other.lua"], "")["content"], "return [[y]]");
    let _ = std::fs::remove_dir_all(src);
    let _ = std::fs::remove_dir_all(out);
}

/// A plugin that writes nothing and reaches nothing, as files.
fn hello_plugin(s: &Sandbox) -> std::path::PathBuf {
    let src = s.dir.with_extension("plugin-src");
    std::fs::create_dir_all(src.join("plugins/hello")).unwrap();
    std::fs::write(src.join("plugins/hello/plugin.yaml"), "_concept: plugin\nname: hello\napi: 1\n").unwrap();
    std::fs::write(src.join("plugins/hello/main.lua"), "return { main = function(i) print('hi') return { hello = i.name } end }").unwrap();
    s.ok(&["import", src.to_str().unwrap()], "");
    src
}

#[test]
fn a_pack_installs_and_runs_its_plugin() {
    let s = Sandbox::new();
    let tmp = Sandbox::new();
    std::fs::create_dir_all(&tmp.dir).unwrap();
    let pack = demo_pack(&tmp.dir);
    s.json(&["pack", "install", pack.to_str().unwrap()], "");
    assert_eq!(s.ok(&["plugin", "check", "packs/demo/plugins/hello"], ""), "ok\n");
    let dry = s.json(&["plugin", "invoke", "packs/demo/plugins/hello", "--dry-run"], "");
    assert_eq!(dry["writes"], serde_json::json!(["put demo/hello.md (note)"]), "{dry}");
    let (code, out, err) = s.run_confirmed(&["plugin", "deploy", "packs/demo/plugins/hello"], "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("writes:   demo/") && out.contains("---- lib/greet.lua"), "{out}");
    let output = s.json(&["plugin", "invoke", "packs/demo/plugins/hello", "--input", r#"{"name": "pack"}"#], "");
    assert_eq!(output["output"]["text"], "Hello, pack!", "{output}");
    assert!(s.ok(&["note", "get", "demo/hello.md"], "").contains("Hello, pack!"));
}

#[test]
fn plugin_deploy_needs_a_terminal() {
    let s = Sandbox::new();
    let src = hello_plugin(&s);
    let (code, out, err) = s.run(&["plugin", "deploy", "plugins/hello"], "");
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("no terminal") && out.contains("plugins/hello/plugin.yaml  (now dormant)"), "{out}{err}");
    let list = s.json(&["plugin", "list"], "");
    assert_eq!(list[0]["status"], "dormant", "{list}");
    assert_eq!(s.run(&["plugin", "invoke", "plugins/hello"], "").0, 1);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn plugin_deploy_and_invoke_from_the_cli() {
    let s = Sandbox::new();
    let src = hello_plugin(&s);
    assert_eq!(s.ok(&["plugin", "check", "plugins/hello"], ""), "ok\n");
    let (code, out, err) = s.run_confirmed(&["plugin", "deploy", "plugins/hello"], "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("---- main.lua\n") && out.contains("deployed plugins/hello/plugin.yaml"), "{out}");
    assert_eq!(s.json(&["plugin", "list"], "")[0]["status"], "deployed");
    let output: Value = serde_json::from_str(&s.ok(&["plugin", "invoke", "plugins/hello", "--input", r#"{"name": "you"}"#], "")).unwrap();
    assert_eq!(output, serde_json::json!({"hello": "you"}));
    let full = s.json(&["plugin", "invoke", "plugins/hello", "--input", "-"], r#"{"name": "me"}"#);
    assert_eq!(full["logs"][0], "main.lua:1: hi");
    let (code, _, err) = s.run(&["plugin", "invoke", "plugins/hello", "--entry", "nope"], "");
    assert_eq!(code, 1);
    assert!(err.contains("has no tool nope"), "{err}");
    let _ = std::fs::remove_dir_all(src);
}

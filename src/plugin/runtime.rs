//! The plugin runtime (SPEC §10.7): one sandboxed Luau state per
//! invocation, with a deadline, a memory limit, and the host API as modules
//! that `require("@dreams/<name>")` returns. Nothing else is added to the
//! globals but `print`, which logs.
//!
//! mlua 0.11.6, confirmed: `Lua::sandbox(true)` makes the globals and the
//! built-in libraries read-only and gives the main thread a writable proxy
//! over them; `Lua::set_memory_limit` fails allocations past the limit with
//! `Error::MemoryError`; `Lua::set_interrupt` runs on calls and loop
//! back-edges, and an `Err` it returns is raised in the running code
//! (`VmState::Continue` goes on); `Chunk::set_name("@path")` makes errors
//! read `path:line: …`; `Chunk::set_mode(ChunkMode::Text)` refuses bytecode
//! ("attempt to load a binary chunk"); `LuaSerdeExt::{to_value, from_value}`
//! carry JSON, with `Value::NULL` for null and the array metatable marking
//! arrays; `Lua::scope` lets host functions borrow the invocation;
//! `Table::set_readonly` locks a table.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::{ChunkMode, Function, Lua, LuaSerdeExt, Scope, Table, Value, Variadic, VmState};
use serde::Serialize;
use serde_json::Value as Json;

use crate::plugin::{Code, schema};
use crate::vault::Vault;

/// Who invoked a plugin: `ctx.caller`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Caller {
    Cli,
    Agent,
    Task,
}

/// What the network may reach beyond a manifest's grants. Production is
/// the default; only tests loosen it, to talk to a local server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    pub https_only: bool,
    pub allow_private: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { https_only: true, allow_private: false }
    }
}

/// One call of one entry of a frozen plugin.
pub struct Invocation<'a> {
    pub code: &'a Code,
    /// The live plugin's folder: writes into it are refused.
    pub folder: &'a str,
    /// `main` or a tool's name.
    pub entry: &'a str,
    pub input: Json,
    pub caller: Caller,
    pub id: String,
    /// Opened as the caller's session: writes are stamped with it.
    pub vault: &'a Vault,
    /// From the env file; empty without one. Only declared secrets are read from it.
    pub env: Vec<(String, String)>,
    pub dry_run: bool,
    /// False in a dry run of a plugin that isn't deployed: no request at all.
    pub network: bool,
    pub policy: Policy,
}

/// What an invocation did. Every secret value is replaced by its `$NAME`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Outcome {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub logs: Vec<String>,
    /// Requests made, or not made in a dry run.
    pub requests: Vec<String>,
    /// Writes made, or not made in a dry run.
    pub writes: Vec<String>,
    /// It broke a grant or its budget: its result was discarded.
    pub violated: bool,
}

/// What `main.lua` exports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Exports {
    pub main: bool,
    pub tools: Vec<String>,
}

const MAX_LOG_LINES: usize = 1000;
const MAX_LOG_BYTES: usize = 64 * 1024;
/// The budget `plugin check` runs `main.lua`'s top level with.
const CHECK_TIME: Duration = Duration::from_secs(1);
const CHECK_MEMORY: usize = 16 << 20;

/// Globals Luau has that a plugin must not: they reach outside the sandbox,
/// load code, or replace the environment.
const REMOVED: [&str; 12] = [
    "os",
    "io",
    "debug",
    "load",
    "loadstring",
    "dofile",
    "loadfile",
    "getfenv",
    "setfenv",
    "newproxy",
    "gcinfo",
    "require",
];

/// State the host functions and the interrupt share.
#[derive(Default)]
pub(crate) struct Shared {
    pub violation: Option<String>,
    pub logs: Vec<String>,
    log_bytes: usize,
    logs_dropped: bool,
    pub requests: Vec<String>,
    pub writes: Vec<String>,
    pub sent: u32,
}

impl Shared {
    /// Record the first violation; later ones are its consequences.
    pub fn violate(&mut self, message: &str) {
        self.violation.get_or_insert_with(|| message.to_string());
    }

    fn log(&mut self, line: String) {
        if self.logs.len() >= MAX_LOG_LINES || self.log_bytes + line.len() > MAX_LOG_BYTES {
            if !self.logs_dropped {
                self.logs_dropped = true;
                self.logs
                    .push(format!("(more log lines dropped: at most {MAX_LOG_LINES} lines or {MAX_LOG_BYTES} bytes)"));
            }
            return;
        }
        self.log_bytes += line.len();
        self.logs.push(line);
    }
}

/// What the host functions of one state see.
pub(crate) struct Host<'a> {
    pub inv: &'a Invocation<'a>,
    pub shared: Rc<RefCell<Shared>>,
    /// `plugin check`: capabilities fail, pure helpers work.
    pub checking: bool,
    pub deadline: Instant,
}

impl Host<'_> {
    /// Refuse a capability while checking, or once a violation happened.
    pub fn guard(&self, lua: &Lua) -> mlua::Result<()> {
        if self.checking {
            return Err(fail(lua, "capabilities aren't available while checking"));
        }
        match &self.shared.borrow().violation {
            Some(v) => Err(fail(lua, v)),
            None => Ok(()),
        }
    }

    /// Record a violation and raise it.
    pub fn violate(&self, lua: &Lua, message: &str) -> mlua::Error {
        let located = format!("{}{message}", here(lua));
        self.shared.borrow_mut().violate(&located);
        mlua::Error::runtime(located)
    }

    /// Refuse a helper's input over the response limit: it runs in Rust,
    /// outside the Lua memory limit.
    fn sized(&self, lua: &Lua, bytes: &[u8]) -> mlua::Result<()> {
        let max = self.inv.code.manifest.limits.response;
        if bytes.len() > max {
            return Err(fail(
                lua,
                &format!("input of {} bytes is over the response limit of {max} bytes", bytes.len()),
            ));
        }
        Ok(())
    }
}

/// A Lua error naming the plugin's file and line that called the host.
pub fn fail(lua: &Lua, message: &str) -> mlua::Error {
    mlua::Error::runtime(format!("{}{message}", here(lua)))
}

/// `lib/x.lua:12: ` for the Lua code calling into the host, or nothing.
fn here(lua: &Lua) -> String {
    // Past the host's own frames: `[C]`, and `[host]`, the wrapper.
    for level in 1..8 {
        let at = lua.inspect_stack(level, |d| {
            let src = d.source().short_src.map(|s| s.to_string()).unwrap_or_default();
            (src, d.current_line())
        });
        match at {
            Some((src, Some(line))) if !src.is_empty() && !src.starts_with('[') => return format!("{src}:{line}: "),
            Some(_) => continue,
            None => break,
        }
    }
    String::new()
}

/// An error as a person reads it: the innermost cause, without a traceback.
pub fn message(e: &mlua::Error) -> String {
    let text = match e {
        mlua::Error::CallbackError { cause, .. } => return message(cause),
        mlua::Error::WithContext { cause, .. } => return message(cause),
        mlua::Error::RuntimeError(m) => m.clone(),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::MemoryError(_) => "out of memory".to_string(),
        other => other.to_string(),
    };
    let text = text.split("\nstack traceback:").next().unwrap_or_default();
    text.strip_prefix("runtime error: ").unwrap_or(text).trim_end().to_string()
}

/// Run one invocation to its outcome. Errors never escape: they are the
/// outcome's `error`. The Lua state lives on this thread only, so the
/// invocation blocks it; vault calls drive their futures from here.
// ponytail: one worker thread per invocation, held for its run; move to mlua's async if many run at once.
pub async fn invoke(inv: Invocation<'_>) -> Outcome {
    tokio::task::block_in_place(|| run(&inv))
}

fn run(inv: &Invocation) -> Outcome {
    let limits = &inv.code.manifest.limits;
    let shared = Rc::new(RefCell::new(Shared::default()));
    let entry = inv.code.manifest.entry(inv.entry);
    let result = (|| {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(s) = &entry.input {
            schema::validate(s, &inv.input).map_err(|e| format!("input {e}"))?;
        }
        let budget = Duration::from_secs(limits.timeout);
        let ran = sandboxed(inv, budget, limits.memory, false, &shared, |lua, require| {
            let exports: Table = require.call("main")?;
            let f: Function = match inv.entry {
                "main" => exports.get("main")?,
                tool => exports.get::<Table>("tools")?.get(tool)?,
            };
            let ctx = lua.create_table()?;
            ctx.set("caller", lua.to_value(&inv.caller)?)?;
            ctx.set("id", inv.id.as_str())?;
            ctx.set("dry_run", inv.dry_run)?;
            let out: Value = f.call((lua.to_value(&inv.input)?, ctx))?;
            lua.from_value::<Json>(out)
                .map_err(|e| mlua::Error::runtime(format!("the output isn't JSON: {}", message(&e))))
        });
        let out = tidy(ran.map_err(|e| message(&e))?);
        if let Some(s) = &entry.output {
            schema::validate(s, &out).map_err(|e| format!("output {e}"))?;
        }
        Ok(out)
    })();
    let shared = Rc::try_unwrap(shared).map(RefCell::into_inner).unwrap_or_default();
    let mut outcome = Outcome {
        logs: shared.logs,
        requests: shared.requests,
        writes: shared.writes,
        violated: shared.violation.is_some(),
        ..Default::default()
    };
    match (shared.violation, result) {
        (Some(v), _) => outcome.error = Some(v),
        (None, Ok(out)) => outcome.output = Some(out),
        (None, Err(e)) => outcome.error = Some(e),
    }
    redact(&mut outcome, &secrets(inv));
    outcome
}

/// What `main.lua` exports, run at top level with every capability failing,
/// in one second and 16 MiB.
pub fn exports(code: &Code, vault: &Vault) -> Result<Exports, String> {
    let inv = Invocation {
        code,
        folder: "",
        entry: "main",
        input: Json::Null,
        caller: Caller::Cli,
        id: String::new(),
        vault,
        env: Vec::new(),
        dry_run: true,
        network: false,
        policy: Policy::default(),
    };
    let shared = Rc::new(RefCell::new(Shared::default()));
    let found = sandboxed(&inv, CHECK_TIME, CHECK_MEMORY, true, &shared, |_, require| {
        let exports: Value = require.call("main")?;
        let Value::Table(exports) = exports else {
            return Err(mlua::Error::runtime("main.lua must return a table"));
        };
        let main = matches!(exports.get::<Value>("main")?, Value::Function(_));
        let mut tools = Vec::new();
        match exports.get::<Value>("tools")? {
            Value::Nil => {}
            Value::Table(t) => {
                for pair in t.pairs::<Value, Value>() {
                    let (k, v) = pair?;
                    let name = k.to_string()?;
                    if !matches!(v, Value::Function(_)) {
                        return Err(mlua::Error::runtime(format!("tools.{name} must be a function")));
                    }
                    tools.push(name);
                }
            }
            _ => return Err(mlua::Error::runtime("tools must be a table of functions")),
        }
        tools.sort();
        Ok(Exports { main, tools })
    });
    found.map_err(|e| message(&e))
}

/// A fresh state with the budget and the host modules, sandboxed; `body`
/// gets it and our `require`.
fn sandboxed<R>(
    inv: &Invocation,
    budget: Duration,
    memory: usize,
    checking: bool,
    shared: &Rc<RefCell<Shared>>,
    body: impl FnOnce(&Lua, &Function) -> mlua::Result<R>,
) -> mlua::Result<R> {
    let lua = Lua::new();
    lua.set_memory_limit(memory)?;
    let deadline = Instant::now() + budget;
    let timed_out = format!("timed out after {}", inv.code.manifest.limits.timeout_text);
    let watch = shared.clone();
    lua.set_interrupt(move |_| {
        if Instant::now() < deadline {
            return Ok(VmState::Continue);
        }
        if let Ok(mut s) = watch.try_borrow_mut() {
            s.violate(&timed_out);
        }
        Err(mlua::Error::runtime(&timed_out))
    });
    let globals = lua.globals();
    for name in REMOVED {
        globals.set(name, Value::Nil)?;
    }
    let host = Host { inv, shared: shared.clone(), checking, deadline };
    let result = lua.scope(|scope| {
        let modules = host_modules(&lua, scope, &host)?;
        globals.set("print", modules["log"].get::<Function>("info")?)?;
        globals.set(
            "collectgarbage",
            scope.create_function(|lua, what: Option<String>| match what.as_deref() {
                Some("count") => Ok(lua.used_memory() as f64 / 1024.0),
                _ => Err(fail(lua, "collectgarbage only counts: collectgarbage(\"count\")")),
            })?,
        )?;
        let wrap: Function = lua.load(WRAP).set_name("=[host]").set_mode(ChunkMode::Text).eval()?;
        let require: Function = wrap.call(require_fn(scope, &inv.code.modules, &inv.code.manifest.name, modules)?)?;
        globals.set("require", require.clone())?;
        lua.sandbox(true)?;
        body(&lua, &require)
    });
    // A memory error the plugin let escape is the limit, passed.
    if let Err(e) = &result
        && is_memory(e)
    {
        shared.borrow_mut().violate(&format!("used more than {} of memory", size_text(memory)));
    }
    result
}

fn is_memory(e: &mlua::Error) -> bool {
    match e {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::RuntimeError(m) => m.contains("not enough memory") || m.starts_with("memory error"),
        mlua::Error::CallbackError { cause, .. } | mlua::Error::WithContext { cause, .. } => is_memory(cause),
        _ => false,
    }
}

/// `require`: `@dreams/<name>` is a host module; anything else is a module
/// of the plugin, by its path from the plugin's root.
fn require_fn<'s>(
    scope: &'s Scope<'s, '_>,
    sources: &'s BTreeMap<String, String>,
    plugin: &'s str,
    hosts: HashMap<&'static str, Table>,
) -> mlua::Result<Function> {
    let loaded: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
    let loading: RefCell<Vec<String>> = RefCell::new(Vec::new());
    scope.create_function(move |lua, name: String| -> mlua::Result<Value> {
        if let Some(host) = name.strip_prefix("@dreams/") {
            return hosts
                .get(host)
                .cloned()
                .map(Value::Table)
                .ok_or_else(|| fail(lua, &format!("no host module {name}")));
        }
        if name.starts_with('@') {
            return Err(fail(lua, &format!("no host module {name}: host modules are @dreams/<name>")));
        }
        let path = module_path(&name).map_err(|e| fail(lua, &e))?;
        if let Some(v) = loaded.borrow().get(&path) {
            return Ok(v.clone());
        }
        if loading.borrow().contains(&path) {
            let mut chain = loading.borrow().clone();
            chain.push(path);
            return Err(fail(lua, &format!("require cycle: {}", chain.join(" → "))));
        }
        let Some(src) = sources.get(&path) else {
            return Err(fail(lua, &format!("module {path} not found in plugin {plugin}")));
        };
        loading.borrow_mut().push(path.clone());
        let result = lua.load(src.as_str()).set_name(format!("@{path}")).set_mode(ChunkMode::Text).call::<Value>(());
        loading.borrow_mut().pop();
        let v = match result? {
            Value::Nil => Value::Boolean(true),
            v => v,
        };
        loaded.borrow_mut().insert(path, v.clone());
        Ok(v)
    })
}

/// `./lib/exa`, `lib/exa` and `lib/exa.lua` are `lib/exa.lua`. No absolute
/// paths, no `..`.
pub fn module_path(name: &str) -> Result<String, String> {
    let trimmed = name.strip_prefix("./").unwrap_or(name);
    let parts: Vec<&str> = trimmed.split('/').collect();
    if name.starts_with('/') || trimmed.is_empty() || parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return Err(format!("require {name:?}: a module is a path from the plugin's root, with no . or .. parts"));
    }
    Ok(if trimmed.ends_with(".lua") { trimmed.to_string() } else { format!("{trimmed}.lua") })
}

/// Host functions' errors reach Lua as strings, as Lua's own do, so a
/// plugin can `pcall` one and match on its message.
const WRAP: &str = r#"
local pack, unpack, pcall, error, tostring, gsub = table.pack, table.unpack, pcall, error, tostring, string.gsub
return function(f)
  return function(...)
    local r = pack(pcall(f, ...))
    if r[1] then return unpack(r, 2, r.n) end
    error((gsub(tostring(r[2]), "^runtime error: ", "")), 0)
  end
end
"#;

/// Every host module, each a read-only table.
fn host_modules<'s>(
    lua: &Lua,
    scope: &'s Scope<'s, '_>,
    host: &'s Host<'s>,
) -> mlua::Result<HashMap<&'static str, Table>> {
    let mut modules = HashMap::new();
    let wrap: Function = lua.load(WRAP).set_name("=[host]").set_mode(ChunkMode::Text).eval()?;
    let table = |pairs: Vec<(&str, Value)>| -> mlua::Result<Table> {
        let t = lua.create_table()?;
        for (k, v) in pairs {
            let v = match v {
                Value::Function(f) => Value::Function(wrap.call(f)?),
                v => v,
            };
            t.set(k, v)?;
        }
        t.set_readonly(true);
        Ok(t)
    };
    let f = |func: Function| Value::Function(func);

    // @dreams/http
    let fetch = scope.create_function(|lua, args: Table| crate::plugin::http::fetch(lua, host, args))?;
    modules.insert("http", table(vec![("fetch", f(fetch))])?);

    // @dreams/vault
    use crate::plugin::host_vault as vault;
    let get = scope.create_function(|lua, a| vault::get(lua, host, a))?;
    let list = scope.create_function(|lua, a| vault::list(lua, host, a))?;
    let search = scope.create_function(|lua, a| vault::search(lua, host, a))?;
    let query = scope.create_function(|lua, a| vault::query(lua, host, a))?;
    let put = scope.create_function(|lua, a| vault::put(lua, host, a))?;
    let delete = scope.create_function(|lua, a| vault::delete(lua, host, a))?;
    modules.insert(
        "vault",
        table(vec![
            ("get", f(get)),
            ("list", f(list)),
            ("search", f(search)),
            ("query", f(query)),
            ("put", f(put)),
            ("delete", f(delete)),
        ])?,
    );

    // @dreams/json
    let encode = scope.create_function(|lua, v: Value| {
        let j: Json = lua.from_value(v).map_err(|e| fail(lua, &format!("json.encode: {}", message(&e))))?;
        Ok(tidy(j).to_string())
    })?;
    let decode = scope.create_function(|lua, s: mlua::String| {
        let j: Json = serde_json::from_slice(&s.as_bytes()).map_err(|e| fail(lua, &format!("json.decode: {e}")))?;
        lua.to_value(&j)
    })?;
    let array = scope.create_function(|lua, t: Table| {
        t.set_metatable(Some(lua.array_metatable()))?;
        Ok(t)
    })?;
    modules.insert(
        "json",
        table(vec![("encode", f(encode)), ("decode", f(decode)), ("array", f(array)), ("null", Value::NULL)])?,
    );

    // @dreams/log
    let log_line = |level: &'static str| {
        scope.create_function(move |lua, args: Variadic<Value>| {
            let mut parts = Vec::new();
            for a in args.iter() {
                parts.push(match a {
                    Value::LightUserData(u) if u.0.is_null() => "null".to_string(),
                    other => other.to_string()?,
                });
            }
            host.shared.borrow_mut().log(format!("{level}{}{}", here(lua), parts.join(" ")));
            Ok(())
        })
    };
    modules.insert("log", table(vec![("info", f(log_line("")?)), ("warn", f(log_line("warn: ")?))])?);

    // @dreams/time
    let now = scope.create_function(|_, ()| Ok(crate::vault::now_ms() as f64))?;
    let parse = scope.create_function(|lua, s: mlua::String| {
        host.sized(lua, &s.as_bytes())?;
        Ok(parse_time(&String::from_utf8_lossy(&s.as_bytes())).map(|ms| ms as f64))
    })?;
    let format = scope.create_function(|lua, ms: f64| {
        let ts = jiff::Timestamp::from_millisecond(ms as i64).map_err(|e| fail(lua, &format!("time.format: {e}")))?;
        Ok(ts.to_string())
    })?;
    modules.insert("time", table(vec![("now", f(now)), ("parse", f(parse)), ("format", f(format))])?);

    // @dreams/html
    let text = scope.create_function(|lua, s: mlua::String| {
        host.sized(lua, &s.as_bytes())?;
        Ok(crate::text::html_text(&String::from_utf8_lossy(&s.as_bytes())))
    })?;
    modules.insert("html", table(vec![("text", f(text))])?);

    // @dreams/url
    let normalize = scope.create_function(|lua, s: String| {
        host.sized(lua, s.as_bytes())?;
        normalize_url(&s).map_err(|e| fail(lua, &format!("url.normalize: {e}")))
    })?;
    modules.insert("url", table(vec![("normalize", f(normalize))])?);

    // @dreams/hash
    let sha256 = scope.create_function(|lua, (s, enc): (mlua::String, Option<String>)| {
        host.sized(lua, &s.as_bytes())?;
        use sha2::Digest as _;
        encode_digest(lua, &sha2::Sha256::digest(&s.as_bytes()[..]), enc.as_deref())
    })?;
    let hmac = scope.create_function(|lua, (key, s, enc): (mlua::String, mlua::String, Option<String>)| {
        host.sized(lua, &s.as_bytes())?;
        use hmac::{KeyInit as _, Mac as _};
        let mut mac =
            hmac::Hmac::<sha2::Sha256>::new_from_slice(&key.as_bytes()).map_err(|e| fail(lua, &e.to_string()))?;
        mac.update(&s.as_bytes());
        encode_digest(lua, &mac.finalize().into_bytes(), enc.as_deref())
    })?;
    modules.insert("hash", table(vec![("sha256", f(sha256)), ("hmac_sha256", f(hmac))])?);

    // @dreams/base64
    let b64_encode = scope.create_function(|lua, s: mlua::String| {
        host.sized(lua, &s.as_bytes())?;
        use base64::Engine as _;
        Ok(base64::engine::general_purpose::STANDARD.encode(&s.as_bytes()[..]))
    })?;
    let b64_decode = scope.create_function(|lua, s: mlua::String| {
        host.sized(lua, &s.as_bytes())?;
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&s.as_bytes()[..])
            .map_err(|e| fail(lua, &format!("base64.decode: {e}")))?;
        lua.create_string(bytes)
    })?;
    modules.insert("base64", table(vec![("encode", f(b64_encode)), ("decode", f(b64_decode))])?);

    Ok(modules)
}

fn encode_digest(lua: &Lua, bytes: &[u8], enc: Option<&str>) -> mlua::Result<String> {
    use base64::Engine as _;
    match enc.unwrap_or("hex") {
        "hex" => Ok(bytes.iter().map(|b| format!("{b:02x}")).collect()),
        "base64" => Ok(base64::engine::general_purpose::STANDARD.encode(bytes)),
        other => Err(fail(lua, &format!("encoding {other:?}: use \"hex\" or \"base64\""))),
    }
}

/// Unix ms of an RFC 3339 or RFC 2822 date; None for anything else.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(ts) = s.parse::<jiff::Timestamp>() {
        return Some(ts.as_millisecond());
    }
    jiff::fmt::rfc2822::parse(s).ok().map(|z| z.timestamp().as_millisecond())
}

/// A URL with its scheme and host lowercased, its default port, fragment and
/// `utm_*` parameters dropped, and the other parameters in their order.
pub fn normalize_url(s: &str) -> Result<String, String> {
    let mut url = url::Url::parse(s.trim()).map_err(|e| e.to_string())?;
    url.set_fragment(None);
    let kept: Vec<String> = url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty() && !p.split('=').next().unwrap_or_default().starts_with("utm_"))
        .map(str::to_string)
        .collect();
    let query = kept.join("&");
    url.set_query(if kept.is_empty() { None } else { Some(&query) });
    Ok(url.to_string())
}

/// JSON numbers Luau handed back as whole floats, as integers.
pub fn tidy(v: Json) -> Json {
    match v {
        Json::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9.0e15 => Json::from(f as i64),
            _ => Json::Number(n),
        },
        Json::Array(a) => Json::Array(a.into_iter().map(tidy).collect()),
        Json::Object(o) => Json::Object(o.into_iter().map(|(k, v)| (k, tidy(v))).collect()),
        other => other,
    }
}

/// The values of the secrets a plugin declares, with their names.
fn secrets(inv: &Invocation) -> Vec<(String, String)> {
    inv.env
        .iter()
        .filter(|(k, v)| !v.is_empty() && inv.code.manifest.secrets.contains_key(k))
        .map(|(k, v)| (format!("${k}"), v.clone()))
        .collect()
}

/// Every secret value in `outcome`, replaced by its `$NAME`.
fn redact(outcome: &mut Outcome, secrets: &[(String, String)]) {
    if secrets.is_empty() {
        return;
    }
    let clean = |s: &str| secrets.iter().fold(s.to_string(), |s, (name, value)| s.replace(value.as_str(), name));
    for line in outcome.logs.iter_mut().chain(outcome.requests.iter_mut()).chain(outcome.writes.iter_mut()) {
        *line = clean(line);
    }
    if let Some(e) = &mut outcome.error {
        *e = clean(e);
    }
    if let Some(out) = &outcome.output
        && let Ok(text) = serde_json::to_string(out)
    {
        let cleaned = clean(&text);
        if cleaned != text {
            outcome.output = serde_json::from_str(&cleaned).ok();
        }
    }
}

/// `33554432` as `32MiB`.
pub fn size_text(bytes: usize) -> String {
    match bytes {
        b if b >= 1 << 20 && b % (1 << 20) == 0 => format!("{}MiB", b >> 20),
        b if b >= 1 << 10 && b % (1 << 10) == 0 => format!("{}KiB", b >> 10),
        b => format!("{b}B"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_paths_are_from_the_root() {
        assert_eq!(module_path("./lib/exa").unwrap(), "lib/exa.lua");
        assert_eq!(module_path("lib/exa.lua").unwrap(), "lib/exa.lua");
        assert_eq!(module_path("main").unwrap(), "main.lua");
        for bad in ["/etc/x", "../x", "lib/../x", "", "a//b"] {
            assert!(module_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn urls_normalize() {
        assert_eq!(
            normalize_url("HTTPS://Example.COM:443/a?b=1&utm_source=x&c=2#frag").unwrap(),
            "https://example.com/a?b=1&c=2"
        );
        assert_eq!(normalize_url("http://x.com:80/?utm_medium=y").unwrap(), "http://x.com/");
    }
}

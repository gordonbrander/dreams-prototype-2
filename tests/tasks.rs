//! Tasks: deploy, triggers, leases and receipts against a real vault.

use std::time::Duration;

use dreams::concept;
use dreams::entity::{self, Facts, Set};
use dreams::task;
use dreams::vault::Vault;
use serde_json::{Map, Value as Json, json};

struct Sandbox(std::path::PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandbox() -> Sandbox {
    Sandbox(std::env::temp_dir().join(format!("dreams-tasks-{}", uuid::Uuid::now_v7())))
}

fn fields(pairs: &[(&str, Json)]) -> Map<String, Json> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// Write `f` (fields by name) at `path` through `concept`.
async fn put(v: &Vault, concept: &str, path: &str, f: &[(&str, Json)]) {
    let input = concept::Put { path: Some(path.into()), fields: fields(f), ..Default::default() };
    concept::put(v, concept, input, true).await.unwrap();
}

async fn note(v: &Vault, path: &str, content: &str) {
    put(v, "note", path, &[("content", json!(content))]).await;
}

const DANGLING: &str = r#"{"find": ["note", "missing"], "when": [
  {"assert": {"with": {"is": {"the": "dreams.note/dangling", "as": "text:", "pick": "all:"}}},
   "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "missing"}}}}]}"#;

/// `cat` echoes the prompt: the receipt's content is what the agent got.
async fn setup(v: &Vault, every: &str, when: Option<&str>) {
    put(v, "runner", "runners/cat.json", &[("command", json!("[\"cat\"]"))]).await;
    let mut f = vec![("runner", json!("runners/cat.json")), ("every", json!(every)), ("prompt", json!("look"))];
    if let Some(w) = when {
        f.push(("when", json!(w)));
    }
    put(v, "task", "tasks/t.json", &f).await;
}

async fn deploy(v: &Vault) {
    let plan = task::plan(v, Some("tasks/t.json")).await.unwrap();
    assert_eq!(plan.len(), 1);
    assert!(plan[0].describe().contains("command: cat"), "{}", plan[0].describe());
    task::apply(v, &plan).await.unwrap();
    assert!(task::plan(v, Some("tasks/t.json")).await.unwrap().is_empty(), "deployed as it is");
}

/// The task version a run ran.
fn ran(run: &Facts) -> dialog_artifacts::Value {
    run.first(task::RUN_VERSION).cloned().expect("a receipt links its version")
}

/// The newest run's prompt and version, after one requested tick.
async fn run_once(v: &Vault) -> (String, dialog_artifacts::Value) {
    task::request_run(v, "tasks/t.json").await.unwrap();
    let report = task::tick(v).await.unwrap();
    assert_eq!(report.fired.len(), 1, "{report:?}");
    assert_eq!(report.fired[0].exit_code, Some(0), "{report:?}");
    let run = task::runs(v, "tasks/t.json").await.unwrap().remove(0);
    (run.text(dreams::note::CONTENT).unwrap().to_string(), ran(&run))
}

#[tokio::test]
async fn an_edit_keeps_the_deployed_version_running() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    setup(&v, "1h", None).await;
    assert!(task::request_run(&v, "tasks/t.json").await.is_err(), "dormant tasks can't be requested");
    deploy(&v).await;

    assert!(task::tick(&v).await.unwrap().fired.is_empty(), "not due for an hour");
    let (prompt, first) = run_once(&v).await;
    assert_eq!(prompt, "look");
    let runs = task::runs(&v, "tasks/t.json").await.unwrap();
    assert!(runs[0].path().unwrap().starts_with("runs/tasks/t/"));
    assert!(runs[0].is_protected());
    assert!(task::tick(&v).await.unwrap().fired.is_empty(), "the request was used up");

    // An edit shows as changed, and the deployed version keeps running.
    put(&v, "task", "tasks/t.json", &[("prompt", json!("look again"))]).await;
    let list = task::list(&v).await.unwrap();
    let t = list.tasks.iter().find(|t| t.path == "tasks/t.json").unwrap();
    assert_eq!((t.status.as_str(), t.changed), ("deployed", true));
    assert_eq!(task::plan(&v, Some("tasks/t.json")).await.unwrap()[0].now, "changed");
    assert!(!list.scheduler.stale, "tick records itself");
    assert_eq!(run_once(&v).await, ("look".to_string(), first.clone()));

    // A redeploy runs the edit, as a new version.
    deploy(&v).await;
    let (prompt, second) = run_once(&v).await;
    assert_eq!(prompt, "look again");
    assert_ne!(second, first);

    // Versions are not tasks, and only the task is a task to a query.
    assert_eq!(task::entities(&v).await.unwrap().len(), 1);
    let q = json!({"find": ["t", "path"],
        "when": [{"assert": {"concept": "task"}, "where": {"this": {"?": {"name": "t"}}, "path": {"?": {"name": "path"}}}}]});
    let rows = dreams::notation::query(&v, &q, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    // Runner versions are not runners either.
    let runners = dreams::runner::all(&v).await.unwrap();
    assert_eq!(runners.iter().map(|r| r.path.0.as_str()).collect::<Vec<_>>(), ["runners/cat.json"]);
    // Every receipt is a member of the Run concept.
    assert_eq!(task::runs(&v, "tasks/t.json").await.unwrap().len(), 3);

    // A version is read-only over MCP, and an altered one doesn't run.
    let dialog_artifacts::Value::Entity(version) = second else { panic!("an entity") };
    assert!(entity::load(&v, &version).await.unwrap().is_protected());
    assert!(entity::writable("dreams.version/source", false).is_err());
    let extra = dreams::vault::assert(&version, "dreams.task/cwd", dialog_artifacts::Value::String("/tmp".into()), dialog_artifacts::Pick::Last);
    v.write_unstamped(vec![extra.unwrap()]).await.unwrap();
    task::request_run(&v, "tasks/t.json").await.unwrap();
    let t = task::evaluate(&v, &entity::resolve(&v, "tasks/t.json").await.unwrap(), dreams::vault::now_ms()).await.unwrap();
    assert!(t.error.as_deref().is_some_and(|e| e.contains("altered")), "{:?}", t.error);
    assert!(task::tick(&v).await.unwrap().fired.is_empty());
}

#[tokio::test]
async fn a_when_query_fires_on_new_rows_but_not_on_the_tasks_own_writes() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    note(&v, "notes/old.md", "[[old-missing.md]]").await;
    setup(&v, "1s", Some(DANGLING)).await;
    deploy(&v).await;
    // As the daemon does: the when query stands between ticks.
    let mut watches = task::Watches::default();

    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(task::tick_with(&v, &mut watches, None).await.unwrap().fired.is_empty(), "rows seen at deploy don't fire");

    note(&v, "notes/new.md", "see [[new-missing.md]]").await;
    let report = task::tick_with(&v, &mut watches, None).await.unwrap();
    assert_eq!(report.fired.len(), 1, "{report:?}");
    let run = task::runs(&v, "tasks/t.json").await.unwrap().remove(0);
    let prompt = run.text(dreams::note::CONTENT).unwrap();
    assert!(prompt.contains("Changed since last run:\n+ ") && prompt.contains("new-missing.md"), "{prompt}");
    assert!(!prompt.contains("old-missing.md"), "{prompt}");

    // The task's own session writes a dangling link: no wake.
    let entity = entity::resolve(&v, "tasks/t.json").await.unwrap();
    let agent = Vault::open_as(&s.0, &entity.to_string()).await.unwrap();
    note(&agent, "notes/mine.md", "[[mine-missing.md]]").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(task::tick_with(&v, &mut watches, None).await.unwrap().fired.is_empty(), "own writes don't wake the task");

    // Someone else's write still does.
    note(&v, "notes/other.md", "[[other-missing.md]]").await;
    assert_eq!(task::tick_with(&v, &mut watches, None).await.unwrap().fired.len(), 1);
}

#[tokio::test]
async fn a_task_is_a_member_of_the_task_concept() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    setup(&v, "1h", None).await;
    // No every: the concept requires one, so this is not a task.
    put(&v, "runner", "runners/x.json", &[("command", json!("[\"true\"]"))]).await;
    // Not a task, so written as raw facts.
    let x = entity::resolve(&v, "runners/x.json").await.unwrap();
    let raw = entity::Put::at("tasks/no-prompt.json").with("dreams.task/runner", Set::one(dialog_artifacts::Value::Entity(x)));
    entity::put(&v, raw, true).await.unwrap();
    assert_eq!(task::list(&v).await.unwrap().tasks.len(), 1, "no every, not a task");
    // A prompt is optional: with `every`, it is a task.
    let raw = dreams::vault::assert(
        &entity::resolve(&v, "tasks/no-prompt.json").await.unwrap(),
        "dreams.task/every",
        dialog_artifacts::Value::String("1h".into()),
        dialog_artifacts::Pick::Last,
    );
    v.write_unstamped(vec![raw.unwrap()]).await.unwrap();
    let paths: Vec<String> = task::list(&v).await.unwrap().tasks.into_iter().map(|t| t.path).collect();
    assert_eq!(paths, ["tasks/no-prompt.json", "tasks/t.json"], "every makes it a task; a prompt is optional");
    // A runner given as text, not an entity: not a task either.
    let raw = entity::Put::at("tasks/text-runner.json").with("dreams.task/every", Set::text("1h")).with("dreams.task/prompt", Set::text("hi"));
    entity::put(&v, raw, true).await.unwrap();
    let other = dreams::vault::assert(
        &entity::resolve(&v, "tasks/text-runner.json").await.unwrap(),
        "dreams.task/runner",
        dialog_artifacts::Value::String("runners/x.json".into()),
        dialog_artifacts::Pick::Last,
    );
    v.write_unstamped(vec![other.unwrap()]).await.unwrap();
    assert_eq!(task::list(&v).await.unwrap().tasks.len(), 2, "a text runner is not a task");
}

/// A local HTTP server that records each request (head, body) and answers
/// with the status it is set to.
struct Server {
    url: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    status: std::sync::Arc<std::sync::atomic::AtomicU16>,
    /// A body holding this text is answered 500.
    fail_on: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl Server {
    fn start() -> Server {
        use std::io::{BufRead, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let server = Server { url, seen: Default::default(), status: std::sync::Arc::new(200.into()), fail_on: Default::default() };
        let (seen, status, fail_on) = (server.seen.clone(), server.status.clone(), server.fail_on.clone());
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
                let body = String::from_utf8(body).unwrap();
                let failing = fail_on.lock().unwrap().as_ref().is_some_and(|f| body.contains(f.as_str()));
                seen.lock().unwrap().push((head.join("\n").to_ascii_lowercase(), body));
                let code = if failing { 500 } else { status.load(std::sync::atomic::Ordering::SeqCst) };
                let _ = write!(stream, "HTTP/1.1 {code} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });
        server
    }

    fn answer(&self, code: u16) {
        self.status.store(code, std::sync::atomic::Ordering::SeqCst);
    }

    fn bodies(&self) -> Vec<Json> {
        self.seen.lock().unwrap().iter().map(|(_, b)| serde_json::from_str(b).unwrap()).collect()
    }
}

#[tokio::test]
async fn a_webhook_posts_each_new_row_retries_failures_then_gives_up() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    let env = s.0.join("hook.env");
    std::fs::write(&env, format!("# test\nHOOK_URL={}\nexport TOKEN='abc'\n", server.url)).unwrap();
    put(&v, "webhook", "webhooks/h.json", &[
        ("url", json!("$HOOK_URL")),
        ("header", json!({"X-Token": "Bearer $TOKEN"})),
        ("body", json!({"text": "{missing} from {task}", "n": "$TOKEN"})),
    ])
    .await;
    put(&v, "task", "tasks/t.json", &[("runner", json!("webhooks/h.json")), ("every", json!("1s")), ("when", json!(DANGLING))]).await;

    // The deploy shows the request as written: names, never values.
    let plan = task::plan(&v, Some("tasks/t.json")).await.unwrap();
    let shown = plan[0].describe();
    assert!(shown.contains("request: POST $HOOK_URL") && shown.contains("{missing}"), "{shown}");
    assert!(!shown.contains("127.0.0.1") && !shown.contains("prompt:"), "{shown}");
    task::apply(&v, &plan).await.unwrap();
    let mut watches = task::Watches::default();

    // One request per new row, its body filled from the row.
    note(&v, "notes/a.md", "[[a \"quoted\".md]]").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let report = task::tick_with(&v, &mut watches, Some(&env)).await.unwrap();
    assert_eq!(report.fired.len(), 1, "{report:?}");
    assert!(report.fired[0].error.is_none(), "{report:?}");
    assert_eq!(server.bodies(), [json!({"text": "a \"quoted\".md from tasks/t.json", "n": "$TOKEN"})], "rows never pull in $VARS");
    let head = server.seen.lock().unwrap()[0].0.clone();
    assert!(head.starts_with("post /hook") && head.contains("x-token: bearer abc"), "{head}");
    let run = task::runs(&v, "tasks/t.json").await.unwrap().remove(0);
    let content = run.text(dreams::note::CONTENT).unwrap();
    assert!(content.contains("POST $HOOK_URL → 200") && !content.contains("127.0.0.1"), "{content}");

    // A failure keeps its rows: the next run sends them again.
    server.answer(500);
    note(&v, "notes/b.md", "[[b-missing.md]]").await;
    for attempt in 1..=3 {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let report = task::tick_with(&v, &mut watches, Some(&env)).await.unwrap();
        assert_eq!(report.fired.len(), 1, "attempt {attempt}: {report:?}");
        assert!(report.fired[0].error.as_deref().is_some_and(|e| e.contains("500")), "{report:?}");
    }
    let sent: Vec<Json> = server.bodies().into_iter().skip(1).collect();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|b| b["text"] == "b-missing.md from tasks/t.json"), "{sent:?}");

    // The third failure gives up: a dead letter, and the rows are spent.
    let run = task::runs(&v, "tasks/t.json").await.unwrap().remove(0);
    assert!(run.texts(dreams::note::TAG).contains(&task::DEAD_LETTER.to_string()));
    assert!(run.text(dreams::note::CONTENT).unwrap().contains("Not delivered") && run.text(dreams::note::CONTENT).unwrap().contains("b-missing.md"));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(task::tick_with(&v, &mut watches, Some(&env)).await.unwrap().fired.is_empty(), "a dead letter's rows are not sent again");
    assert_eq!(server.bodies().len(), 4);
}

#[tokio::test]
async fn a_failed_agent_run_keeps_its_rows() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    put(&v, "runner", "runners/fail.json", &[("command", json!(["sh", "-c", "cat; exit 1"]))]).await;
    put(&v, "task", "tasks/t.json", &[("runner", json!("runners/fail.json")), ("every", json!("1s")), ("when", json!(DANGLING))]).await;
    task::apply(&v, &task::plan(&v, Some("tasks/t.json")).await.unwrap()).await.unwrap();
    note(&v, "notes/a.md", "[[a-missing.md]]").await;
    let e = entity::resolve(&v, "tasks/t.json").await.unwrap();
    for (attempt, failures) in [(1, 1), (2, 2)] {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let report = task::tick(&v).await.unwrap();
        assert_eq!(report.fired.len(), 1, "attempt {attempt}");
        let run = task::runs(&v, "tasks/t.json").await.unwrap().remove(0);
        assert!(run.text(dreams::note::CONTENT).unwrap().contains("a-missing.md"), "the row is sent again");
        assert_eq!(task::state(&v, &e).await.unwrap().unwrap().failures, failures);
    }
}

#[tokio::test]
async fn a_webhook_does_not_resend_rows_it_delivered_before_a_failure() {
    let s = sandbox();
    let v = Vault::open(&s.0).await.unwrap();
    let server = Server::start();
    *server.fail_on.lock().unwrap() = Some("bad".into());
    put(&v, "webhook", "webhooks/h.json", &[("url", json!(server.url)), ("body", json!({"text": "{missing}"}))]).await;
    put(&v, "task", "tasks/t.json", &[("runner", json!("webhooks/h.json")), ("every", json!("1h")), ("when", json!(DANGLING))]).await;
    task::apply(&v, &task::plan(&v, Some("tasks/t.json")).await.unwrap()).await.unwrap();
    // Rows go in order: a-good.md, then b-bad.md, which fails.
    note(&v, "notes/a.md", "[[a-good.md]]").await;
    note(&v, "notes/b.md", "[[b-bad.md]]").await;
    let texts = || server.bodies().iter().map(|b| b["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    task::request_run(&v, "tasks/t.json").await.unwrap();
    assert!(task::tick(&v).await.unwrap().fired[0].error.is_some());
    assert_eq!(texts(), ["a-good.md", "b-bad.md"]);

    *server.fail_on.lock().unwrap() = None;
    task::request_run(&v, "tasks/t.json").await.unwrap();
    assert!(task::tick(&v).await.unwrap().fired[0].error.is_none());
    assert_eq!(texts(), ["a-good.md", "b-bad.md", "b-bad.md"], "only the row that failed is sent again");
}

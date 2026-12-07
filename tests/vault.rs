//! Notes, links, queries and validation against a real vault on disk.

use dreams::error::Error;
use dreams::concept::{self, Put};
use dreams::entity::{self, Set};
use dreams::note;
use dreams::notation::query;
use dreams::vault::Vault;
use serde_json::{Value as Json, json};

struct Sandbox(std::path::PathBuf);

impl Sandbox {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("dreams-test-{}", uuid::Uuid::now_v7()));
        Sandbox(dir)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn put(path: &str) -> Put {
    Put::at(path)
}

/// Write a note through the `note` concept.
async fn note_put(v: &Vault, put: Put) -> dreams::error::Result<dialog_artifacts::Entity> {
    concept::put(v, "note", put, false).await
}

async fn write(v: &Vault, path: &str, content: &str, tags: &[&str]) {
    note_put(v, put(path).field("content", json!(content)).field("tag", json!(tags))).await.unwrap();
}

async fn paths(v: &Vault, rule: Json, column: &str) -> Vec<String> {
    let mut out: Vec<String> =
        query(v, &rule, 100).await.unwrap().into_iter().map(|r| r[column].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}

fn backlinks_to(path: &str) -> Json {
    json!({"find": ["source", "path"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "target"}}, "is": path}},
        {"assert": {"with": {"is": {"the": "dreams.note/link", "as": "entity:", "pick": "all:"}}}, "where": {"this": {"?": {"name": "source"}}, "is": {"?": {"name": "target"}}}},
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "source"}}, "is": {"?": {"name": "path"}}}}]})
}

#[tokio::test]
async fn notes_round_trip_and_partial_updates_leave_other_fields_alone() {
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    write(&v, "notes/a.md", "hello\n", &["x", "y"]).await;
    note_put(&v, put("notes/a.md").field("title", json!("A"))).await.unwrap();

    let n = entity::get(&v, "notes/a.md").await.unwrap();
    assert_eq!(n.text(note::CONTENT), Some("hello\n"));
    assert_eq!(n.text(note::TITLE), Some("A"));
    let mut tags = n.texts(note::TAG);
    tags.sort();
    assert_eq!(tags, ["x", "y"]);
    assert!(n.updated() > 0);
    assert_eq!(n.text(dreams::vault::BY), Some(v.session().as_str()));
    let md = n.markdown();
    assert!(md.contains("dreams.note:") && md.ends_with("---\nhello\n"), "{md}");

    // Same entity by dreams:/// and by did.
    let by_uri = entity::get(&v, "dreams:///notes/a.md").await.unwrap();
    assert_eq!(by_uri.entity, n.entity);
    assert_eq!(entity::get(&v, &n.entity.to_string()).await.unwrap().entity, n.entity);

    // Tags are replaced as a set.
    note_put(&v, put("notes/a.md").field("tag", json!(["y"]))).await.unwrap();
    assert_eq!(entity::get(&v, "notes/a.md").await.unwrap().texts(note::TAG), ["y"]);

    entity::delete(&v, "notes/a.md", false).await.unwrap();
    assert!(matches!(entity::get(&v, "notes/a.md").await, Err(Error::NotFound { .. })));
}

#[tokio::test]
async fn links_survive_renames_and_dangling_links_resolve_when_the_note_appears() {
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    write(&v, "a.md", "see [[b]] and [[c]]", &[]).await;
    assert_eq!(entity::get(&v, "a.md").await.unwrap().texts(note::DANGLING).len(), 2);

    write(&v, "b.md", "I am b", &[]).await;
    let a = entity::get(&v, "a.md").await.unwrap();
    assert_eq!(a.texts(note::DANGLING), ["c"], "b's arrival resolved its dangling link");
    assert_eq!(paths(&v, backlinks_to("b.md"), "path").await, ["a.md"]);

    // Rename b: the link is to the entity, so it follows.
    let b = entity::get(&v, "b.md").await.unwrap();
    note_put(&v, Put { entity: Some(b.entity.to_string()), ..put("notes/b.md") }).await.unwrap();
    assert_eq!(paths(&v, backlinks_to("notes/b.md"), "path").await, ["a.md"]);
}

#[tokio::test]
async fn protection_staleness_paths_and_validation_are_enforced() {
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    let raw = entity::Put::at("runners/x.json").with(note::PROTECTED, Set::one(dialog_artifacts::Value::Boolean(true)));
    entity::put(&v, raw, true).await.unwrap();
    let edit = put("runners/x.json").field("title", json!("t"));
    assert!(matches!(note_put(&v, edit).await, Err(Error::Protected { .. })));
    assert!(matches!(entity::delete(&v, "runners/x.json", false).await, Err(Error::Protected { .. })));

    write(&v, "a.md", "one", &[]).await;
    let stale = Put { expect_updated: Some(1), ..put("a.md").field("content", json!("two")) };
    assert!(matches!(note_put(&v, stale).await, Err(Error::Stale { .. })));

    write(&v, "b.md", "", &[]).await;
    let a = entity::get(&v, "a.md").await.unwrap();
    let clash = Put { entity: Some(a.entity.to_string()), ..put("b.md") };
    assert!(note_put(&v, clash).await.is_err(), "two notes can't share a path");

    assert!(matches!(concept::put(&v, "bookmark", put("bookmarks/x.md"), false).await, Err(Error::Validation { .. })));
    let ok = put("bookmarks/x.md").field("url", json!("https://example.com"));
    concept::put(&v, "bookmark", ok, false).await.unwrap();

    assert!(note_put(&v, put("a.md").field("updated", json!(5))).await.is_err(), "dreams keeps updated");
    let err = note_put(&v, put("a.md").field("colour", json!("red"))).await.unwrap_err().to_string();
    assert!(err.contains("colour") && err.contains("title"), "names the concept's fields: {err}");
    assert!(note_put(&v, put("a.md").field("title", json!(5))).await.is_err(), "a title is text");
}

#[tokio::test]
async fn every_recipe_in_the_dialog_skill_runs() {
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    write(&v, "notes/sleep.md", "rest. see [[nowhere]]", &["dream", "idea"]).await;
    write(&v, "a.md", "see [[notes/sleep.md]]", &["dream"]).await;
    write(&v, "tasks/brief.json", "", &[]).await;

    let skill = include_str!("../src/seed/skills/dialog.md");
    let recipes = skill.split("## Recipes").nth(1).unwrap().split("## Write facts").next().unwrap();
    let mut ran = 0;
    for block in recipes.split("```json\n").skip(1) {
        let rule: Json = serde_json::from_str(block.split("```").next().unwrap()).unwrap();
        let rows = query(&v, &rule, 100).await.unwrap_or_else(|e| panic!("{e}\n{rule:#}"));
        ran += 1;
        let _ = rows;
    }
    assert_eq!(ran, 9, "the skill has nine recipes");

    let tagged = paths(&v, query_tag("dream"), "path").await;
    assert_eq!(tagged, ["a.md", "notes/sleep.md"]);
    let counts = query(&v, &json!({"find": ["tag", "count"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.note/tag", "as": "text:", "pick": "all:"}}},
         "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "tag"}}}}],
        "reduce": {"count": {"apply": "count", "of": {"?": {"name": "note"}}}}}), 100).await.unwrap();
    assert!(counts.contains(&json!({"tag": "dream", "count": 2}).as_object().unwrap().clone()), "{counts:?}");

    // Dialog's folds, by the names agents use.
    let fold = |apply: &str| json!({"find": ["tag", "out"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.note/tag", "as": "text:", "pick": "all:"}}},
         "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "tag"}}}},
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}},
         "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "path"}}}}],
        "reduce": {"out": {"apply": apply, "of": {"?": {"name": "path"}}}}});
    let dream = |rows: Vec<dreams::notation::Row>| rows.into_iter().find(|r| r["tag"] == "dream").map(|r| r["out"].clone());
    assert_eq!(dream(query(&v, &fold("count-distinct"), 100).await.unwrap()), Some(json!(2)));
    assert_eq!(dream(query(&v, &fold("max"), 100).await.unwrap()), Some(json!("notes/sleep.md")));
    let err = query(&v, &fold("median"), 100).await.unwrap_err().to_string();
    assert!(err.contains("unknown fold"), "{err}");
}

fn query_tag(tag: &str) -> Json {
    json!({"find": ["note", "path"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.note/tag", "as": "text:", "pick": "all:"}}}, "where": {"this": {"?": {"name": "note"}}, "is": tag}},
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "path"}}}}]})
}

#[tokio::test]
async fn two_handles_on_one_vault_see_each_others_writes() {
    let s = Sandbox::new();
    let a = Vault::open(&s.0).await.unwrap();
    let b = Vault::open(&s.0).await.unwrap();
    write(&a, "from-a.md", "a", &[]).await;
    write(&b, "from-b.md", "b", &[]).await;
    assert!(entity::get(&a, "from-b.md").await.is_ok());
    assert!(entity::get(&b, "from-a.md").await.is_ok());
}

#[tokio::test]
async fn search_ranks_titles_first_filters_and_catches_up() {
    use dreams::search::Search;
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    write(&v, "notes/body.md", "a long note about sleep and dreams", &["health"]).await;
    note_put(&v, put("journal/title.md").field("title", json!("Sleep")).field("content", json!("rest"))).await.unwrap();
    let search = Search::open(&s.0).unwrap();
    assert_eq!(search.catch_up(&v).await.unwrap(), Some(2));
    assert_eq!(search.catch_up(&v).await.unwrap(), Some(0), "nothing changed");

    let hits = search.search("sleep", None, None, 10).unwrap();
    assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), ["journal/title.md", "notes/body.md"]);
    assert!(hits[1].snippet.contains("**sleep**"), "{}", hits[1].snippet);
    assert_eq!(search.search("sleep", Some("health"), None, 10).unwrap().len(), 1);
    assert_eq!(search.search("sleep", None, Some("journal/"), 10).unwrap()[0].path, "journal/title.md");

    // A write from another handle shows up after catch-up; a delete disappears.
    let other = Vault::open(&s.0).await.unwrap();
    write(&other, "notes/new.md", "fresh sleep", &[]).await;
    entity::delete(&other, "notes/body.md", false).await.unwrap();
    search.catch_up(&v).await.unwrap();
    let listed = search.search("", None, None, 10).unwrap();
    assert_eq!(listed[0].path, "notes/new.md", "empty query lists newest first");
    assert!(!listed.iter().any(|h| h.path == "notes/body.md"));
}

#[tokio::test]
async fn open_ended_concepts_from_invented_facts_to_rules() {
    use dreams::describe::describe;
    use dreams::notation::define_rule;
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();

    // 1. Invent: facts in a new domain, no definition.
    let raw = entity::Put::at("recipes/pad-thai.md")
        .with("me.recipes/cuisine", Set::text("thai"))
        .with("me.recipes/ingredient", Set::all(vec![dialog_artifacts::Value::String("rice".into()), dialog_artifacts::Value::String("lime".into())]));
    entity::put(&v, raw, false).await.unwrap();

    // 2. Discover: describe reports them undeclared, and that ingredient is many-valued.
    let d = describe(&v, Some("me.recipes")).await.unwrap();
    let attrs = d["attributes"].as_array().unwrap();
    let ingredient = attrs.iter().find(|a| a["the"] == "me.recipes/ingredient").unwrap();
    assert_eq!(ingredient["undeclared"], true);
    assert_eq!(ingredient["multi"], true);
    assert_eq!(ingredient["types"], json!(["text:"]));

    // 3. Name: define a concept, then query by name and validate writes.
    let recipe = json!({"description": "A recipe", "with": {
        "cuisine": {"description": "Cuisine", "the": "me.recipes/cuisine", "as": "text:"},
        "ingredient": {"description": "One ingredient", "the": "me.recipes/ingredient", "as": "text:", "pick": "all:"}}});
    concept::define(&v, "recipe", &recipe).await.unwrap();
    let d = describe(&v, Some("me.recipes")).await.unwrap();
    assert_eq!(d["concepts"]["recipe"], "A recipe");
    let ingredient = d["attributes"].as_array().unwrap().iter().find(|a| a["the"] == "me.recipes/ingredient").unwrap().clone();
    assert_eq!(ingredient["pick"], "all:", "declared now");

    let rows = query(&v, &json!({"find": ["r", "i"], "when": [
        {"assert": {"concept": "recipe"}, "where": {"this": {"?": {"name": "r"}}, "ingredient": {"?": {"name": "i"}}}}]}), 100)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let missing = concept::put(&v, "recipe", put("recipes/empty.md"), false).await.unwrap_err().to_string();
    assert!(missing.contains("cuisine"), "names the missing field: {missing}");
    let both = put("recipes/soup.md").field("cuisine", json!("thai")).field("ingredient", json!(["broth", "lime"]));
    concept::put(&v, "recipe", both, false).await.unwrap();
    let soup = concept::read(&v, "recipe", &entity::resolve(&v, "recipes/soup.md").await.unwrap()).await.unwrap().unwrap();
    assert_eq!(soup["ingredient"].as_array().map(Vec::len), Some(2), "{soup:?}");

    // 4. Install a rule; its conclusions read like stored facts.
    let rule = json!({
        "deduce": {"description": "A Thai recipe", "with": {"dish": {"the": "me.recipes.thai/dish", "as": "text:"}}},
        "when": [
            {"assert": {"with": {"is": {"the": "me.recipes/cuisine", "as": "text:"}}}, "where": {"this": {"?": {"name": "this"}}, "is": "thai"}},
            {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "this"}}, "is": {"?": {"name": "dish"}}}}]});
    define_rule(&v, &rule).await.unwrap();
    let thai = query(&v, &json!({"find": ["r", "dish"], "when": [
        {"assert": {"with": {"is": {"the": "me.recipes.thai/dish", "as": "text:"}}}, "where": {"this": {"?": {"name": "r"}}, "is": {"?": {"name": "dish"}}}}]}), 100)
        .await
        .unwrap();
    assert_eq!(thai.len(), 2, "{thai:?}");
    let d = describe(&v, Some("me.recipes.thai")).await.unwrap();
    assert_eq!(d["attributes"][0]["derived"], true, "{d:#}");
    assert_eq!(describe(&v, None).await.unwrap()["rules"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_brief_task_imports_as_the_facts_in_spec_section_4() {
    use dreams::import::{Options, export, import, read_dir};
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    let docs = vec![
        ("tasks/brief.json".to_string(), include_str!("../src/seed/tasks/brief.json").to_string()),
        ("runners/claude.json".to_string(), include_str!("../src/seed/runners/claude.json").to_string()),
        ("tasks/inbox.json".to_string(), r#"{"dreams.task": {"runner": "dreams:///runners/claude.json",
            "every": "5m", "prompt": "triage"}, "startedAt": "x", "Bad Key!": 1}"#.to_string()),
    ];
    let report = import(&v, &docs, &Options::default()).await.unwrap();
    assert!(report.iter().all(|r| r.error.is_none()), "{report:?}");

    let task = entity::get(&v, "tasks/brief.json").await.unwrap();
    let runner = entity::get(&v, "runners/claude.json").await.unwrap();
    let mut relations: Vec<&str> = task.facts.keys().map(String::as_str).collect();
    relations.sort();
    assert_eq!(relations, [
        "dreams.note/by", "dreams.note/created", "dreams.note/path", "dreams.note/title", "dreams.note/updated",
        "dreams.task/every", "dreams.task/prompt", "dreams.task/runner",
    ]);
    assert_eq!(task.first("dreams.task/runner"), Some(&dialog_artifacts::Value::Entity(runner.entity.clone())));
    assert_eq!(task.text("dreams.task/every"), Some("1d"));
    let argv: Vec<String> = serde_json::from_str(runner.text("dreams.runner/command").unwrap()).unwrap();
    assert_eq!(argv[0], "claude", "argv kept in order as JSON text");

    // Keys outside a domain group go in the import's domain, in kebab-case.
    let inbox = entity::get(&v, "tasks/inbox.json").await.unwrap();
    assert_eq!(inbox.first("dreams.task/runner"), Some(&dialog_artifacts::Value::Entity(runner.entity.clone())));
    assert_eq!(inbox.text("dreams.json/started-at"), Some("x"), "camelCase keys become kebab-case");
    assert!(report[2].skipped.iter().any(|s| s.contains("bad-key!")), "{:?}", report[2].skipped);

    // Export and re-import into a fresh vault: same facts, same entities.
    let out = s.0.join("export");
    export(&v, &out).await.unwrap();
    let s2 = Sandbox::new();
    let v2 = Vault::open(&s2.0).await.unwrap();
    import(&v2, &read_dir(&out).unwrap(), &Options::default()).await.unwrap();
    let again = entity::get(&v2, "tasks/brief.json").await.unwrap();
    assert_eq!(again.entity, task.entity);
    for the in ["dreams.note/title", "dreams.task/every", "dreams.task/prompt", "dreams.task/runner"] {
        assert_eq!(again.facts.get(the), task.facts.get(the), "{the}");
    }
}

#[tokio::test]
async fn seeding_is_idempotent_protected_and_convergent() {
    use dreams::seed::seed;
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    let report = seed(&v).await.unwrap();
    assert!(report.iter().all(|r| r.error.is_none() && r.skipped.is_empty()), "{report:#?}");
    let runner = entity::get(&v, "runners/claude.json").await.unwrap();
    assert!(runner.is_protected());
    let task = entity::get(&v, "tasks/brief.json").await.unwrap();
    assert_eq!(task.first("dreams.task/runner"), Some(&dialog_artifacts::Value::Entity(runner.entity.clone())));
    let skill = entity::get(&v, "skills/dialog.md").await.unwrap();
    assert_eq!(skill.text("dreams.skill/name"), Some("dialog"));

    let before = entity::get(&v, "skills/dreams.md").await.unwrap().updated();
    seed(&v).await.unwrap();
    assert_eq!(entity::get(&v, "skills/dreams.md").await.unwrap().updated(), before, "reseeding writes nothing");

    let s2 = Sandbox::new();
    let v2 = Vault::open(&s2.0).await.unwrap();
    seed(&v2).await.unwrap();
    assert_eq!(entity::get(&v2, "runners/claude.json").await.unwrap().entity, runner.entity, "seeded ids converge");

    // The seeded rules are installed once, and read like stored facts.
    let rules = dreams::describe::describe(&v, Some("dialog.rule")).await.unwrap()["rules"].as_array().unwrap().len();
    assert_eq!(rules, dreams::seed::rules().len());
    write(&v, "2026-10-18.md", "see [[notes/target.md]]", &[]).await;
    write(&v, "notes/target.md", "", &[]).await;
    let backlinks = paths(&v, json!({"find": ["source", "path"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "t"}}, "is": "notes/target.md"}},
        {"assert": {"with": {"is": {"the": "dreams.note/backlink", "as": "entity:", "pick": "all:"}}}, "where": {"this": {"?": {"name": "t"}}, "is": {"?": {"name": "source"}}}},
        {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}}, "where": {"this": {"?": {"name": "source"}}, "is": {"?": {"name": "path"}}}}]}), "path").await;
    assert_eq!(backlinks, ["2026-10-18.md"]);
    let daily = paths(&v, json!({"find": ["n", "date"], "when": [
        {"assert": {"with": {"is": {"the": "dreams.daily/date", "as": "text:"}}}, "where": {"this": {"?": {"name": "n"}}, "is": {"?": {"name": "date"}}}}]}), "date").await;
    assert_eq!(daily, ["2026-10-18.md"]);
}

#[tokio::test]
async fn nested_objects_and_lists_of_objects_import_as_children_and_export_back() {
    use dreams::import::{Options, export, import, read_dir};
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    let doc = json!({
        "title": "Pad thai",
        "me.recipe": {
            "source": {"book": "Thai Food", "page": 12, "author": {"name": "David"}},
            "steps": [{"text": "soak noodles", "minutes": 30}, {"text": "fry"}],
            "single": [{"text": "only one"}]
        }
    });
    let docs = vec![("recipes/pad-thai.json".to_string(), doc.to_string())];
    let report = import(&v, &docs, &Options::default()).await.unwrap();
    assert!(report[0].skipped.is_empty() && report[0].error.is_none(), "{report:?}");

    // The steps are entities in order, queryable by their own attributes.
    let rows = query(&v, &json!({"find": ["step", "text", "i"], "when": [
        {"assert": {"with": {"is": {"the": "me.recipe/steps", "as": "entity:", "pick": "all:"}}}, "where": {"this": {"?": {"name": "r"}}, "is": {"?": {"name": "step"}}}},
        {"assert": {"with": {"is": {"the": "me.recipe.steps/text", "as": "text:"}}}, "where": {"this": {"?": {"name": "step"}}, "is": {"?": {"name": "text"}}}},
        {"assert": {"with": {"is": {"the": "me.recipe.steps/index", "as": "natural:"}}}, "where": {"this": {"?": {"name": "step"}}, "is": {"?": {"name": "i"}}}}]}), 100).await.unwrap();
    let mut steps: Vec<(u64, String)> = rows.iter().map(|r| (r["i"].as_u64().unwrap(), r["text"].as_str().unwrap().into())).collect();
    steps.sort();
    assert_eq!(steps, [(0, "soak noodles".into()), (1, "fry".into())]);

    // Export inlines the children; importing that into a new vault gives the same facts and ids.
    let out = s.0.join("out");
    export(&v, &out).await.unwrap();
    let exported: Json = serde_json::from_str(&std::fs::read_to_string(out.join("recipes/pad-thai.json")).unwrap()).unwrap();
    assert_eq!(exported["me.recipe"]["steps"], json!([{"text": ["soak noodles"], "minutes": [30]}, {"text": ["fry"]}]));
    assert_eq!(exported["me.recipe"]["single"], json!([{"text": ["only one"]}]), "a list of one stays a list");
    assert_eq!(exported["me.recipe"]["source"]["author"], json!({"name": ["David"]}), "a lone nested object stays an object");

    let s2 = Sandbox::new();
    let v2 = Vault::open(&s2.0).await.unwrap();
    let files: Vec<_> = read_dir(&out).unwrap().into_iter().filter(|(p, _)| p.starts_with("recipes/")).collect();
    let report = import(&v2, &files, &Options::default()).await.unwrap();
    assert!(report[0].skipped.is_empty(), "{report:?}");
    let out2 = s2.0.join("out");
    export(&v2, &out2).await.unwrap();
    let again: Json = serde_json::from_str(&std::fs::read_to_string(out2.join("recipes/pad-thai.json")).unwrap()).unwrap();
    assert_eq!(again["me.recipe"], exported["me.recipe"]);
}

#[tokio::test]
async fn seeded_skills_and_prompts_are_members_of_their_concepts() {
    let dir = std::env::temp_dir().join(format!("dreams-seeded-{}", uuid::Uuid::now_v7()));
    let v = dreams::vault::Vault::open(&dir).await.unwrap();
    dreams::seed::seed(&v).await.unwrap();
    let skills: Vec<String> = dreams::skill::list(&v).await.unwrap().into_iter().map(|s| s.name.0).collect();
    assert!(skills.contains(&"dreams".to_string()) && skills.contains(&"dialog".to_string()), "{skills:?}");
    let prompts = dreams::prompt::list(&v).await.unwrap();
    assert!(!prompts.is_empty() && prompts.iter().all(|p| !p.content.0.is_empty()));
    // Two notes with one name: the newest serves it.
    let put = Put::at("skills/dreams-copy.md").field("content", json!("newer")).field("name", json!("dreams")).field("description", json!("copy"));
    concept::put(&v, "skill", put, true).await.unwrap();
    let s = dreams::skill::find(&v, "skill://dreams/SKILL.md").await.unwrap().unwrap();
    assert!(s.text().ends_with("newer"), "{}", s.text());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_subscription_rereads_only_when_a_write_touches_what_it_reads() {
    let s = Sandbox::new();
    let v = Vault::open(&s.0).await.unwrap();
    write(&v, "a.md", "a", &["dream"]).await;
    let (_, rule) = dreams::notation::prepare(&v, &query_tag("dream")).await.unwrap();
    let mut sub = v.subscribe(rule);
    assert!(v.poll(&mut sub).await.unwrap(), "the first poll reads");
    assert_eq!(sub.results().len(), 1);
    assert!(!v.poll(&mut sub).await.unwrap(), "nothing moved");
    v.write_unstamped(vec![dreams::vault::assert(
        &dialog_artifacts::Entity::new().unwrap(),
        "dreams.feed/url",
        dialog_artifacts::Value::String("https://example.com".into()),
        dialog_artifacts::Pick::Last,
    )
    .unwrap()])
    .await
    .unwrap();
    assert!(!v.poll(&mut sub).await.unwrap(), "a write the query doesn't read is free");
    write(&v, "c.md", "c", &[]).await;
    assert!(!v.poll(&mut sub).await.unwrap(), "nor is a note without the tag");
    write(&v, "b.md", "b", &["dream"]).await;
    assert!(v.poll(&mut sub).await.unwrap());
    assert_eq!(sub.results().len(), 2);
}

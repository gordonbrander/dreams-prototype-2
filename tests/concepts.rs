//! Concepts: typed writes checked by Dialog's match, derived fields, and
//! the registry of names.

use dreams::concept::{self, Put};
use dreams::entity;
use dreams::error::Error;
use dreams::vault::{self, Vault};
use serde_json::{self as json, json};

struct Sandbox(std::path::PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn seeded() -> (Sandbox, Vault) {
    let s = Sandbox(std::env::temp_dir().join(format!("dreams-concepts-{}", uuid::Uuid::now_v7())));
    let v = Vault::open(&s.0).await.unwrap();
    dreams::seed::seed(&v).await.unwrap();
    (s, v)
}

#[tokio::test]
async fn a_daily_note_is_a_note_whose_path_is_a_date() {
    let (_s, v) = seeded().await;
    let today = Put::at("2026-12-07.md").field("intention", json!("rest"));
    let e = concept::put(&v, "daily", today, false).await.unwrap();
    let read = concept::read(&v, "daily", &e).await.unwrap().expect("a daily note");
    assert_eq!(read["date"], "2026-12-07.md", "derived by the seeded rule: {read:?}");
    assert_eq!(read["intention"], "rest");

    let undated = Put::at("notes/today.md").field("intention", json!("rest"));
    let err = concept::put(&v, "daily", undated, false).await.unwrap_err();
    assert!(matches!(&err, Error::Validation { .. }) && err.to_string().contains("date"), "{err}");
    assert!(entity::find(&v, "notes/today.md").await.unwrap().is_none(), "a refused write writes nothing");

    // Moving it off its date, as a daily note, retracts the date it needs.
    let moved = Put { entity: Some(e.to_string()), ..Put::at("notes/moved.md") };
    assert!(matches!(concept::put(&v, "daily", moved, false).await, Err(Error::Validation { .. })));
    assert!(concept::read(&v, "note", &e).await.unwrap().is_some(), "a daily note is a note too");
}

#[tokio::test]
async fn concept_names_live_in_the_vault() {
    let (_s, v) = seeded().await;
    let recipe = json!({"description": "A recipe", "with": {
        "title": {"the": "dreams.note/title", "as": "text:", "description": "Its name"},
        "cuisine": {"the": "me.recipes/cuisine", "as": "text:", "description": "Cuisine"}}});
    let (first, warnings) = concept::define(&v, "recipe", &recipe).await.unwrap();
    assert!(warnings.is_empty(), "title copies note's reading: {warnings:?}");
    assert_eq!(concept::names(&v).await.unwrap()["recipe"], "A recipe");
    assert_eq!(concept::get(&v, "recipe").await.unwrap()["with"]["cuisine"]["the"], "me.recipes/cuisine");

    // Redefining moves the name to the new shape.
    let mut again = recipe.clone();
    again["with"]["course"] = json!({"the": "me.recipes/course", "as": "text:", "description": "Course", "optional": true});
    let (second, _) = concept::define(&v, "recipe", &again).await.unwrap();
    assert_ne!(first, second);
    assert!(concept::get(&v, "recipe").await.unwrap()["with"]["course"].is_object());

    // Defined at once on two devices: both name it, and get says so.
    v.write(vec![vault::assert(&first, concept::NAME, dialog_artifacts::Value::String("recipe".into()), dialog_artifacts::Pick::All).unwrap()])
        .await
        .unwrap();
    let err = concept::get(&v, "recipe").await.unwrap_err().to_string();
    assert!(err.contains("Define it again"), "{err}");
    concept::define(&v, "recipe", &again).await.unwrap();
    concept::get(&v, "recipe").await.unwrap();

    // Another reading of a declared relation is Dialog's to allow: defined, with a warning naming the one to copy.
    let mut titles = recipe.clone();
    titles["with"]["title"]["pick"] = json!("all:");
    let (_, warnings) = concept::define(&v, "titles", &titles).await.unwrap();
    assert!(warnings.len() == 1 && warnings[0].contains("dreams.note/title") && warnings[0].contains("copy"), "{warnings:?}");
    entity::put(&v, entity::Put::at("x.md").with(dreams::note::TITLE, entity::Set::text("X")), false).await.unwrap();
    let d = dreams::describe::describe(&v, Some("dreams.note/title")).await.unwrap();
    let picks: Vec<&json::Value> = d["attributes"].as_array().unwrap().iter().map(|a| &a["pick"]).collect();
    assert_eq!(picks, [&json!("last:"), &json!("all:")], "describe lists both readings");
    assert!(concept::define(&v, "note", &recipe).await.is_err(), "built-in names are taken");
}

#[tokio::test]
async fn schema_notes_become_named_concepts() {
    let (_s, v) = seeded().await;
    let yaml = "description: A book\nwith:\n  author: {the: me.books/author, as: 'text:', description: Who wrote it}\n";
    entity::put(&v, entity::Put::at("schemas/book.yaml").with(dreams::note::CONTENT, entity::Set::text(yaml)), true).await.unwrap();
    assert_eq!(concept::migrate_schema_notes(&v).await.unwrap(), ["book"]);
    assert!(entity::find(&v, "schemas/book.yaml").await.unwrap().is_none());
    assert_eq!(concept::get(&v, "schemas/book.yaml").await.unwrap()["description"], "A book", "old names still resolve");
}

#[tokio::test]
async fn a_document_that_names_its_concept_is_written_through_it() {
    use dreams::import::{Options, import};
    let (_s, v) = seeded().await;
    let docs = vec![
        ("tasks/mine.json".to_string(), r#"{"_concept": "task", "runner": "dreams:///runners/mine.json", "every": "1h", "prompt": "go"}"#.to_string()),
        ("runners/mine.json".to_string(), r#"{"_concept": "runner", "command": ["cat"]}"#.to_string()),
        ("tasks/bad.json".to_string(), r#"{"_concept": "task", "every": "1h"}"#.to_string()),
        ("notes/loose.json".to_string(), r#"{"rating": 4, "colors": ["red"]}"#.to_string()),
    ];
    let results = import(&v, &docs, &Options::default()).await.unwrap();
    assert!(results[0].error.is_none() && results[1].error.is_none(), "{results:?}");
    assert!(results[2].error.as_deref().is_some_and(|e| e.contains("runner")), "a typed document is checked: {results:?}");
    let task = concept::read(&v, "task", &entity::resolve(&v, "tasks/mine.json").await.unwrap()).await.unwrap().unwrap();
    assert_eq!(task["runner"], entity::resolve(&v, "runners/mine.json").await.unwrap().to_string(), "links within the import");
    let runner = entity::get(&v, "runners/mine.json").await.unwrap();
    assert_eq!(runner.text("dreams.runner/command"), Some(r#"["cat"]"#), "argv as JSON text");

    let loose = entity::get(&v, "notes/loose.json").await.unwrap();
    assert!(matches!(loose.first("dreams.json/rating"), Some(dialog_artifacts::Value::SignedInt(_) | dialog_artifacts::Value::UnsignedInt(_))), "typed by JSON: {:?}", loose.to_json());
    assert_eq!(loose.texts("dreams.json/colors"), ["red"]);
    let raw = entity::get(&v, "notes/loose.json").await.unwrap().to_json();
    assert_eq!(raw["dreams.json"]["rating"], json!([4]), "a relation reads as the list of its facts: {raw:?}");
}

#[tokio::test]
async fn the_dialog_skills_recipe_concept_defines_and_takes_its_example() {
    let (_s, v) = seeded().await;
    let old = json!({"deduce": {"find": ["n"]}, "when": []});
    let err = dreams::notation::query(&v, &old, 10).await.unwrap_err().to_string();
    assert!(err.contains("top level"), "the old query shape is gone: {err}");
    let skill = include_str!("../src/seed/skills/dialog.md");
    let yaml = skill.split("```yaml\n").nth(1).unwrap().split("```").next().unwrap();
    let yaml: String = yaml.lines().map(|l| l.strip_prefix("   ").unwrap_or(l)).collect::<Vec<_>>().join("\n");
    concept::define(&v, "recipe", &json!(yaml)).await.unwrap();
    let example = Put::at("recipes/pad-thai.md").field("cuisine", json!("thai")).field("ingredient", json!(["rice", "lime"]));
    concept::put(&v, "recipe", example, false).await.unwrap();
    assert!(concept::read(&v, "note", &entity::resolve(&v, "recipes/pad-thai.md").await.unwrap()).await.unwrap().is_some());
}

#[tokio::test]
async fn an_entity_keeps_the_concept_it_was_last_written_through() {
    let (_s, v) = seeded().await;
    let concept_of = async |e| v.values(&e, entity::CONCEPT).await.unwrap();
    let saved = Put::at("bookmarks/a.md").field("url", json!("https://example.com"));
    let e = concept::put(&v, "bookmark", saved, false).await.unwrap();
    assert_eq!(concept_of(e.clone()).await, [dialog_artifacts::Value::String("bookmark".into())]);

    // note is the generic lens: writing through it leaves the default.
    let tagged = Put { entity: Some(e.to_string()), ..Default::default() }.field("tag", json!(["x"]));
    concept::put(&v, "note", tagged, false).await.unwrap();
    assert_eq!(concept_of(e.clone()).await, [dialog_artifacts::Value::String("bookmark".into())]);

    let plain = concept::put(&v, "note", Put::at("notes/p.md").field("title", json!("P")), false).await.unwrap();
    assert!(concept_of(plain).await.is_empty());

    // A raw write may state it too: it is intent, not something dreams computes.
    assert!(entity::writable(entity::CONCEPT, false).is_ok());

    // `_` names are the documents' own keys, never a field.
    let reserved = json!({"description": "x", "with": {"_id": {"the": "me.x/id", "as": "text:"}}});
    assert!(concept::define(&v, "reserved", &reserved).await.is_err());
}

#[tokio::test]
async fn feeds_and_bookmarks_share_the_http_url_but_each_names_itself() {
    let (_s, v) = seeded().await;
    let url = json!("https://example.com/rss");
    let feed = concept::put(&v, "feed", Put::at("feeds/x.md").field("url", url.clone()), true).await.unwrap();
    let bm = concept::put(&v, "bookmark", Put::at("bookmarks/x.md").field("url", url), true).await.unwrap();
    assert_eq!(v.values(&feed, "dreams.http/url").await.unwrap(), v.values(&bm, "dreams.http/url").await.unwrap());

    // Each concept matches only what is shown as it.
    let feeds = dreams::feed::feeds(&v, None).await.unwrap();
    assert_eq!(feeds.iter().map(|f| f.path()).collect::<Vec<_>>(), ["feeds/x.md"], "a bookmark is not pulled");
    assert!(concept::read(&v, "bookmark", &feed).await.unwrap().is_none());
    assert!(concept::read(&v, "feed", &bm).await.unwrap().is_none());
    let q = json!({"find": ["b"], "when": [{"assert": {"concept": "bookmark"}, "where": {"this": {"?": {"name": "b"}}}}]});
    let rows = dreams::notation::query(&v, &q, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["b"], json!(bm.to_string()));

    // `_concept` carries the field; it is never a field of its own.
    let read = concept::read(&v, "feed", &feed).await.unwrap().unwrap();
    assert_eq!(read["_concept"], "feed");
    assert!(read.get("concept").is_none(), "{read:?}");
    let doc = dreams::import::document(&v, &feed, None).await.unwrap().unwrap();
    assert!(doc.get("concept").is_none() && doc["_concept"] == "feed", "{doc:?}");
    let err = concept::put(&v, "feed", Put::at("feeds/x.md").field("concept", json!("bookmark")), true).await.unwrap_err();
    assert!(err.to_string().contains("leave it out"), "{err}");
}

#[tokio::test]
async fn a_webhook_reads_its_header_and_body_as_json_and_a_version_freezes_them() {
    let (_s, v) = seeded().await;
    let put = Put::at("webhooks/slack.json")
        .field("url", json!("$SLACK_URL"))
        .field("header", json!({"Authorization": "Bearer $T"}))
        .field("body", json!({"text": "*{title}*"}));
    let e = concept::put(&v, "webhook", put, true).await.unwrap();
    let read = concept::read(&v, "webhook", &e).await.unwrap().unwrap();
    assert_eq!(read["body"], json!({"text": "*{title}*"}));
    assert_eq!(read["header"]["Authorization"], "Bearer $T");

    let hook = dreams::webhook::of(&v, &e).await.unwrap().unwrap();
    hook.check().unwrap();
    let version = dreams::concepts::WebhookVersion::of(&hook);
    assert!(version.intact());
    let elsewhere = dreams::concepts::WebhookVersion { url: dreams::concepts::http::Url("https://elsewhere".into()), ..version };
    assert!(!elsewhere.intact(), "a version can't be pointed elsewhere");
}

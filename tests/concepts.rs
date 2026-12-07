//! Concepts: typed writes checked by Dialog's match, derived fields, and
//! the registry of names.

use dreams::concept::{self, Put};
use dreams::entity;
use dreams::error::Error;
use dreams::vault::{self, Vault};
use serde_json::json;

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
    let first = concept::define(&v, "recipe", &recipe).await.unwrap();
    assert_eq!(concept::names(&v).await.unwrap()["recipe"], "A recipe");
    assert_eq!(concept::get(&v, "recipe").await.unwrap()["with"]["cuisine"]["the"], "me.recipes/cuisine");

    // Redefining moves the name to the new shape.
    let mut again = recipe.clone();
    again["with"]["course"] = json!({"the": "me.recipes/course", "as": "text:", "description": "Course", "optional": true});
    let second = concept::define(&v, "recipe", &again).await.unwrap();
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

    // One relation, one attribute: a second reading of title is refused, with the one to copy.
    let mut tags = recipe.clone();
    tags["with"]["title"]["pick"] = json!("all:");
    let err = concept::define(&v, "titles", &tags).await.unwrap_err().to_string();
    assert!(err.contains("dreams.note/title") && err.contains("copy"), "{err}");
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

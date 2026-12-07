//! Export writes each note as a document of the concept it was last written
//! through (or note); importing those files into a fresh vault and exporting
//! again gives the same files.

use dialog_artifacts::Value;
use dreams::concept::{self, Put};
use dreams::entity::{self, Set};
use dreams::import::{Options, document, export, import, read_dir};
use dreams::vault::Vault;
use serde_json::json;

struct Sandbox(std::path::PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandbox() -> Sandbox {
    Sandbox(std::env::temp_dir().join(format!("dreams-roundtrip-{}", uuid::Uuid::now_v7())))
}

fn files(dir: &std::path::Path) -> Vec<(String, String)> {
    let mut f = read_dir(dir).unwrap();
    f.sort();
    f
}

#[tokio::test]
async fn export_writes_concept_documents_that_import_back() {
    let (a, b) = (sandbox(), sandbox());
    let v = Vault::open(&a.0).await.unwrap();
    dreams::seed::seed(&v).await.unwrap();
    let bookmark = Put::at("bookmarks/ex.md")
        .field("url", json!("https://example.com"))
        .field("title", json!("Ex"))
        .field("tag", json!(["a", "b"]))
        .field("content", json!("Summary"));
    let bm = concept::put(&v, "bookmark", bookmark, false).await.unwrap();
    concept::put(&v, "daily", Put::at("2026-12-07.md").field("intention", json!("rest")), false).await.unwrap();
    entity::put(&v, entity::Put::at("notes/j.md").with("dreams.note/title", Set::text(r#"["x"]"#)), true).await.unwrap();
    let raw = entity::Put::at("notes/a.md").with("dreams.note/title", Set::text("A")).with("me.test/mood", Set::text("calm"));
    entity::put(&v, raw, true).await.unwrap();
    let book = json!({"description": "A book", "with": {"author": {"the": "me.books/author", "as": "text:", "description": "Who"}}});
    concept::define(&v, "book", &book).await.unwrap();
    concept::put(&v, "book", Put::at("books/dispossessed.yaml").field("author", json!("Le Guin")), false).await.unwrap();

    let out = a.0.join("out");
    export(&v, &out, None).await.unwrap();
    let read = |p: &str| std::fs::read_to_string(out.join(p)).unwrap();
    assert!(read("bookmarks/ex.md").contains("_concept: bookmark\n"));
    assert!(read("tasks/brief.json").contains("\"_concept\": \"task\""));
    assert!(read("tasks/brief.json").contains("\"runner\": \"runners/claude.json\""), "a link is its note's path");
    let daily = read("2026-12-07.md");
    assert!(daily.contains("_concept: daily\n") && daily.contains("intention: rest") && !daily.contains("date:"), "{daily}");
    let note = read("notes/a.md");
    assert!(note.contains("_concept: note\n") && note.contains("title: A") && !note.contains("mood"), "{note}");
    let book_file = read("books/dispossessed.yaml");
    assert!(book_file.starts_with("_concept: book\n_entity: did:key:") && book_file.ends_with("author: Le Guin\n"), "{book_file}");
    let claude = read("runners/claude.json");
    assert!(claude.contains("\"command\": [\n    \"claude\","), "an argv shows as a list: {claude}");
    assert!(read("notes/j.md").contains("title: '[\"x\"]'"), "only declared JSON text is parsed");

    // Into a fresh vault and out again: the same files, the same default concepts.
    let v2 = Vault::open(&b.0).await.unwrap();
    dreams::seed::seed(&v2).await.unwrap();
    let report = import(&v2, &read_dir(&out).unwrap(), &Options::default()).await;
    assert!(report.is_err() || report.as_ref().unwrap().iter().any(|r| r.error.is_some()), "book is not defined in the new vault yet");
    concept::define(&v2, "book", &book).await.unwrap();
    let report = import(&v2, &read_dir(&out).unwrap(), &Options::default()).await.unwrap();
    assert!(report.iter().all(|r| r.error.is_none()), "{report:?}");
    let out2 = b.0.join("out");
    export(&v2, &out2, None).await.unwrap();
    assert_eq!(files(&out), files(&out2));
    let e2 = entity::find(&v2, "bookmarks/ex.md").await.unwrap().unwrap();
    assert_eq!(e2, bm, "_entity keeps ids");
    assert_eq!(v2.values(&e2, entity::CONCEPT).await.unwrap(), [Value::String("bookmark".into())]);

    // The document is the whole lens: a field left out is cleared, facts outside the lens stay.
    entity::put(&v, entity::Put { entity: Some(bm.clone()), ..Default::default() }.with("me.test/rating", Set::text("5")), true).await.unwrap();
    let edited = read("bookmarks/ex.md").replace("tag:\n- a\n- b\n", "");
    import(&v, &[("bookmarks/ex.md".into(), edited)], &Options::default()).await.unwrap();
    let f = entity::load(&v, &bm).await.unwrap();
    assert!(f.values("dreams.note/tag").is_empty() && f.text("me.test/rating") == Some("5"), "{:?}", f.facts);

    // A document put at a new path is the same note, moved.
    import(&v, &[("notes/moved.md".into(), read("notes/a.md"))], &Options::default()).await.unwrap();
    assert!(entity::find(&v, "notes/a.md").await.unwrap().is_none());
    assert_eq!(entity::get(&v, "notes/moved.md").await.unwrap().text("me.test/mood"), Some("calm"));

    // --concept: only that concept's instances.
    let only = a.0.join("only");
    export(&v, &only, Some("bookmark")).await.unwrap();
    assert_eq!(files(&only).into_iter().map(|(p, _)| p).collect::<Vec<_>>(), ["bookmarks/ex.md"]);

    // No longer a bookmark: shown as a note.
    entity::put(&v, entity::Put { entity: Some(bm.clone()), ..Default::default() }.with("dreams.bookmark/url", Set { values: vec![], pick: dialog_artifacts::Pick::Last }), true).await.unwrap();
    assert_eq!(document(&v, &bm, None).await.unwrap().unwrap()["_concept"], "note");
}

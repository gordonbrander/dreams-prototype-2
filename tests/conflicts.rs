//! Conflicts: what a sync merge leaves, found, merged and settled.

use dreams::concept;
use dreams::entity;
use dreams::note::CONTENT;
use dreams::peer;
use dreams::resolve::{self, Reply};
use dreams::vault::Vault;

struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn content(path: &str, text: &str) -> concept::Put {
    concept::Put::at(path).field("content", serde_json::json!(text))
}

/// Two devices that sync through a folder, as `tests/sync.rs` sets them up.
async fn devices(base: &std::path::Path) -> (Vault, Vault) {
    let (a_dir, b_dir, remote) = (base.join("a"), base.join("b"), base.join("remote"));
    drop((Vault::open(&a_dir).await.unwrap(), Vault::open(&b_dir).await.unwrap()));
    let (a, b) = (Vault::open(&a_dir).await.unwrap(), Vault::open(&b_dir).await.unwrap());
    peer::add_remote(&a, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap();
    a.push().await.unwrap();
    peer::device_add(&a, &b.device()).await.unwrap();
    peer::add_remote(&b, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap();
    (a, b)
}

/// Each `(path, base, ours, theirs)`: A writes `base`, B pulls it, then A
/// writes `ours` and B `theirs` without seeing each other, and they sync.
async fn merged_edits(a: &Vault, b: &Vault, edits: &[(&str, &str, &str, &str)]) {
    for (path, base, _, _) in edits {
        concept::put(a, "note", content(path, base), false).await.unwrap();
    }
    a.push().await.unwrap();
    b.pull().await.unwrap();
    for (path, _, ours, theirs) in edits {
        concept::put(a, "note", content(path, ours), false).await.unwrap();
        concept::put(b, "note", content(path, theirs), false).await.unwrap();
    }
    a.push().await.unwrap();
    b.pull().await.unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();
}

#[test]
fn content_conflicts_merge_by_lines_or_take_edits_and_then_disappear() {
    std::thread::Builder::new()
        .stack_size(dreams::cli::STACK)
        .spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(conflicts()))
        .unwrap()
        .join()
        .unwrap();
}

async fn conflicts() {
    let d = Dir(std::env::temp_dir().join(format!("dreams-conflicts-{}", uuid::Uuid::now_v7())));
    let (v, b) = devices(&d.0).await;
    merged_edits(&v, &b, &[
        ("notes/clean.md", "one\ntwo\nthree\n", "ONE\ntwo\nthree\n", "one\ntwo\nTHREE\n"),
        ("notes/marked.md", "one\n", "one\na\n", "one\nb\n"),
    ])
    .await;

    let all = resolve::list(&v, &[CONTENT.to_string()]).await.unwrap();
    let paths: Vec<_> = all.iter().map(|c| c.path.as_deref().unwrap()).collect();
    assert_eq!(paths, ["notes/clean.md", "notes/marked.md"]);
    assert_eq!(all[0].ancestor, Some(serde_json::json!("one\ntwo\nthree\n")));
    assert_eq!(all[0].merged.as_deref(), Some("ONE\ntwo\nTHREE\n"));
    let marked = all[1].marked.clone().unwrap();
    assert!(!resolve::diffs(&all[1]).is_empty());

    resolve::resolve(&v, "notes/clean.md", CONTENT, &Reply::default(), false).await.unwrap();
    let edit = resolve::parse_reply(&serde_json::json!({"content_edits": [{"old": marked.split_once("one\n").unwrap().1, "new": "a\nb\n"}]}).to_string()).unwrap();
    resolve::resolve(&v, "notes/marked.md", CONTENT, &edit, false).await.unwrap();

    assert!(resolve::list(&v, &[CONTENT.to_string()]).await.unwrap().is_empty());
    assert_eq!(entity::get(&v, "notes/clean.md").await.unwrap().text(CONTENT), Some("ONE\ntwo\nTHREE\n"));
    assert_eq!(entity::get(&v, "notes/marked.md").await.unwrap().text(CONTENT), Some("one\na\nb\n"));
}

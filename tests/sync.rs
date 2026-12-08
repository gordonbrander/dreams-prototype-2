//! Two devices sync through a folder remote (SPEC §12.2).

use dreams::concept;
use dreams::entity;
use dreams::note::{self, CONTENT};
use dreams::peer;
use dreams::resolve;
use dreams::vault::Vault;

struct Dirs(Vec<std::path::PathBuf>);

impl Drop for Dirs {
    fn drop(&mut self) {
        for d in &self.0 {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn content(path: &str, text: &str) -> concept::Put {
    concept::Put::at(path).field("content", serde_json::json!(text))
}

/// Run `f` the way the CLI runs commands: on a thread with a large stack.
fn run<F: std::future::Future<Output = ()> + Send + 'static>(f: F) {
    std::thread::Builder::new()
        .stack_size(dreams::cli::STACK)
        .spawn(move || tokio::runtime::Runtime::new().unwrap().block_on(f))
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn two_devices_sync_through_a_folder_and_concurrent_edits_conflict() {
    run(sync_and_conflict());
}

async fn sync_and_conflict() {
    let base = std::env::temp_dir().join(format!("dreams-sync-{}", uuid::Uuid::now_v7()));
    let _dirs = Dirs(vec![base.clone()]);
    let (a_dir, b_dir, remote) = (base.join("a"), base.join("b"), base.join("remote"));
    // Open each vault twice, as separate processes would: only the first open holds repository keys.
    drop((Vault::open(&a_dir).await.unwrap(), Vault::open(&b_dir).await.unwrap()));
    let a = Vault::open(&a_dir).await.unwrap();
    let b = Vault::open(&b_dir).await.unwrap();

    peer::add_remote(&a, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap();
    concept::put(&a, "note", content("notes/x.md", "one\n"), false).await.unwrap();
    assert!(a.push().await.unwrap());

    // B joins with the delegation A leaves in the folder.
    peer::device_add(&a, &b.device()).await.unwrap();
    assert_eq!(peer::add_remote(&b, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap().repository, a.repository());
    assert!(b.pull().await.unwrap());
    assert_eq!(entity::get(&b, "notes/x.md").await.unwrap().text(CONTENT), Some("one\n"));

    // Both edit without seeing each other; A twice.
    concept::put(&a, "note", content("notes/x.md", "one\nfirst from a\n"), false).await.unwrap();
    concept::put(&a, "note", content("notes/x.md", "one\nfrom a\n"), false).await.unwrap();
    concept::put(&b, "note", content("notes/x.md", "one\nfrom b\n"), false).await.unwrap();
    a.push().await.unwrap();
    assert!(b.push().await.is_err(), "B's push is stale");
    b.pull().await.unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();

    for v in [&a, &b] {
        let conflicts = resolve::list(v, &[CONTENT.to_string()]).await.unwrap();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].values.len(), 2);
        assert_eq!(conflicts[0].ancestor, Some(serde_json::json!("one\n")), "the value both edits replaced");
    }

    // A publishes; B follows A's public folder under a petname and links to it.
    let public = base.join("public");
    peer::add_remote(&a, peer::PUBLIC, "origin", public.to_str().unwrap(), None).await.unwrap();
    concept::put(&a, "note", content("notes/hello.md", "hi from a\n"), false).await.unwrap();
    peer::publish(&a, "notes/hello.md").await.unwrap();
    peer::peer_grant(&a, &b.device()).await.unwrap();
    peer::follow(&b, "alice", public.to_str().unwrap(), None).await.unwrap();
    let theirs = entity::get(&b, "dreams://alice/notes/hello.md").await.unwrap();
    assert_eq!(theirs.text(CONTENT), Some("hi from a\n"));
    let alice = peer::followed(&b, "alice").await.unwrap();
    let index = dreams::search::Search::open_space(&b_dir, &alice.space).unwrap();
    index.catch_up(&alice).await.unwrap();
    let hits = index.search("hi", None, None, 10).unwrap();
    assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), ["notes/hello.md"]);
    assert!(entity::get(&b, "notes/hello.md").await.is_err(), "unpublished in B's own vault");
    concept::put(&b, "note", content("notes/reply.md", "re [[dreams://alice/notes/hello.md]]\n"), false).await.unwrap();
    let reply = entity::get(&b, "notes/reply.md").await.unwrap();
    assert_eq!(reply.texts(note::XLINK), ["dreams://alice/notes/hello.md"]);
    assert!(reply.texts(note::DANGLING).is_empty());

    // Remotes are recorded, and sync covers every space.
    let names: Vec<_> = peer::remotes(&b).await.unwrap().into_iter().map(|r| r.space).collect();
    assert_eq!(names, ["peer-alice", "vault"]);
    let report = peer::sync(&b, true).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");

    // A remote's name, folder and repository come back from Dialog's records.
    let origin = peer::remotes(&a).await.unwrap().into_iter().find(|r| r.space == "vault").unwrap();
    assert_eq!((origin.name.as_str(), origin.location.as_str()), ("origin", remote.to_str().unwrap()));
    assert_eq!(origin.repository, a.repository());

    // A forgotten remote is neither listed nor synced: A's next edit stays with A.
    peer::rm_remote(&a, "vault", "origin").await.unwrap();
    assert!(!peer::remotes(&a).await.unwrap().iter().any(|r| r.space == "vault"));
    assert!(peer::rm_remote(&a, "vault", "origin").await.is_err());
    concept::put(&a, "note", content("notes/y.md", "after\n"), false).await.unwrap();
    let report = peer::sync(&a, true).await.unwrap();
    assert!(!report.pushed.contains(&"vault".to_string()), "{report:?}");
    b.pull().await.unwrap();
    assert!(entity::get(&b, "notes/y.md").await.is_err());

    // Re-adding it elsewhere leaves no trace of the old folder: the same
    // repository is the same Dialog contact, and its old address is gone.
    let moved = base.join("remote2");
    peer::add_remote(&a, "vault", "origin", moved.to_str().unwrap(), None).await.unwrap();
    let vault_remotes: Vec<_> = peer::remotes(&a).await.unwrap().into_iter().filter(|r| r.space == "vault").collect();
    assert_eq!(vault_remotes.iter().map(|r| r.location.as_str()).collect::<Vec<_>>(), [moved.to_str().unwrap()], "{vault_remotes:?}");
    let report = peer::sync(&a, true).await.unwrap();
    assert!(report.pushed.contains(&"vault".to_string()), "{report:?}");
}

#[test]
fn two_devices_sync_through_an_s3_bucket() {
    run(sync_s3());
}

async fn sync_s3() {
    use dialog_remote_s3::helpers::LocalS3;
    let server = LocalS3::start_with_auth("dreams-key", "dreams-secret", &["vault"]).await.unwrap();
    // SAFETY: set before any other thread reads these, and only ever to these values.
    unsafe {
        std::env::set_var("AWS_ACCESS_KEY_ID", "dreams-key");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "dreams-secret");
    }
    let location = format!("s3://vault?endpoint={}&path-style=true", server.endpoint);
    let base = std::env::temp_dir().join(format!("dreams-s3-{}", uuid::Uuid::now_v7()));
    let _dirs = Dirs(vec![base.clone()]);
    drop((Vault::open(&base.join("a")).await.unwrap(), Vault::open(&base.join("b")).await.unwrap()));
    let a = Vault::open(&base.join("a")).await.unwrap();
    let b = Vault::open(&base.join("b")).await.unwrap();

    peer::add_remote(&a, "vault", "cloud", &location, None).await.unwrap();
    concept::put(&a, "note", content("notes/s3.md", "through a bucket\n"), false).await.unwrap();
    assert_eq!(peer::sync(&a, true).await.unwrap().pushed, ["vault"]);

    // The delegation travels as a file; B names A's repository.
    let files = peer::device_add(&a, &b.device()).await.unwrap();
    b.accept(&std::fs::read(&files[0]).unwrap()).await.unwrap();
    peer::add_remote(&b, "vault", "cloud", &location, Some(&a.repository())).await.unwrap();
    let report = peer::sync(&b, true).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(entity::get(&b, "notes/s3.md").await.unwrap().text(CONTENT), Some("through a bucket\n"));

    concept::put(&b, "note", content("notes/back.md", "from b\n"), false).await.unwrap();
    peer::sync(&b, true).await.unwrap();
    peer::sync(&a, true).await.unwrap();
    assert!(entity::get(&a, "notes/back.md").await.is_ok());
}

#[test]
fn two_devices_sync_through_a_ucan_access_service() {
    run(sync_ucan());
}

async fn sync_ucan() {
    use dialog_remote_s3::helpers::LocalS3;
    use dialog_remote_ucan_s3::helpers::UcanAccessServer;
    let s3 = LocalS3::start_with_auth("k", "s", &["vault"]).await.unwrap();
    let service = UcanAccessServer::start(s3, "vault", "k", "s").await.unwrap();
    let location = format!("ucan+{}", service.endpoint);
    let base = std::env::temp_dir().join(format!("dreams-ucan-{}", uuid::Uuid::now_v7()));
    let _dirs = Dirs(vec![base.clone()]);
    drop((Vault::open(&base.join("a")).await.unwrap(), Vault::open(&base.join("b")).await.unwrap()));
    let a = Vault::open(&base.join("a")).await.unwrap();
    let b = Vault::open(&base.join("b")).await.unwrap();

    peer::add_remote(&a, "vault", "cloud", &location, None).await.unwrap();
    concept::put(&a, "note", content("notes/ucan.md", "through a service\n"), false).await.unwrap();
    let report = peer::sync(&a, true).await.unwrap();
    assert_eq!(report.pushed, ["vault"], "{report:?}");

    let files = peer::device_add(&a, &b.device()).await.unwrap();
    b.accept(&std::fs::read(&files[0]).unwrap()).await.unwrap();
    peer::add_remote(&b, "vault", "cloud", &location, Some(&a.repository())).await.unwrap();
    let report = peer::sync(&b, true).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(entity::get(&b, "notes/ucan.md").await.unwrap().text(CONTENT), Some("through a service\n"));

    // A revokes B: the service refuses B from then on, and A still syncs.
    let revoked = peer::revoke(&a, "vault", &b.device()).await.unwrap();
    assert_eq!(revoked[0].outcome, "revoked", "{revoked:?}");
    concept::put(&a, "note", content("notes/after.md", "after the revocation\n"), false).await.unwrap();
    let report = peer::sync(&a, true).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let report = peer::sync(&b, true).await.unwrap();
    assert!(!report.errors.is_empty(), "B is refused: {report:?}");
    assert!(entity::get(&b, "notes/after.md").await.is_err());
}

#[test]
fn two_devices_that_install_a_pack_apart_converge() {
    run(pack_converges());
}

async fn pack_converges() {
    use dreams::pack;
    let base = std::env::temp_dir().join(format!("dreams-sync-{}", uuid::Uuid::now_v7()));
    let _dirs = Dirs(vec![base.clone()]);
    let (a_dir, b_dir, remote) = (base.join("a"), base.join("b"), base.join("remote"));
    drop((Vault::open(&a_dir).await.unwrap(), Vault::open(&b_dir).await.unwrap()));
    let a = Vault::open(&a_dir).await.unwrap();
    let b = Vault::open(&b_dir).await.unwrap();
    peer::add_remote(&a, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap();
    concept::put(&a, "note", content("notes/x.md", "one\n"), false).await.unwrap();
    a.push().await.unwrap();
    peer::device_add(&a, &b.device()).await.unwrap();
    peer::add_remote(&b, "vault", "origin", remote.to_str().unwrap(), None).await.unwrap();
    b.pull().await.unwrap();

    // Both install the pack without seeing each other.
    let (name, docs) = pack::read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/packs/demo")).unwrap();
    for dir in [&a_dir, &b_dir] {
        let v = Vault::open_as(dir, &pack::session(&name)).await.unwrap();
        pack::install(&v, &name, &docs, false).await.unwrap();
    }
    a.push().await.unwrap();
    b.pull().await.unwrap();
    b.push().await.unwrap();
    a.pull().await.unwrap();

    for v in [&a, &b] {
        let at = v.having(note::PATH, dialog_artifacts::Value::String("packs/demo/tasks/hello.json".into())).await.unwrap();
        assert_eq!(at.len(), 1, "one entity per pack path");
    }
    // Neither device reads the other's install as an edit.
    let v = Vault::open_as(&b_dir, &pack::session(&name)).await.unwrap();
    let report = pack::install(&v, &name, &docs, false).await.unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

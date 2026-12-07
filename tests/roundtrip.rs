//! Export a vault and import it into a fresh one: every stored fact comes
//! back, with its type, in Markdown, JSON and YAML alike. Dialog stores
//! numbers by value (a signed 0 is a natural 0), so a number's JSON form
//! reads back as Dialog stored it; text that reads as an entity URI is
//! tagged `{"text:": ...}`, as in Dialog's notation.

use dialog_artifacts::Value;
use dreams::entity::{self, Put, Set};
use dreams::import::{Options, export, import, read_dir};
use dreams::vault::Vault;

struct Sandbox(std::path::PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandbox() -> Sandbox {
    Sandbox(std::env::temp_dir().join(format!("dreams-roundtrip-{}", uuid::Uuid::now_v7())))
}

/// Every fact but the stamps a write makes, by path.
async fn facts(v: &Vault, paths: &[&str]) -> Vec<(String, String, Vec<Value>)> {
    let mut out = Vec::new();
    for p in paths {
        let f = entity::get(v, p).await.unwrap();
        for (the, values) in f.facts {
            if !["dreams.note/updated", "dreams.note/by", "dreams.note/created"].contains(&the.as_str()) {
                out.push((p.to_string(), the, values));
            }
        }
    }
    out
}

#[tokio::test]
async fn every_format_round_trips_facts_and_types() {
    let (a, b) = (sandbox(), sandbox());
    let v = Vault::open(&a.0).await.unwrap();
    dreams::seed::seed(&v).await.unwrap();
    let did = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let mut paths = vec!["runners/claude.json", "tasks/brief.json", "skills/dialog.md"];
    for path in ["notes/a.md", "notes/b.json", "notes/c.yaml"] {
        let put = Put::at(path)
            .with("dreams.note/title", Set::text("A title"))
            .with("dreams.note/tag", Set::all(vec![Value::String("x".into()), Value::String("y".into())]))
            .with("dreams.note/content", Set::text("Body with [[notes/a.md]]"))
            .with("me.test/peer", Set::text(did))
            .with("me.test/exit", Set::one(Value::SignedInt(0i64.into())))
            .with("me.test/neg", Set::one(Value::SignedInt((-3i64).into())))
            .with("me.test/count", Set::one(Value::UnsignedInt(7u64.into())))
            .with("me.test/ratio", Set::one(Value::Float(1.0)))
            .with("me.test/flag", Set::one(Value::Boolean(false)))
            .with("me.test/one", Set::all(vec![Value::String("only".into())]));
        entity::put(&v, put, true).await.unwrap();
        paths.push(path);
    }
    let out = a.0.join("out");
    export(&v, &out).await.unwrap();
    let v2 = Vault::open(&b.0).await.unwrap();
    let report = import(&v2, &read_dir(&out).unwrap(), &Options { derive_ids: true, ..Default::default() }).await.unwrap();
    assert!(report.iter().all(|r| r.error.is_none() && r.skipped.is_empty()), "{report:?}");
    let (before, after) = (facts(&v, &paths).await, facts(&v2, &paths).await);
    let typed = |f: &[(String, String, Vec<Value>)]| -> Vec<String> { f.iter().map(|(p, t, vs)| format!("{p} {t} {vs:?}")).collect() };
    let differ: Vec<_> = typed(&before).into_iter().zip(typed(&after)).filter(|(x, y)| x != y).collect();
    assert!(differ.is_empty() && before.len() == after.len(), "{differ:#?}");
}

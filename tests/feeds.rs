//! Feed items: dedup by key, the seen marker, and convergence across vaults.

use dreams::feed::{self, Feed, Scrape};
use dreams::concept::{self, Put};
use dreams::entity;
use dreams::vault::Vault;
use serde_json::json;

const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0"><channel><title>Example</title>
  <item><title>Two</title><guid>g-2</guid><description>&lt;p&gt;Second &lt;b&gt;post&lt;/b&gt;&lt;/p&gt;</description></item>
  <item><title>One</title><guid>g-1</guid><description>First</description></item>
</channel></rss>"#;

struct Dirs(Vec<std::path::PathBuf>);

impl Drop for Dirs {
    fn drop(&mut self) {
        for d in &self.0 {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A vault with the same feed note, seeded the same way on every device.
async fn vault_with_feed(dirs: &mut Dirs) -> (Vault, Feed) {
    let dir = std::env::temp_dir().join(format!("dreams-feeds-{}", uuid::Uuid::now_v7()));
    dirs.0.push(dir.clone());
    let v = Vault::open(&dir).await.unwrap();
    let input = Put {
        entity: Some("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into()),
        ..Put::at("feeds/example.md").field("url", json!("https://example.com/rss"))
    };
    concept::put(&v, "feed", input, true).await.unwrap();
    let f = feed::feeds(&v, None).await.unwrap().remove(0);
    (v, f)
}

#[tokio::test]
async fn items_are_new_once_deleted_items_stay_deleted_and_vaults_converge() {
    let mut dirs = Dirs(vec![]);
    let (a, fa) = vault_with_feed(&mut dirs).await;
    let parsed = html2feed::parse_feed(RSS.as_bytes(), &"https://example.com/rss".parse().unwrap()).unwrap();
    let drafts = feed::drafts(&fa.base(), &parsed);
    let new = feed::apply(&a, &fa, drafts.clone()).await.unwrap();
    assert_eq!(new.len(), 2);
    assert_eq!(new[1].description, "Second post");
    assert!(feed::apply(&a, &fa, drafts.clone()).await.unwrap().is_empty(), "a second pull sees nothing new");

    // A deleted item stays deleted.
    feed::delete(&a, new[0].path.as_deref().unwrap(), false).await.unwrap();
    assert!(feed::apply(&a, &fa, drafts.clone()).await.unwrap().is_empty());
    assert!(entity::get(&a, new[0].path.as_deref().unwrap()).await.is_err());
    // Items are members of the FeedItem concept; a deleted one keeps only
    // its seen marker, with no path, so it is not an item any more.
    let items = a.members(dialog_query::Query::<dreams::concepts::FeedItem>::default()).await.unwrap();
    assert_eq!(items.iter().map(|i| i.path.0.clone()).collect::<Vec<_>>(), [new[1].path.clone().unwrap()]);

    // Another device pulling the same feed writes the same entities.
    let (b, fb) = vault_with_feed(&mut dirs).await;
    feed::apply(&b, &fb, drafts.clone()).await.unwrap();
    let ea = entity::get(&a, new[1].path.as_deref().unwrap()).await.unwrap().entity;
    let eb = entity::get(&b, new[1].path.as_deref().unwrap()).await.unwrap().entity;
    assert_eq!(ea, eb);
}

#[tokio::test]
async fn a_feed_note_keeps_its_options_and_subscribing_again_replaces_them() {
    let mut dirs = Dirs(vec![]);
    let (v, _) = vault_with_feed(&mut dirs).await;
    let scrape = Scrape {
        include: vec!["https://example.com/blog/**".into(), "https://example.com/news/*".into()],
        item_selector: Some("article".into()),
        date_selector: Some("time".into()),
        limit: Some(5),
        force_scrape: true,
        ..Default::default()
    };
    let f = feed::add(&v, "https://example.com/blog", &scrape, None, None, None, Some("Note only launches.".into())).await.unwrap();
    assert_eq!(f.path(), "feeds/example-com-blog.md");
    let mut include = f.scrape().include.clone();
    include.sort();
    assert_eq!(include, scrape.include);
    assert_eq!(Scrape { include: scrape.include.clone(), ..f.scrape().clone() }, scrape);
    assert_eq!(f.concept.instructions.as_ref().map(|i| i.0.as_str()), Some("Note only launches."));

    let narrower = Scrape { exclude: vec!["https://example.com/blog/team/**".into()], ..Default::default() };
    let f = feed::add(&v, "https://example.com/blog", &narrower, None, None, None, None).await.unwrap();
    assert_eq!(f.scrape(), narrower, "options left out are removed");
    assert_eq!(f.concept.instructions.as_ref().map(|i| i.0.as_str()), Some("Note only launches."), "instructions left out are kept");
}

async fn empty_vault(dirs: &mut Dirs) -> Vault {
    let dir = std::env::temp_dir().join(format!("dreams-feeds-{}", uuid::Uuid::now_v7()));
    dirs.0.push(dir.clone());
    Vault::open(&dir).await.unwrap()
}

/// (url, title, sorted tags) of every feed.
async fn feed_set(v: &Vault) -> Vec<(String, Option<String>, Vec<String>)> {
    let mut out: Vec<_> = feed::feeds(v, None)
        .await
        .unwrap()
        .into_iter()
        .map(|f| {
            let mut tags = f.tags;
            tags.sort();
            (f.concept.url.0, f.concept.title.map(|t| t.0), tags)
        })
        .collect();
    out.sort();
    out
}

const OPML: &str = r#"<?xml version="1.0"?>
<opml version="1.0"><head><title>t</title></head><body><outline text="Feeds">
  <outline text="BPC" title="BPC" category="Visual" xmlUrl="http://pingmag.jp/category/architecture/feed/" />
  <outline text="BPC" title="BPC" category="Visual,Design" xmlUrl="http://pingmag.jp/category/design/feed/" />
</outline></body></opml>"#;

#[tokio::test]
async fn importing_opml_writes_one_feed_per_url_and_importing_again_adds_nothing() {
    let mut dirs = Dirs(vec![]);
    let v = empty_vault(&mut dirs).await;
    let r = dreams::opml::import(&v, OPML).await.unwrap();
    assert_eq!(r.added, ["feeds/pingmag-jp-category-architecture-feed.md", "feeds/pingmag-jp-category-design-feed.md"]);
    let set = feed_set(&v).await;
    assert_eq!(set[1].2, ["design", "feeds", "visual"], "category, then the enclosing folder");
    assert_eq!(set[0].1.as_deref(), Some("BPC"));

    let again = dreams::opml::import(&v, OPML).await.unwrap();
    assert!(again.added.is_empty());
    assert_eq!(again.skipped.len(), 2);
}

#[tokio::test]
async fn exported_opml_imports_into_another_vault_as_the_same_feeds() {
    let mut dirs = Dirs(vec![]);
    let a = empty_vault(&mut dirs).await;
    dreams::opml::import(&a, OPML).await.unwrap();
    let b = empty_vault(&mut dirs).await;
    dreams::opml::import(&b, &dreams::opml::export(&a).await.unwrap()).await.unwrap();
    assert_eq!(feed_set(&a).await, feed_set(&b).await);
}

#[tokio::test]
async fn a_pull_reports_each_unreachable_feed_and_goes_on() {
    let mut dirs = Dirs(vec![]);
    let v = empty_vault(&mut dirs).await;
    // Port 9 (discard) on localhost refuses at once: no network needed.
    for url in ["http://127.0.0.1:9/b.xml", "http://127.0.0.1:9/a.xml"] {
        feed::add(&v, url, &Scrape::default(), None, None, None, None).await.unwrap();
    }
    let r = feed::pull(&v, None).await.unwrap();
    assert!(r.feeds.is_empty());
    let failed: Vec<&str> = r.errors.iter().map(|e| e.feed.as_str()).collect();
    assert_eq!(failed, ["feeds/127-0-0-1-9-a-xml.md", "feeds/127-0-0-1-9-b-xml.md"], "in path order");
}

/// A local server for one feed: the RSS fixture with `ETag: "v1"`, or a 304
/// when the request sends that ETag back. Returns its feed URL and a count
/// of the 304s it sent.
fn etag_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::Ordering;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/rss.xml", listener.local_addr().unwrap());
    let not_modified = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = not_modified.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buf = [0; 4096];
            let n = stream.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
            let response = if request.contains("if-none-match: \"v1\"") {
                count.fetch_add(1, Ordering::SeqCst);
                "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n".to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{RSS}",
                    RSS.len()
                )
            };
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (url, not_modified)
}

#[tokio::test]
async fn an_unchanged_feed_answers_304_and_new_options_fetch_it_in_full() {
    use std::sync::atomic::Ordering;
    let mut dirs = Dirs(vec![]);
    let v = empty_vault(&mut dirs).await;
    let (url, not_modified) = etag_server();
    feed::add(&v, &url, &Scrape::default(), None, None, None, None).await.unwrap();

    let first = feed::pull(&v, None).await.unwrap();
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.feeds[0].items.len(), 2);
    let f = feed::feeds(&v, None).await.unwrap().remove(0);
    assert_eq!(f.cache_validators().etag.as_deref(), Some("\"v1\""), "saved once the items are written");

    let second = feed::pull(&v, None).await.unwrap();
    assert!(second.errors.is_empty() && second.feeds.is_empty(), "a 304 is no items and no error");
    assert_eq!(not_modified.load(Ordering::SeqCst), 1);

    let f = feed::add(&v, &url, &Scrape { limit: Some(1), ..Default::default() }, None, None, None, None).await.unwrap();
    assert!(f.cache_validators().is_empty(), "new options clear the validators");
    feed::pull(&v, None).await.unwrap();
    assert_eq!(not_modified.load(Ordering::SeqCst), 1, "so the next pull fetches in full");
}

#[tokio::test]
async fn a_failing_feed_backs_off_and_pulling_it_by_name_still_tries() {
    let mut dirs = Dirs(vec![]);
    let v = empty_vault(&mut dirs).await;
    // Port 9 (discard) on localhost refuses at once: no network needed.
    let f = feed::add(&v, "http://127.0.0.1:9/dead.xml", &Scrape::default(), None, None, None, None).await.unwrap();
    let get = || async { feed::feeds(&v, None).await.unwrap().remove(0) };

    let r = feed::pull(&v, None).await.unwrap();
    assert_eq!((r.errors.len(), r.waiting.len()), (1, 0));
    let g = get().await;
    assert_eq!((g.failures(), g.retry_after()), (1, None), "one failure waits for nothing");

    let before = dreams::vault::now_ms();
    let r = feed::pull(&v, None).await.unwrap();
    assert_eq!(r.errors.len(), 1);
    let g = get().await;
    assert_eq!(g.failures(), 2);
    let wait = g.retry_after().unwrap() - before;
    let day = 24 * 60 * 60 * 1000;
    assert!((day * 8 / 10..=day * 12 / 10 + 60_000).contains(&wait), "about a day: {wait}");

    let r = feed::pull(&v, None).await.unwrap();
    assert!(r.errors.is_empty(), "skipped, not tried");
    assert_eq!(r.waiting, std::slice::from_ref(&f.path()));

    let r = feed::pull(&v, Some(f.path())).await.unwrap();
    assert_eq!(r.errors.len(), 1, "by name, it is tried");
    assert_eq!(get().await.failures(), 3);

    let g = feed::add(&v, "http://127.0.0.1:9/dead.xml", &Scrape::default(), None, None, None, None).await.unwrap();
    assert_eq!((g.failures(), g.retry_after()), (0, None), "subscribing again starts over");
}

#[tokio::test]
async fn a_feed_that_works_again_forgets_its_failures() {
    let mut dirs = Dirs(vec![]);
    let v = empty_vault(&mut dirs).await;
    let (url, _) = etag_server();
    let f = feed::add(&v, &url, &Scrape::default(), None, None, None, None).await.unwrap();
    let far = dreams::vault::now_ms() + 10 * 24 * 60 * 60 * 1000;
    let put = Put {
        entity: Some(f.concept.this.to_string()),
        fields: [(feed::FAILURES, json!(5)), (feed::RETRY_AFTER, json!(far))].into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        ..Default::default()
    };
    concept::put(&v, "feed", put, true).await.unwrap();
    assert_eq!(feed::pull(&v, None).await.unwrap().waiting, std::slice::from_ref(&f.path()));

    let r = feed::pull(&v, Some(f.path())).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let g = feed::feeds(&v, None).await.unwrap().remove(0);
    assert_eq!((g.failures(), g.retry_after()), (0, None));
}

#[tokio::test]
async fn seeding_moves_old_urls_to_dreams_http() {
    let mut dirs = Dirs(vec![]);
    let dir = std::env::temp_dir().join(format!("dreams-feeds-{}", uuid::Uuid::now_v7()));
    dirs.0.push(dir.clone());
    let v = Vault::open(&dir).await.unwrap();
    let raw = |path: &str, pairs: &[(&str, &str)]| {
        let mut put = entity::Put::at(path);
        for (the, value) in pairs {
            put = put.with(the, entity::Set::text(*value));
        }
        put
    };
    entity::put(&v, raw("feeds/old.md", &[("dreams.feed/url", "https://example.com/rss"), ("dreams.feed/etag", "\"e1\"")]), true).await.unwrap();
    entity::put(&v, raw("bookmarks/old.md", &[("dreams.bookmark/url", "https://example.com/page")]), true).await.unwrap();
    entity::put(&v, raw("items/old.md", &[("dreams.feed-item/url", "https://example.com/post")]), true).await.unwrap();
    assert!(feed::feeds(&v, None).await.unwrap().is_empty(), "not a feed until migrated");

    dreams::seed::seed(&v).await.unwrap();
    let feeds = feed::feeds(&v, None).await.unwrap();
    assert_eq!(feeds.iter().map(|f| f.path()).collect::<Vec<_>>(), ["feeds/old.md"]);
    let get = |p: &'static str| {
        let v = &v;
        async move { entity::get(v, p).await.unwrap() }
    };
    let f = get("feeds/old.md").await;
    assert_eq!(f.text("dreams.http/url"), Some("https://example.com/rss"));
    assert_eq!(f.text("dreams.http/etag"), Some("\"e1\""));
    assert!(f.text("dreams.feed/url").is_none() && f.text("dreams.feed/etag").is_none());
    let b = get("bookmarks/old.md").await;
    assert_eq!(b.text("dreams.http/url"), Some("https://example.com/page"));
    assert_eq!(b.text(dreams::entity::CONCEPT), Some("bookmark"));
    assert_eq!(get("items/old.md").await.text("dreams.http/url"), Some("https://example.com/post"));
    assert_eq!(dreams::feed::migrate_http(&v).await.unwrap(), 0, "once is enough");
}

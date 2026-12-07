//! Feeds (SPEC §11): entities shown as `feed`, with a `dreams.http/url`, and the html2feed
//! options that turn the URL into items. html2feed reads any URL: a feed,
//! the feed a page advertises, or one built from the page's links and
//! sitemap. A pull writes one item entity per item. An item's entity id
//! comes from (feed, key), so two devices pulling the same feed converge on
//! the same entities. An item whose key fact exists was seen; deleting an
//! item keeps its feed and key facts as that marker.

use std::collections::BTreeMap;
use std::path::Path;

use dialog_artifacts::Entity;
use dialog_repository::schema::EntityExt as _;
use futures_util::StreamExt as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use sha2::{Digest, Sha256};

use dialog_query::Query;

use crate::concepts;
use crate::error::{Error, Result};
use crate::hash::sha256_hex;
use crate::concept::{self, Put};
use crate::entity;
use crate::vault::{self, Vault};

// Field names of the feed and feed-item concepts: what feeds write through them.
pub const URL: &str = "url";
pub const INSTRUCTIONS: &str = "instructions";
pub const INCLUDE: &str = "include";
pub const EXCLUDE: &str = "exclude";
pub const ITEM_SELECTOR: &str = "item-selector";
pub const LINK_SELECTOR: &str = "link-selector";
pub const TITLE_SELECTOR: &str = "title-selector";
pub const DATE_SELECTOR: &str = "date-selector";
pub const SUMMARY_SELECTOR: &str = "summary-selector";
pub const LIMIT: &str = "limit";
pub const FORCE_SCRAPE: &str = "force-scrape";
/// The feed's `ETag` at the last pull that wrote its items.
pub const ETAG: &str = "etag";
/// The feed's `Last-Modified` at the last pull that wrote its items.
pub const LAST_MODIFIED: &str = "last-modified";
/// Pulls in a row that failed.
pub const FAILURES: &str = "failures";
/// Unix ms before which a pull of every feed skips this one.
pub const RETRY_AFTER: &str = "retry-after";

/// Characters in a new item's `description`.
pub const DESCRIPTION_CHARS: usize = 150;
/// Feeds a pull fetches at once.
const CONCURRENT_FETCHES: usize = 32;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// The longest a failing feed waits between tries.
const MAX_BACKOFF_MS: u64 = 30 * DAY_MS;

/// The task that pulls every feed on a schedule.
pub const PULL_TASK: &str = "tasks/pull-feeds.json";

/// How a URL becomes items: html2feed's options, named as html2feed-cli
/// names its flags. The `dreams feed` command, the `feed` tool and the feed
/// note all use this one shape.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, JsonSchema, clap::Args)]
pub struct Scrape {
    /// Keep only item URLs matching these globs. `*` matches one path segment, `**` many.
    #[arg(short, long, value_name = "PATTERN")]
    #[serde(default)]
    pub include: Vec<String>,
    /// Drop item URLs matching these globs. Wins over include.
    #[arg(short, long, value_name = "PATTERN")]
    #[serde(default)]
    pub exclude: Vec<String>,
    /// CSS: each match is one item; the selectors below search inside it.
    #[arg(short = 's', long, value_name = "CSS")]
    #[serde(default)]
    pub item_selector: Option<String>,
    /// CSS for item links: the first match in each item, or every match on the page without item_selector. Default a[href].
    #[arg(long, value_name = "CSS")]
    #[serde(default)]
    pub link_selector: Option<String>,
    /// CSS for the item title: text of the first match in the item. Needs item_selector.
    #[arg(long, value_name = "CSS", requires = "item_selector")]
    #[serde(default)]
    pub title_selector: Option<String>,
    /// CSS for the item date: `datetime` attribute or text of the first match in the item. Needs item_selector.
    #[arg(long, value_name = "CSS", requires = "item_selector")]
    #[serde(default)]
    pub date_selector: Option<String>,
    /// CSS for the item summary: text of the first match in the item. Needs item_selector.
    #[arg(long, value_name = "CSS", requires = "item_selector")]
    #[serde(default)]
    pub summary_selector: Option<String>,
    /// Max items. Default 100.
    #[arg(short = 'n', long, value_name = "N")]
    #[serde(default)]
    pub limit: Option<usize>,
    /// Ignore any real feed and build the feed from the page's HTML.
    #[arg(long)]
    #[serde(default)]
    pub force_scrape: bool,
}

impl Scrape {
    pub fn options(&self) -> html2feed::Options {
        html2feed::Options {
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            selectors: html2feed::Selectors {
                item: self.item_selector.clone(),
                link: self.link_selector.clone(),
                title: self.title_selector.clone(),
                date: self.date_selector.clone(),
                summary: self.summary_selector.clone(),
            },
            limit: self.limit.unwrap_or(html2feed::Options::default().limit),
            force_scrape: self.force_scrape,
            ..Default::default()
        }
    }

    /// Every option as a note field. An option left out is null, which
    /// removes it, so subscribing again replaces the options.
    pub fn fields(&self) -> Map<String, Json> {
        let list = |v: &Vec<String>| if v.is_empty() { Json::Null } else { json!(v) };
        let opt = |v: &Option<String>| v.as_ref().map_or(Json::Null, |s| json!(s));
        [
            (INCLUDE, list(&self.include)),
            (EXCLUDE, list(&self.exclude)),
            (ITEM_SELECTOR, opt(&self.item_selector)),
            (LINK_SELECTOR, opt(&self.link_selector)),
            (TITLE_SELECTOR, opt(&self.title_selector)),
            (DATE_SELECTOR, opt(&self.date_selector)),
            (SUMMARY_SELECTOR, opt(&self.summary_selector)),
            (LIMIT, self.limit.map_or(Json::Null, |n| json!(n))),
            (FORCE_SCRAPE, if self.force_scrape { json!(true) } else { Json::Null }),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }
}

/// A feed: its concept, with every value of its `all:` fields. Dialog
/// gives one row per value of each `all:` field, so `concept.tag`,
/// `concept.include` and `concept.exclude` hold one value of many; read
/// `tags`, `include` and `exclude` instead.
#[derive(Debug, Clone)]
pub struct Feed {
    pub concept: concepts::Feed,
    pub tags: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Feed {
    /// A feed from its concept's rows: every other field is the same in each.
    fn from_rows(rows: &[concepts::Feed]) -> Feed {
        let all = |get: fn(&concepts::Feed) -> Option<String>| {
            let mut out: Vec<String> = Vec::new();
            for v in rows.iter().filter_map(get) {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
            out
        };
        Feed {
            tags: all(|r| r.tag.as_ref().map(|t| t.0.clone())),
            include: all(|r| r.include.as_ref().map(|i| i.0.clone())),
            exclude: all(|r| r.exclude.as_ref().map(|e| e.0.clone())),
            concept: rows[0].clone(),
        }
    }

    pub fn path(&self) -> &str {
        &self.concept.path.0
    }

    /// How to scrape it, as `feed add` takes and html2feed reads it.
    pub fn scrape(&self) -> Scrape {
        let f = &self.concept;
        Scrape {
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            item_selector: f.item_selector.as_ref().map(|s| s.0.clone()),
            link_selector: f.link_selector.as_ref().map(|s| s.0.clone()),
            title_selector: f.title_selector.as_ref().map(|s| s.0.clone()),
            date_selector: f.date_selector.as_ref().map(|s| s.0.clone()),
            summary_selector: f.summary_selector.as_ref().map(|s| s.0.clone()),
            limit: f.limit.as_ref().map(|l| l.0 as usize),
            force_scrape: f.force_scrape.as_ref().is_some_and(|b| b.0),
        }
    }

    /// Sent with the next pull: an unchanged feed answers 304 and is skipped.
    pub fn cache_validators(&self) -> html2feed::CacheValidators {
        html2feed::CacheValidators {
            etag: self.concept.etag.as_ref().map(|e| e.0.clone()),
            last_modified: self.concept.last_modified.as_ref().map(|l| l.0.clone()),
        }
    }

    /// Pulls in a row that failed.
    pub fn failures(&self) -> u64 {
        self.concept.failures.as_ref().map_or(0, |n| n.0)
    }

    /// Unix ms before which a pull of every feed skips this one.
    pub fn retry_after(&self) -> Option<u64> {
        self.concept.retry_after.as_ref().map(|r| r.0)
    }

    /// Where the items go: the feed's path without its extension.
    pub fn base(&self) -> String {
        Path::new(self.path()).with_extension("").to_string_lossy().into_owned()
    }
}

/// The path a new feed gets when it is given none: `feeds/<url-slug>.md`,
/// so two feeds on one host get two paths.
pub fn default_path(url: &str) -> Result<String> {
    match crate::slug::url_slug(url) {
        s if s.is_empty() => Err(Error::invalid(format!("cannot make a path from {url:?}; pass a path"))),
        s => Ok(format!("feeds/{s}.md")),
    }
}

/// One item to write.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub key: String,
    pub path: String,
    pub title: Option<String>,
    pub content: Option<String>,
    pub url: Option<String>,
    pub published: Option<String>,
}

/// Fetch `url` and turn it into a feed, with html2feed's warnings
/// (selectors that matched nothing, a source with no items).
pub async fn fetch(url: &str, scrape: &Scrape) -> Result<(html2feed::Feed, Vec<String>)> {
    html2feed::feed_for(&html2feed::client(), url, &scrape.options()).await.map_err(|e| Error::invalid(e.to_string()))
}

/// [`fetch`], made conditional by `cache`: None when the server says the
/// feed has not changed since the fetch that gave `cache`.
pub async fn fetch_if_changed(
    url: &str,
    scrape: &Scrape,
    cache: &html2feed::CacheValidators,
) -> Result<Option<(html2feed::Feed, Vec<String>)>> {
    let opts = html2feed::Options { cache_validators: cache.clone(), ..scrape.options() };
    match html2feed::feed_for(&html2feed::client(), url, &opts).await {
        Ok(fetched) => Ok(Some(fetched)),
        Err(html2feed::Error::NotModified { .. }) => Ok(None),
        Err(e) => Err(Error::invalid(e.to_string())),
    }
}

/// The items to write under `base`, oldest first. Pure.
pub fn drafts(base: &str, feed: &html2feed::Feed) -> Vec<Draft> {
    feed.items
        .iter()
        .rev()
        .filter(|i| !i.id.trim().is_empty())
        .map(|i| Draft {
            key: i.id.clone(),
            path: format!("{base}/{}.md", sha256_hex(i.id.as_bytes())),
            title: i.title.clone(),
            content: i.content_html.clone().or_else(|| i.summary.clone()),
            url: i.url.clone(),
            published: i.date_published.map(|d| d.to_string()),
        })
        .collect()
}

/// An item as a preview or a pull reports it.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct NewItem {
    /// Where the item was written. None in a preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    /// The start of the content as plain text.
    pub description: String,
}

impl NewItem {
    fn of(d: &Draft, path: Option<String>) -> NewItem {
        // Content is often HTML.
        let content = d.content.clone().unwrap_or_default();
        let text = html2text::config::plain_no_decorate().string_from_read(content.as_bytes(), 10_000).unwrap_or(content);
        NewItem {
            path,
            title: d.title.clone().unwrap_or_default(),
            url: d.url.clone(),
            published: d.published.clone(),
            description: crate::text::truncate(&text, DESCRIPTION_CHARS),
        }
    }
}

/// What a URL would give as a feed. Nothing is written.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Preview {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_page_url: Option<String>,
    /// Oldest first.
    pub items: Vec<NewItem>,
    /// Selectors that matched nothing, or a source with no items.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

pub async fn preview(url: &str, scrape: &Scrape) -> Result<Preview> {
    let (f, warnings) = fetch(url, scrape).await?;
    let items = drafts("", &f).iter().map(|d| NewItem::of(d, None)).collect();
    Ok(Preview { title: f.title, home_page_url: f.home_page_url, items, warnings })
}

/// A subscription as it was written.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Subscribed {
    /// The feed note's path.
    pub feed: String,
    /// The items saved now, oldest first.
    pub items: Vec<NewItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// tasks/pull-feeds.json is deployed here, so the feed is pulled twice a day.
    pub scheduled: bool,
}

/// Write the feed note with `scrape` as its options, then save its items.
/// Subscribing again to the same path replaces its options and saves only
/// unseen items. Fields given as None are left alone.
pub async fn subscribe(
    vault: &Vault,
    url: &str,
    scrape: &Scrape,
    path: Option<String>,
    title: Option<String>,
    instructions: Option<String>,
) -> Result<Subscribed> {
    let (f, warnings) = fetch(url, scrape).await?;
    let title = title.or(Some(f.title.clone()).filter(|t| !t.trim().is_empty()));
    let feed = add(vault, url, scrape, path, title, None, instructions).await?;
    let items = apply(vault, &feed, drafts(&feed.base(), &f)).await?;
    Ok(Subscribed { feed: feed.path().to_string(), items, warnings, scheduled: scheduled(vault).await? })
}

/// Whether tasks/pull-feeds.json is deployed here, so feeds are pulled twice a day.
pub async fn scheduled(vault: &Vault) -> Result<bool> {
    Ok(crate::task::list(vault).await?.tasks.iter().any(|t| t.path == PULL_TASK && t.status == "deployed"))
}

/// Write the feed note, and nothing else. Fields given as None are left alone.
pub async fn add(
    vault: &Vault,
    url: &str,
    scrape: &Scrape,
    path: Option<String>,
    title: Option<String>,
    tags: Option<Vec<String>>,
    instructions: Option<String>,
) -> Result<Feed> {
    let path = match path {
        Some(p) => p,
        None => default_path(url)?,
    };
    let mut fields = scrape.fields();
    fields.insert(URL.into(), json!(url));
    if let Some(i) = instructions {
        fields.insert(INSTRUCTIONS.into(), json!(i));
    }
    // New options can change the items, so the next pull must fetch in full:
    // a 304 would hide them.
    fields.insert(ETAG.into(), Json::Null);
    fields.insert(LAST_MODIFIED.into(), Json::Null);
    // A fixed URL or new options are worth trying at the next pull.
    fields.insert(FAILURES.into(), Json::Null);
    fields.insert(RETRY_AFTER.into(), Json::Null);
    if let Some(t) = title {
        fields.insert("title".into(), json!(t));
    }
    if let Some(t) = tags {
        fields.insert("tag".into(), json!(t));
    }
    let put = Put { path: Some(path), fields, ..Default::default() };
    let entity = concept::put(vault, "feed", put, true).await?;
    members(vault, Some(entity)).await?.pop().ok_or_else(|| Error::invalid("the feed was written but is not a feed"))
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct PullError {
    pub feed: String,
    pub error: String,
}

/// The new items of one feed, with what an agent needs to process them.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct FeedItems {
    pub feed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The feed's instructions for the agent that processes its items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub items: Vec<NewItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
pub struct PullReport {
    /// Each feed that has new items, in path order.
    pub feeds: Vec<FeedItems>,
    /// Feeds that failed. The others were still pulled.
    pub errors: Vec<PullError>,
    /// Feeds skipped because they kept failing, in path order. Each is tried
    /// again after its dreams.feed/retry-after, or when pulled by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
}

/// Every member of the Feed concept, or the one `this`, grouped from its
/// rows. A feed is shown as one: its default concept is `feed`, so a
/// bookmark or an item with a URL is not pulled.
async fn members(vault: &Vault, this: Option<Entity>) -> Result<Vec<Feed>> {
    let concept = || "feed".to_string().into();
    let query = match this {
        Some(e) => Query::<concepts::Feed> { this: e.into(), concept: concept(), ..Default::default() },
        None => Query::<concepts::Feed> { concept: concept(), ..Default::default() },
    };
    let mut rows: BTreeMap<String, Vec<concepts::Feed>> = BTreeMap::new();
    for r in vault.members(query).await? {
        rows.entry(r.this.to_string()).or_default().push(r);
    }
    let mut out: Vec<Feed> = rows.values().map(|r| Feed::from_rows(r)).collect();
    out.sort_by(|a, b| a.path().cmp(b.path()));
    Ok(out)
}

/// The feeds to pull: one, or every feed in path order.
pub async fn feeds(vault: &Vault, only: Option<&str>) -> Result<Vec<Feed>> {
    match only {
        Some(href) => {
            let feeds = members(vault, Some(entity::resolve(vault, href).await?)).await?;
            if feeds.is_empty() {
                return Err(Error::invalid(format!("{href} is not a feed")));
            }
            Ok(feeds)
        }
        None => members(vault, None).await,
    }
}

/// Relations that moved to `dreams.http`, and the default concept each
/// old one implies (`None` for an item, which isn't self-named).
const MOVED: [(&str, &str, Option<&str>); 5] = [
    ("dreams.feed/url", crate::webhook::URL, Some("feed")),
    ("dreams.feed/etag", "dreams.http/etag", None),
    ("dreams.feed/last-modified", "dreams.http/last-modified", None),
    ("dreams.feed-item/url", crate::webhook::URL, None),
    ("dreams.bookmark/url", crate::webhook::URL, Some("bookmark")),
];

/// Move feed, item and bookmark facts to the `dreams.http` relations, and
/// show feeds and bookmarks as themselves, so their concepts match them.
/// Unstamped: nothing a note shows changed. Returns how many facts moved.
// ponytail: drop a release after 2026-12, once vaults have migrated.
pub async fn migrate_http(vault: &Vault) -> Result<usize> {
    use dialog_artifacts::{ArtifactSelector, Instruction, Pick, Value};
    let mut changes = Vec::new();
    let mut moved = 0;
    for (old, new, concept) in MOVED {
        for a in vault.claims(ArtifactSelector::new().the(crate::vault::relation(old)?)).await? {
            changes.push(crate::vault::assert(&a.of, new, a.is.clone(), Pick::Last)?);
            if let Some(c) = concept {
                changes.push(crate::vault::assert(&a.of, entity::CONCEPT, Value::String(c.into()), Pick::Last)?);
            }
            changes.push(Instruction::Retract(a));
            moved += 1;
        }
    }
    vault.write_unstamped(changes).await?;
    Ok(moved)
}

/// The item entity for `key` of `feed`: the same on every device.
pub fn item_entity(feed: &Entity, key: &str) -> Entity {
    Entity::of(&(feed.to_string(), key.to_string()))
}

/// Write the items not seen before, and return them. An item whose key
/// fact exists was seen: skip it, even when the feed edited it.
pub async fn apply(vault: &Vault, feed: &Feed, drafts: Vec<Draft>) -> Result<Vec<NewItem>> {
    let mut new = Vec::new();
    for d in drafts {
        let entity = item_entity(&feed.concept.this, &d.key);
        if is_seen(vault, &entity).await? {
            continue;
        }
        let mut fields = Map::new();
        fields.insert("feed".into(), json!(feed.concept.this.to_string()));
        fields.insert("key".into(), json!(d.key));
        for (name, v) in [("url", &d.url), ("published", &d.published), ("title", &d.title), ("content", &d.content)] {
            if let Some(v) = v {
                fields.insert(name.into(), json!(v));
            }
        }
        let put = Put { entity: Some(entity.to_string()), path: Some(d.path.clone()), fields, ..Default::default() };
        concept::put(vault, "feed-item", put, true).await?;
        new.push(NewItem::of(&d, Some(d.path.clone())));
    }
    Ok(new)
}

/// `ms` scaled by a factor in [0.8, 1.2] chosen by `seed`: the same seed
/// always gives the same factor, and different seeds spread evenly. Pure.
pub fn jitter(ms: u64, seed: &[u8]) -> u64 {
    let digest = Sha256::digest(seed);
    let n = u64::from_be_bytes(digest[..8].try_into().expect("a SHA-256 digest has 32 bytes"));
    let factor = 0.8 + 0.4 * (n as f64 / u64::MAX as f64);
    (ms as f64 * factor) as u64
}

/// How long a feed waits after `failures` pulls in a row failed: nothing
/// after one, since outages are often brief, then a day, doubling to at
/// most 30 days, each jittered by `seed`. Pure.
pub fn backoff_ms(failures: u64, seed: &[u8]) -> u64 {
    if failures < 2 {
        return 0;
    }
    let base = DAY_MS.saturating_mul(1 << (failures - 2).min(32)).min(MAX_BACKOFF_MS);
    jitter(base, seed)
}

/// The cache validator fields to write when `cache` differs from the
/// feed's. Pure.
fn cache_fields(feed: &Feed, cache: &html2feed::CacheValidators) -> Map<String, Json> {
    if *cache == feed.cache_validators() {
        return Map::new();
    }
    let value = |v: &Option<String>| v.as_ref().map_or(Json::Null, |s| json!(s));
    [(ETAG, value(&cache.etag)), (LAST_MODIFIED, value(&cache.last_modified))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

/// The backoff fields to write after a pull of `feed` at `now` succeeded
/// or failed. A success clears them; a failure counts it and sets when to
/// try again, seeded by the feed and its count so every device agrees. Pure.
fn backoff_fields(feed: &Feed, ok: bool, now: u64) -> Map<String, Json> {
    let mut fields = Map::new();
    if ok {
        if feed.failures() > 0 || feed.retry_after().is_some() {
            fields.insert(FAILURES.into(), Json::Null);
            fields.insert(RETRY_AFTER.into(), Json::Null);
        }
    } else {
        let failures = feed.failures() + 1;
        let delay = backoff_ms(failures, format!("{}:{failures}", feed.concept.this).as_bytes());
        fields.insert(FAILURES.into(), json!(failures));
        fields.insert(RETRY_AFTER.into(), if delay == 0 { Json::Null } else { json!(now + delay) });
    }
    fields
}

/// Write `fields` on the feed note, if there are any.
async fn write_fields(vault: &Vault, feed: &Feed, fields: Map<String, Json>) -> Result<()> {
    if fields.is_empty() {
        return Ok(());
    }
    let put = Put { entity: Some(feed.concept.this.to_string()), fields, ..Default::default() };
    concept::put(vault, "feed", put, true).await?;
    Ok(())
}

/// Fetch and write one feed or every feed, each with its stored options.
/// Feeds are fetched up to CONCURRENT_FETCHES at once, as they finish, so
/// one slow host does not hold up the others. All are fetched before any is
/// written: a fetch left unpolled during a long write would keep its request
/// timer running and could time out. A feed unchanged since its stored
/// cache validators answers 304 and has no new items. A feed that keeps
/// failing is tried less often (see [`backoff_ms`]); one pulled by name is
/// always tried.
pub async fn pull(vault: &Vault, only: Option<&str>) -> Result<PullReport> {
    let now = vault::now_ms();
    let (feeds, waiting): (Vec<Feed>, Vec<Feed>) = feeds(vault, only)
        .await?
        .into_iter()
        .partition(|f| only.is_some() || f.retry_after().is_none_or(|t| t <= now));
    // Each fetch owns its URL and options: a borrowing closure here is not
    // general enough for the MCP server's Send bound.
    let jobs: Vec<_> = feeds.iter().map(|f| (f.concept.url.0.clone(), f.scrape().clone(), f.cache_validators().clone())).collect();
    let mut fetched: Vec<_> = futures_util::stream::iter(jobs.into_iter().enumerate())
        .map(|(i, (url, scrape, cache))| async move { (i, fetch_if_changed(&url, &scrape, &cache).await) })
        .buffer_unordered(CONCURRENT_FETCHES)
        .collect()
        .await;
    fetched.sort_by_key(|(i, _)| *i);
    let mut report = PullReport { waiting: waiting.into_iter().map(|f| f.path().to_string()).collect(), ..Default::default() };
    for (feed, (_, fetched)) in feeds.into_iter().zip(fetched) {
        let (applied, mut fields) = match fetched {
            Ok(None) => (Ok(Vec::new()), Map::new()),
            // The validators are saved only once the items are written, so a
            // later 304 never stands in for items that were not saved.
            Ok(Some((f, _))) => match apply(vault, &feed, drafts(&feed.base(), &f)).await {
                Ok(items) => (Ok(items), cache_fields(&feed, &f.source.cache_validators)),
                Err(e) => (Err(e), Map::new()),
            },
            Err(e) => (Err(e), Map::new()),
        };
        fields.extend(backoff_fields(&feed, applied.is_ok(), now));
        let written = write_fields(vault, &feed, fields).await;
        // A failed fetch's own error says more than a failed write after it.
        let applied = applied.and_then(|items| written.map(|()| items));
        match applied {
            Ok(items) if items.is_empty() => {}
            Ok(items) => report.feeds.push(FeedItems {
                feed: feed.path().to_string(),
                title: feed.concept.title.map(|t| t.0),
                instructions: feed.concept.instructions.map(|i| i.0),
                items,
            }),
            Err(e) => report.errors.push(PullError { feed: feed.path().to_string(), error: e.to_string() }),
        }
    }
    Ok(report)
}

/// The relations that mark a feed item as seen (SPEC §11).
fn markers() -> [String; 2] {
    [concepts::feed_item::Feed::the().to_string(), concepts::feed_item::Key::the().to_string()]
}

/// Whether the item entity was written before: its seen marker is there,
/// even after the item was deleted.
async fn is_seen(vault: &Vault, entity: &Entity) -> Result<bool> {
    Ok(!vault.values(entity, &markers()[1]).await?.is_empty())
}

/// Delete what an href names. A feed item keeps its feed and key, the
/// marker that it was seen, so a later pull doesn't bring it back.
pub async fn delete(vault: &Vault, href: &str, trusted: bool) -> Result<Entity> {
    let target = entity::resolve(vault, href).await?;
    if !concept::is(vault, "feed-item", &target).await? {
        return entity::delete(vault, href, trusted).await;
    }
    if entity::load(vault, &target).await?.is_protected() && !trusted {
        return Err(Error::protected(href));
    }
    let keep = markers();
    let all = vault.claims(dialog_artifacts::ArtifactSelector::new().of(target.clone())).await?;
    let gone = all.into_iter().filter(|a| !keep.contains(&a.the.to_string()));
    vault.write(gone.map(dialog_artifacts::Instruction::Retract).collect()).await?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, content: Option<&str>, summary: Option<&str>) -> html2feed::Item {
        html2feed::Item {
            id: id.into(),
            title: Some(id.to_uppercase()),
            content_html: content.map(Into::into),
            summary: summary.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn drafts_are_oldest_first_with_stable_keys() {
        let feed = html2feed::parse_feed(b"<rss version=\"2.0\"><channel><title>T</title></channel></rss>", &"https://example.com/rss".parse().unwrap()).unwrap();
        // html2feed lists the newest first.
        let feed = html2feed::Feed {
            items: vec![item("new", Some("<p>Body</p>"), Some("Sum")), item(" ", None, None), item("old", None, Some("Sum"))],
            ..feed
        };
        let d = drafts("feeds/example-com", &feed);
        let keys: Vec<&str> = d.iter().map(|d| d.key.as_str()).collect();
        assert_eq!(keys, ["old", "new"], "oldest first; an empty id is skipped");
        assert_eq!(d[1].path, format!("feeds/example-com/{}.md", sha256_hex(b"new")));
        assert_eq!(d[1].content.as_deref(), Some("<p>Body</p>"), "content wins over summary");
        assert_eq!(d[0].content.as_deref(), Some("Sum"));
        assert_eq!(drafts("feeds/example-com", &feed), d, "the same feed gives the same drafts");
    }

    #[test]
    fn scrape_options_round_trip_through_fields() {
        let s = Scrape {
            include: vec!["https://example.com/blog/**".into()],
            item_selector: Some("article".into()),
            title_selector: Some("h2".into()),
            limit: Some(5),
            force_scrape: true,
            ..Default::default()
        };
        let f = s.fields();
        assert_eq!(f[INCLUDE], json!(["https://example.com/blog/**"]));
        assert_eq!(f[EXCLUDE], Json::Null, "an option left out is removed");
        let o = s.options();
        assert_eq!((o.limit, o.selectors.title.as_deref(), o.force_scrape), (5, Some("h2"), true));
        assert_eq!(Scrape::default().options().limit, 100);
    }

    #[test]
    fn default_paths_use_the_url_slug() {
        assert_eq!(default_path("https://news.ycombinator.com/rss").unwrap(), "feeds/news-ycombinator-com-rss.md");
        assert!(default_path("https://").is_err());
    }

    /// `ms` ± 20%, inclusive.
    fn within_20_percent(got: u64, ms: u64) -> bool {
        (ms * 8 / 10..=ms * 12 / 10).contains(&got)
    }

    #[test]
    fn jitter_is_a_pure_spread_within_20_percent() {
        let ms = 1_000_000;
        let got: Vec<u64> = (0..1000).map(|i| jitter(ms, format!("seed-{i}").as_bytes())).collect();
        assert!(got.iter().all(|&g| within_20_percent(g, ms)));
        assert!(got.iter().any(|&g| g < ms) && got.iter().any(|&g| g > ms), "spread both ways");
        assert_eq!(jitter(ms, b"same"), jitter(ms, b"same"), "same seed, same result");
        assert_ne!(jitter(ms, b"one"), jitter(ms, b"two"));
        assert_eq!(jitter(0, b"any"), 0);
    }

    #[test]
    fn backoff_waits_from_the_second_failure_doubling_to_30_days() {
        assert_eq!(backoff_ms(0, b"s"), 0);
        assert_eq!(backoff_ms(1, b"s"), 0, "one failure is often a blip");
        assert!(within_20_percent(backoff_ms(2, b"s"), DAY_MS));
        assert!(within_20_percent(backoff_ms(3, b"s"), 2 * DAY_MS));
        assert!(within_20_percent(backoff_ms(20, b"s"), MAX_BACKOFF_MS), "capped");
        assert!(within_20_percent(backoff_ms(u64::MAX, b"s"), MAX_BACKOFF_MS), "no overflow");
    }
}

//! Feeds (SPEC §11): entities with `dreams.feed/url`, and the html2feed
//! options that turn the URL into items. html2feed reads any URL: a feed,
//! the feed a page advertises, or one built from the page's links and
//! sitemap. A pull writes one item entity per item. An item's entity id
//! comes from (feed, key), so two devices pulling the same feed converge on
//! the same entities. An item whose key fact exists was seen; deleting an
//! item keeps its feed and key facts as that marker.

use std::path::Path;

use dialog_artifacts::{ArtifactSelector, Entity, Value};
use dialog_repository::schema::EntityExt as _;
use futures_util::StreamExt as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::error::{Error, Result};
use crate::hash::sha256_hex;
use crate::note::{self, Note, Put};
use crate::vault::{self, Vault};

pub const URL: &str = "dreams.feed/url";
pub const INSTRUCTIONS: &str = "dreams.feed/instructions";
pub const INCLUDE: &str = "dreams.feed/include";
pub const EXCLUDE: &str = "dreams.feed/exclude";
pub const ITEM_SELECTOR: &str = "dreams.feed/item-selector";
pub const LINK_SELECTOR: &str = "dreams.feed/link-selector";
pub const TITLE_SELECTOR: &str = "dreams.feed/title-selector";
pub const DATE_SELECTOR: &str = "dreams.feed/date-selector";
pub const SUMMARY_SELECTOR: &str = "dreams.feed/summary-selector";
pub const LIMIT: &str = "dreams.feed/limit";
pub const FORCE_SCRAPE: &str = "dreams.feed/force-scrape";
/// The feed's `ETag` at the last pull that wrote its items.
pub const ETAG: &str = "dreams.feed/etag";
/// The feed's `Last-Modified` at the last pull that wrote its items.
pub const LAST_MODIFIED: &str = "dreams.feed/last-modified";
pub const ITEM_FEED: &str = "dreams.feed-item/feed";
pub const ITEM_KEY: &str = "dreams.feed-item/key";

/// Characters in a new item's `description`.
pub const DESCRIPTION_CHARS: usize = 150;
/// Feeds a pull fetches at once.
const CONCURRENT_FETCHES: usize = 32;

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

    pub fn from_note(note: &Note) -> Scrape {
        let text = |the| note.text(the).map(str::to_string);
        Scrape {
            include: note.texts(INCLUDE),
            exclude: note.texts(EXCLUDE),
            item_selector: text(ITEM_SELECTOR),
            link_selector: text(LINK_SELECTOR),
            title_selector: text(TITLE_SELECTOR),
            date_selector: text(DATE_SELECTOR),
            summary_selector: text(SUMMARY_SELECTOR),
            limit: note.first(LIMIT).and_then(crate::value::natural).map(|n| n as usize),
            force_scrape: matches!(note.first(FORCE_SCRAPE), Some(Value::Boolean(true))),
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

#[derive(Debug, Clone)]
pub struct Feed {
    pub entity: Entity,
    pub path: String,
    pub url: String,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub instructions: Option<String>,
    pub scrape: Scrape,
    /// Sent with the next pull: an unchanged feed answers 304 and is skipped.
    pub cache_validators: html2feed::CacheValidators,
}

impl Feed {
    pub fn from_note(note: &Note) -> Result<Feed> {
        let path = note.path().unwrap_or_default().to_string();
        let url = note.text(URL).ok_or_else(|| Error::invalid(format!("{path} has no {URL}")))?.to_string();
        Ok(Feed {
            entity: note.entity.clone(),
            title: note.text(note::TITLE).map(str::to_string),
            tags: note.texts(note::TAG),
            instructions: note.text(INSTRUCTIONS).map(str::to_string),
            scrape: Scrape::from_note(note),
            cache_validators: html2feed::CacheValidators {
                etag: note.text(ETAG).map(str::to_string),
                last_modified: note.text(LAST_MODIFIED).map(str::to_string),
            },
            url,
            path,
        })
    }

    /// Where the items go: the feed's path without its extension.
    pub fn base(&self) -> String {
        Path::new(&self.path).with_extension("").to_string_lossy().into_owned()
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
    Ok(Subscribed { feed: feed.path, items, warnings, scheduled: scheduled(vault).await? })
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
    let put = Put { path: Some(path), title, tags, fields, concept: Some("feed".into()), ..Default::default() };
    let entity = note::put(vault, put, true).await?;
    Feed::from_note(&note::load(vault, &entity).await?)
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
}

/// The feeds to pull: one, or every feed in path order.
pub async fn feeds(vault: &Vault, only: Option<&str>) -> Result<Vec<Feed>> {
    let entities: Vec<Entity> = match only {
        Some(href) => vec![note::resolve(vault, href).await?],
        None => vault.claims(ArtifactSelector::new().the(vault::relation(URL)?)).await?.into_iter().map(|a| a.of).collect(),
    };
    let mut out = Vec::new();
    for e in entities {
        out.push(Feed::from_note(&note::load(vault, &e).await?)?);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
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
        let entity = item_entity(&feed.entity, &d.key);
        if !note::load(vault, &entity).await?.values(ITEM_KEY).is_empty() {
            continue;
        }
        let mut fields = Map::new();
        fields.insert(ITEM_FEED.into(), json!(feed.entity.to_string()));
        fields.insert(ITEM_KEY.into(), json!(d.key));
        for (name, v) in [("url", &d.url), ("published", &d.published)] {
            if let Some(v) = v {
                fields.insert(format!("dreams.feed-item/{name}"), json!(v));
            }
        }
        let put = Put {
            entity: Some(entity.to_string()),
            path: Some(d.path.clone()),
            title: d.title.clone(),
            content: d.content.clone(),
            fields,
            ..Default::default()
        };
        note::put(vault, put, true).await?;
        new.push(NewItem::of(&d, Some(d.path.clone())));
    }
    Ok(new)
}

/// Store `cache` on the feed note, for the next pull. No write when it is
/// what the note has.
async fn save_cache_validators(vault: &Vault, feed: &Feed, cache: &html2feed::CacheValidators) -> Result<()> {
    if *cache == feed.cache_validators {
        return Ok(());
    }
    let value = |v: &Option<String>| v.as_ref().map_or(Json::Null, |s| json!(s));
    let fields = [(ETAG, value(&cache.etag)), (LAST_MODIFIED, value(&cache.last_modified))];
    let put = Put {
        entity: Some(feed.entity.to_string()),
        fields: fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        ..Default::default()
    };
    note::put(vault, put, true).await?;
    Ok(())
}

/// Fetch and write one feed or every feed, each with its stored options.
/// Feeds are fetched up to CONCURRENT_FETCHES at once, as they finish, so
/// one slow host does not hold up the others. All are fetched before any is
/// written: a fetch left unpolled during a long write would keep its request
/// timer running and could time out. A feed unchanged since its stored
/// cache validators answers 304 and has no new items.
pub async fn pull(vault: &Vault, only: Option<&str>) -> Result<PullReport> {
    let feeds = feeds(vault, only).await?;
    // Each fetch owns its URL and options: a borrowing closure here is not
    // general enough for the MCP server's Send bound.
    let jobs: Vec<_> = feeds.iter().map(|f| (f.url.clone(), f.scrape.clone(), f.cache_validators.clone())).collect();
    let mut fetched: Vec<_> = futures_util::stream::iter(jobs.into_iter().enumerate())
        .map(|(i, (url, scrape, cache))| async move { (i, fetch_if_changed(&url, &scrape, &cache).await) })
        .buffer_unordered(CONCURRENT_FETCHES)
        .collect()
        .await;
    fetched.sort_by_key(|(i, _)| *i);
    let mut report = PullReport::default();
    for (feed, (_, fetched)) in feeds.into_iter().zip(fetched) {
        let applied = match fetched {
            Ok(None) => Ok(Vec::new()),
            // The validators are saved only once the items are written, so a
            // later 304 never stands in for items that were not saved.
            Ok(Some((f, _))) => match apply(vault, &feed, drafts(&feed.base(), &f)).await {
                Ok(items) => save_cache_validators(vault, &feed, &f.source.cache_validators).await.map(|()| items),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        match applied {
            Ok(items) if items.is_empty() => {}
            Ok(items) => report.feeds.push(FeedItems {
                feed: feed.path.clone(),
                title: feed.title,
                instructions: feed.instructions,
                items,
            }),
            Err(e) => report.errors.push(PullError { feed: feed.path, error: e.to_string() }),
        }
    }
    Ok(report)
}

/// Whether `note` is a feed item: deleting it keeps the seen marker.
pub fn is_item(note: &Note) -> bool {
    !note.values(ITEM_KEY).is_empty()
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
}

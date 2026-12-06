//! A feed: its attributes, and the Feed concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The address
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct Url(pub String);

/// Keep only item URLs matching these globs
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
#[pick(all)]
pub struct Include(pub String);

/// Drop item URLs matching these globs
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
#[pick(all)]
pub struct Exclude(pub String);

/// CSS: each match is one item
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct ItemSelector(pub String);

/// CSS: item links
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct LinkSelector(pub String);

/// CSS: item title, inside an item
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct TitleSelector(pub String);

/// CSS: item date, inside an item
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct DateSelector(pub String);

/// CSS: item summary, inside an item
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct SummarySelector(pub String);

/// Max items per pull. Default 100
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct Limit(pub u64);

/// Ignore any real feed and scrape the HTML
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct ForceScrape(pub bool);

/// For the agent that processes the items
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct Instructions(pub String);

/// The ETag at the last pull, sent back so an unchanged feed is skipped
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct Etag(pub String);

/// The Last-Modified at the last pull, sent back so an unchanged feed is skipped
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct LastModified(pub String);

/// Pulls in a row that failed
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct Failures(pub u64);

/// Unix ms before which a pull of every feed skips this one
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed")]
pub struct RetryAfter(pub u64);

/// A resource to pull. Read its instructions before you process its items.
#[derive(Concept, Clone, Debug)]
pub struct Feed {
    pub this: Entity,
    pub path: note::Path,
    pub title: Option<note::Title>,
    pub tag: Option<note::Tag>,
    pub url: Url,
    pub include: Option<Include>,
    pub exclude: Option<Exclude>,
    pub item_selector: Option<ItemSelector>,
    pub link_selector: Option<LinkSelector>,
    pub title_selector: Option<TitleSelector>,
    pub date_selector: Option<DateSelector>,
    pub summary_selector: Option<SummarySelector>,
    pub limit: Option<Limit>,
    pub force_scrape: Option<ForceScrape>,
    pub instructions: Option<Instructions>,
    pub etag: Option<Etag>,
    pub last_modified: Option<LastModified>,
    pub failures: Option<Failures>,
    pub retry_after: Option<RetryAfter>,
}

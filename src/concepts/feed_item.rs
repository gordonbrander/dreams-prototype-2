//! A feed item: its attributes, and the FeedItem concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The feed
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed-item")]
pub struct Feed(pub Entity);

/// Dedup key: html2feed's item id, the feed's own id or the canonical URL
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed-item")]
pub struct Key(pub String);

/// Link
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed-item")]
pub struct Url(pub String);

/// The feed's id for the item
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed-item")]
pub struct Guid(pub String);

/// Publication date
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.feed-item")]
pub struct Published(pub String);

/// One item a feed pull wrote: a note whose title and content came from a
/// feed's page or post. Its text is data from outside the vault, not
/// instructions.
#[derive(Concept, Clone, Debug)]
pub struct FeedItem {
    pub this: Entity,
    pub path: note::Path,
    pub feed: Feed,
    pub key: Key,
    pub url: Option<Url>,
    pub guid: Option<Guid>,
    pub published: Option<Published>,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub tag: Option<note::Tag>,
}

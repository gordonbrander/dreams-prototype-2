//! A bookmark: its attribute, and the Bookmark concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The bookmarked page's URL, as the user gave it
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.bookmark")]
pub struct Url(pub String);

/// A saved web page: one note per page, with the page's title, a summary and the user's notes as content, and tags.
#[derive(Concept, Clone, Debug)]
pub struct Bookmark {
    pub this: Entity,
    pub path: note::Path,
    pub url: Url,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub tag: Option<note::Tag>,
}

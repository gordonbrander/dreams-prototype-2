//! A bookmark: the Bookmark concept.

use dialog_query::{Concept, Entity};

use crate::concepts::{entity, http, note};

/// A saved web page: one note per page, with the page's title, a summary and the user's notes as content, and tags.
#[derive(Concept, Clone, Debug)]
pub struct Bookmark {
    pub this: Entity,
    pub path: note::Path,
    /// Always `bookmark` (see `concept::SELF_NAMED`)
    pub concept: entity::Concept,
    /// The page's URL, as the user gave it
    pub url: http::Url,
    pub title: Option<note::Title>,
    pub content: Option<note::Content>,
    pub tag: Option<note::Tag>,
}

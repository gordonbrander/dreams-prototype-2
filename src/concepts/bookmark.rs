//! A bookmark: its attribute, and the Bookmark concept.

use dialog_query::{Attribute, Concept, Entity};

use crate::concepts::note;

/// The page
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.bookmark")]
pub struct Url(pub String);

/// A saved web page. The content is a summary and the user's notes.
#[derive(Concept, Clone, Debug)]
pub struct Bookmark {
    pub this: Entity,
    pub path: note::Path,
    pub url: Url,
}

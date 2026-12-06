//! A deploy version's attribute: what it froze.

use dialog_query::{Attribute, Entity};

/// The task or runner this is a frozen copy of
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.version")]
pub struct Source(pub Entity);

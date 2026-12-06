//! Prompts (SPEC §11): notes with `dreams.prompt/name`, served as MCP
//! prompts. A prompt is instructions only: it declares no arguments. The
//! user's own text reaches the model beside it.

use dialog_query::Query;

use crate::error::Result;
use crate::skill::newest_per_name;
use crate::vault::Vault;

pub use crate::concepts::Prompt;

/// Every member of the Prompt concept, one per name.
pub async fn list(vault: &Vault) -> Result<Vec<Prompt>> {
    let prompts = vault.members(Query::<Prompt>::default()).await?;
    Ok(newest_per_name(prompts, |p| &p.name.0, |p| p.updated.as_ref().map(|u| u.0)))
}

pub async fn find(vault: &Vault, name: &str) -> Result<Option<Prompt>> {
    Ok(list(vault).await?.into_iter().find(|p| p.name.0 == name))
}

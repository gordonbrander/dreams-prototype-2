//! HTTP attributes: what an entity says about a resource on the web or a
//! request to one. Concepts such as Feed, Bookmark and Webhook collect them.

use dialog_query::Attribute;

/// The address; a webhook's may name `$VARS` from its env file
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct Url(pub String);

/// The request method. Default POST
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct Method(pub String);

/// Request headers, as a JSON object of strings; values may name `$VARS`
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct Header(pub String);

/// The request body, as a JSON template: `{name}` in its strings is filled in
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct Body(pub String);

/// The ETag of the last response, sent back so an unchanged resource is skipped
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct Etag(pub String);

/// The Last-Modified of the last response, sent back so an unchanged resource is skipped
#[derive(Attribute, Clone, PartialEq)]
#[domain("dreams.http")]
pub struct LastModified(pub String);

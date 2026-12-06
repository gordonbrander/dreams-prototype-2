//! OPML: the file feed readers import and export their subscriptions in.
//! Importing writes feed notes only; `tasks/pull-feeds.json` pulls their
//! items. A feed's `category` and the folders it sits in become its tags,
//! and its tags become `category` again on export, with no folders.

use std::collections::HashSet;

use quick_xml::escape::escape;
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use schemars::JsonSchema;
use serde::Serialize;

use crate::error::{Error, Result};
use crate::feed::{self, Scrape};
use crate::vault::Vault;

/// One feed in an OPML file.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub title: Option<String>,
    pub url: String,
    pub tags: Vec<String>,
}

/// Every `<outline>` with an `xmlUrl`, at any depth, in file order. Its
/// tags are its `category` values, then the names of the folders (outlines
/// with no `xmlUrl`) it sits in, outermost first, each slugified once. Pure.
pub fn parse(xml: &str) -> Result<Vec<Entry>> {
    let bad = |e: &dyn std::fmt::Display| Error::invalid(format!("not OPML: {e}"));
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    // One per open <outline>: its tag if it is a folder.
    let mut folders: Vec<Option<String>> = Vec::new();
    loop {
        let event = reader.read_event().map_err(|e| bad(&e))?;
        let (e, open) = match &event {
            Event::Start(e) if e.name().as_ref() == "outline" => (e, true),
            Event::Empty(e) if e.name().as_ref() == "outline" => (e, false),
            Event::End(e) if e.name().as_ref() == "outline" => {
                folders.pop();
                continue;
            }
            Event::Eof => return Ok(out),
            _ => continue,
        };
        let (mut title, mut text, mut url, mut category) = (None, None, None, None);
        for a in e.attributes() {
            let a = a.map_err(|e| bad(&e))?;
            let v = a.normalized_value(XmlVersion::Implicit1_0).map_err(|e| bad(&e))?.trim().to_string();
            let v = Some(v).filter(|v| !v.is_empty());
            match a.key.as_ref() {
                "title" => title = v,
                "text" => text = v,
                "xmlUrl" => url = v,
                "category" => category = v,
                _ => {}
            }
        }
        let name = title.or(text);
        let folder = match url {
            Some(url) => {
                let mut tags: Vec<String> = Vec::new();
                let categories = category.iter().flat_map(|c| c.split(',')).map(|t| ::slug::slugify(t.trim()));
                for t in categories.chain(folders.iter().flatten().cloned()) {
                    if !t.is_empty() && !tags.contains(&t) {
                        tags.push(t);
                    }
                }
                out.push(Entry { title: name, url, tags });
                None
            }
            None => name.map(::slug::slugify).filter(|t| !t.is_empty()),
        };
        if open {
            folders.push(folder);
        }
    }
}

/// `entries` as an OPML document, one flat outline per feed. A feed with
/// no title is named by its URL. Pure.
pub fn render(title: &str, entries: &[Entry]) -> String {
    let mut s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n<head><title>{}</title></head>\n<body>\n",
        escape(title)
    );
    for e in entries {
        let name = escape(e.title.as_deref().unwrap_or(&e.url));
        s += &format!("  <outline type=\"rss\" text=\"{name}\" title=\"{name}\" xmlUrl=\"{}\"", escape(e.url.as_str()));
        if !e.tags.is_empty() {
            s += &format!(" category=\"{}\"", escape(e.tags.join(",")));
        }
        s += "/>\n";
    }
    s + "</body>\n</opml>\n"
}

/// What an import wrote.
#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
pub struct Imported {
    /// The feed notes written.
    pub added: Vec<String>,
    /// URLs left alone: already a feed, or with no usable path.
    pub skipped: Vec<String>,
    /// tasks/pull-feeds.json is deployed here, so the feeds are pulled twice a day.
    pub scheduled: bool,
}

/// Write a feed note for each entry of `xml` that is not a feed yet. A feed
/// already in the vault, by URL or by path, is never overwritten, so
/// importing again adds nothing.
pub async fn import(vault: &Vault, xml: &str) -> Result<Imported> {
    let entries = parse(xml)?;
    let existing = feed::feeds(vault, None).await?;
    let mut urls: HashSet<String> = existing.iter().map(|f| f.concept.url.0.clone()).collect();
    let mut paths: HashSet<String> = existing.into_iter().map(|f| f.path().to_string()).collect();
    let mut out = Imported::default();
    for e in entries {
        let path = match feed::default_path(&e.url) {
            Ok(p) if !urls.contains(&e.url) && !paths.contains(&p) => p,
            _ => {
                out.skipped.push(e.url);
                continue;
            }
        };
        urls.insert(e.url.clone());
        paths.insert(path.clone());
        feed::add(vault, &e.url, &Scrape::default(), Some(path.clone()), e.title, Some(e.tags), None).await?;
        out.added.push(path);
    }
    out.scheduled = feed::scheduled(vault).await?;
    Ok(out)
}

/// Every feed as OPML, in path order.
pub async fn export(vault: &Vault) -> Result<String> {
    let entries: Vec<Entry> = feed::feeds(vault, None)
        .await?
        .into_iter()
        .map(|f| {
            let mut tags = f.tags;
            tags.sort();
            Entry { title: f.concept.title.map(|t| t.0), url: f.concept.url.0, tags }
        })
        .collect();
    Ok(render("Dreams feeds", &entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_every_feed_outline_at_any_depth() {
        let xml = r#"<?xml version="1.0"?>
<opml version="1.0"><head><title>t</title></head><body>
<outline text="Folder">
  <outline text="Martin Kleppmann&#39;s blog" title="Martin Kleppmann&#39;s blog" category="Cypherpunk" xmlUrl="https://feeds.feedburner.com/martinkl?format=xml" />
  <outline title="" text="Only text" category="Games, Favs,Fundamental Needs" xmlUrl="https://a.example/feed?x=1&amp;y=2"/>
</outline>
<outline text="" title="" xmlUrl="https://b.example/rss"></outline>
<outline text="No feed here"/>
</body></opml>"#;
        let e = parse(xml).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].title.as_deref(), Some("Martin Kleppmann's blog"));
        assert_eq!(e[0].url, "https://feeds.feedburner.com/martinkl?format=xml");
        assert_eq!(e[0].tags, ["cypherpunk", "folder"]);
        assert_eq!(e[1].title.as_deref(), Some("Only text"), "text stands in for an empty title");
        assert_eq!(e[1].url, "https://a.example/feed?x=1&y=2");
        assert_eq!(e[1].tags, ["games", "favs", "fundamental-needs", "folder"]);
        assert_eq!(e[2], Entry { title: None, url: "https://b.example/rss".into(), tags: vec![] });
    }

    #[test]
    fn nested_folders_tag_their_feeds_once_each() {
        let xml = r#"<opml><body>
<outline text="Tech"><outline title="AI Stuff">
  <outline text="A" category="ai,Tech" xmlUrl="https://a.example/rss"/>
</outline>
  <outline text="B" xmlUrl="https://b.example/rss"/>
</outline>
<outline text="C" xmlUrl="https://c.example/rss"/>
</body></opml>"#;
        let tags: Vec<Vec<String>> = parse(xml).unwrap().into_iter().map(|e| e.tags).collect();
        assert_eq!(tags, [vec!["ai", "tech", "ai-stuff"], vec!["tech"], vec![]]);
    }

    #[test]
    fn render_then_parse_gives_the_entries_back() {
        let entries = vec![
            Entry { title: Some("Q&A <weekly> 'n' \"more\"".into()), url: "https://a.example/f?x=1&y=2".into(), tags: vec!["ai".into(), "software".into()] },
            Entry { title: Some("Plain".into()), url: "https://b.example/rss".into(), tags: vec![] },
        ];
        assert_eq!(parse(&render("Mine & yours", &entries)).unwrap(), entries);
    }

    #[test]
    fn parse_refuses_broken_xml() {
        assert!(parse("<opml><body><outline xmlUrl=\"x></body>").is_err());
    }
}

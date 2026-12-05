//! Slugs for document ids.

/// `https://www.Example.com:8080/a?b` to `example-com-8080`: the origin
/// rules of the bookmark skill.
pub fn origin_slug(url: &str) -> String {
    let lower = url.to_lowercase();
    let rest = lower.split_once("://").map_or(lower.as_str(), |(_, r)| r);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    ::slug::slugify(rest.split('/').next().unwrap_or_default())
}

/// `https://www.Example.com/feed?x=1#top` to `example-com-feed-x-1`: the
/// whole URL but its scheme, `www.` and fragment, so two feeds on one host
/// get two slugs.
pub fn url_slug(url: &str) -> String {
    let lower = url.to_lowercase();
    let rest = lower.split_once("://").map_or(lower.as_str(), |(_, r)| r);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    ::slug::slugify(rest.split('#').next().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_slugs_follow_the_bookmark_rules() {
        assert_eq!(origin_slug("https://www.example.com/foo/bar?x=1"), "example-com");
        assert_eq!(origin_slug("http://Example.com/"), "example-com");
        assert_eq!(origin_slug("https://blog.example.org/2026/09/my_post.html#part-2"), "blog-example-org");
        assert_eq!(origin_slug("http://localhost:8080/docs"), "localhost-8080");
    }

    #[test]
    fn url_slugs_keep_the_path_and_query() {
        assert_eq!(url_slug("https://www.ribbonfarm.com/feed/"), "ribbonfarm-com-feed");
        assert_eq!(url_slug("https://feeds.feedburner.com/martinkl?format=xml"), "feeds-feedburner-com-martinkl-format-xml");
        assert_eq!(url_slug("http://Example.com/a#frag"), "example-com-a");
    }
}

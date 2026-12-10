// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

//! Feed documents: RSS 2.0 (and the 0.9x / 1.0 item shape) and Atom, with
//! the torrent extensions indexers use (`enclosure`, `torznab:attr` /
//! `newznab:attr`, `torrent:magnetURI`, `torrent:contentLength`). Only what
//! the RSS features need is read; anything else is skipped.

use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};

/// Longest description kept, bytes.
const MAX_DESCRIPTION: usize = 16 * 1024;
/// Longest non-description text field kept, bytes.
const MAX_FIELD: usize = 4 * 1024;
/// Maximum XML nesting depth accepted.
const MAX_DEPTH: usize = 64;
/// Most items read from one document.
const MAX_ITEMS: usize = 1000;

/// A feed document.
#[derive(Debug, Default, PartialEq)]
pub struct ParsedFeed {
    /// The channel's title.
    pub title: Option<String>,
    /// Items in document order.
    pub items: Vec<ParsedItem>,
}

/// An item (RSS) or entry (Atom).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ParsedItem {
    /// `guid` / `id`.
    pub id: Option<String>,
    /// Title.
    pub title: Option<String>,
    /// Link.
    pub link: Option<String>,
    /// Published, unix seconds.
    pub date: Option<u64>,
    /// Description or summary (bounded).
    pub description: Option<String>,
    /// Author.
    pub author: Option<String>,
    /// Enclosure: URL, type.
    pub enclosure: Option<(String, Option<String>)>,
    /// A magnet link from the torrent extensions.
    pub magnet: Option<String>,
    /// Content size, bytes.
    pub size: Option<u64>,
}

impl ParsedItem {
    /// What to add: a `.torrent` enclosure, a magnet link, any enclosure,
    /// or the link.
    pub fn torrent_url(&self) -> Option<String> {
        let torrent_type = |t: &Option<String>| {
            t.as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("application/x-bittorrent"))
        };
        match &self.enclosure {
            Some((url, t)) if torrent_type(t) => Some(url.clone()),
            _ => self
                .magnet
                .clone()
                .or_else(|| self.enclosure.as_ref().map(|(u, _)| u.clone()))
                .or_else(|| self.link.clone()),
        }
    }

    /// A stable identity within the feed: the `guid`, else the link, else
    /// the title and date.
    pub fn key(&self) -> String {
        self.id
            .clone()
            .or_else(|| self.link.clone())
            .unwrap_or_else(|| {
                format!(
                    "{}@{}",
                    self.title.as_deref().unwrap_or(""),
                    self.date.unwrap_or(0)
                )
            })
    }
}

fn date(s: &str) -> Option<u64> {
    let s = s.trim();
    let ts = jiff::fmt::rfc2822::parse(s)
        .map(|z| z.timestamp())
        .or_else(|_| s.parse::<jiff::Timestamp>())
        .ok()?;
    u64::try_from(ts.as_second()).ok()
}

fn bounded(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

fn push_capped(dst: &mut String, src: &str, max: usize) {
    let rem = max.saturating_sub(dst.len());
    if rem == 0 {
        return;
    }
    if src.len() <= rem {
        dst.push_str(src);
    } else {
        let mut end = rem;
        while !src.is_char_boundary(end) {
            end -= 1;
        }
        dst.push_str(&src[..end]);
    }
}

fn has_other_prefix(e: &BytesStart<'_>) -> bool {
    e.name().prefix().is_some_and(|p| {
        let p = p.as_ref();
        !p.eq_ignore_ascii_case("atom") && !p.eq_ignore_ascii_case("rss")
    })
}

fn local(e: &BytesStart<'_>) -> String {
    e.local_name().as_ref().to_ascii_lowercase()
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        a.key
            .local_name()
            .as_ref()
            .eq_ignore_ascii_case(name)
            .then(|| {
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()
                    .map(|v| v.trim().to_string())
            })
            .flatten()
    })
}

/// Read what an element's attributes say about the item it is in.
fn attributes(name: &str, e: &BytesStart<'_>, item: &mut ParsedItem) {
    match name {
        "enclosure" => {
            if let Some(url) = attr(e, "url").filter(|u| !u.is_empty()) {
                let t = attr(e, "type");
                let torrent = t
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("application/x-bittorrent"));
                // The first enclosure, unless a later one is the torrent.
                if item.enclosure.is_none() || torrent {
                    item.enclosure = Some((url, t));
                }
            }
            if item.size.is_none() {
                item.size = attr(e, "length")
                    .and_then(|l| l.parse().ok())
                    .filter(|&n| n > 0);
            }
        }
        "link" => {
            // Atom: `<link href="..." rel="..." type="..."/>`.
            if let Some(href) = attr(e, "href").filter(|u| !u.is_empty()) {
                let rel = attr(e, "rel");
                let t = attr(e, "type");
                let torrent = t
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("application/x-bittorrent"));
                if rel.as_deref() == Some("enclosure") || torrent {
                    if item.enclosure.is_none() || torrent {
                        item.enclosure = Some((bounded(href, MAX_FIELD), t));
                    }
                    if item.size.is_none() {
                        item.size = attr(e, "length")
                            .and_then(|l| l.parse().ok())
                            .filter(|&n| n > 0);
                    }
                } else if rel.is_none() || rel.as_deref() == Some("alternate") {
                    item.link.get_or_insert(bounded(href, MAX_FIELD));
                }
            }
        }
        "attr" => {
            // `torznab:attr` / `newznab:attr`.
            let (Some(n), Some(v)) = (attr(e, "name"), attr(e, "value")) else {
                return;
            };
            match n.to_ascii_lowercase().as_str() {
                "size" => item.size = item.size.or_else(|| v.parse().ok().filter(|&n| n > 0)),
                "magneturl" if !v.is_empty() => {
                    item.magnet.get_or_insert(bounded(v, MAX_FIELD));
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// An element's text, once it closed. Returns `None` if consumed, or
/// `Some(t)` if unused (for nested markup inside Atom text elements).
fn text(
    name: &str,
    prefixed: bool,
    parent: &str,
    grandparent: &str,
    t: String,
    item: &mut ParsedItem,
) -> Option<String> {
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return None;
    }
    let in_item = matches!(parent, "item" | "entry");
    match name {
        "title" if in_item && !prefixed => {
            item.title = Some(bounded(trimmed.to_string(), MAX_FIELD))
        }
        "link" if in_item && !prefixed => {
            item.link
                .get_or_insert(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "guid" | "id" if in_item && !prefixed => {
            item.id = Some(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "pubdate" | "published" if in_item && !prefixed => item.date = date(trimmed).or(item.date),
        "updated" if in_item && !prefixed => item.date = item.date.or_else(|| date(trimmed)),
        "date" if in_item => item.date = item.date.or_else(|| date(trimmed)),
        "description" | "summary" if in_item && !prefixed => {
            item.description = Some(bounded(trimmed.to_string(), MAX_DESCRIPTION))
        }
        "encoded" if in_item => {
            if item.description.is_none() {
                item.description = Some(bounded(trimmed.to_string(), MAX_DESCRIPTION));
            }
        }
        "content" if in_item && !prefixed => {
            if item.description.is_none() {
                item.description = Some(bounded(trimmed.to_string(), MAX_DESCRIPTION));
            }
        }
        "author" if in_item && !prefixed => {
            item.author
                .get_or_insert(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "creator" if in_item => {
            item.author
                .get_or_insert(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "name" if !prefixed && parent == "author" && matches!(grandparent, "item" | "entry") => {
            item.author
                .get_or_insert(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "magneturi" if in_item => {
            item.magnet
                .get_or_insert(bounded(trimmed.to_string(), MAX_FIELD));
        }
        "contentlength" if in_item => {
            item.size = item
                .size
                .or_else(|| trimmed.parse().ok().filter(|&n| n > 0))
        }
        _ => return Some(t),
    }
    None
}

/// Whether `name` is an element whose child markup (XHTML in Atom) carries
/// text that should bubble up into it.
fn takes_markup(name: &str) -> bool {
    matches!(
        name,
        "description" | "summary" | "content" | "encoded" | "title"
    )
}

/// Parse a feed document.
pub fn parse(bytes: &[u8]) -> Result<ParsedFeed, String> {
    let mut reader = Reader::from_reader(bytes);
    let mut feed = ParsedFeed::default();
    // The open elements: (local name, non-feed prefix, gathered text).
    let mut stack: Vec<(String, bool, String)> = Vec::new();
    let mut item: Option<ParsedItem> = None;
    let mut buf = Vec::new();
    let mut seen_root = false;
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("not a feed: {e}"))?;
        match event {
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    return Err("not a feed: XML nesting is too deep".into());
                }
                let name = local(&e);
                let prefixed = has_other_prefix(&e);
                if stack.is_empty() {
                    if !matches!(name.as_str(), "rss" | "feed" | "rdf") {
                        return Err(format!("not a feed: the document is <{name}>"));
                    }
                    seen_root = true;
                }
                if matches!(name.as_str(), "item" | "entry") && !prefixed {
                    item = Some(ParsedItem::default());
                } else if let Some(it) = item.as_mut()
                    && stack
                        .last()
                        .is_some_and(|(p, _, _)| matches!(p.as_str(), "item" | "entry"))
                {
                    attributes(&name, &e, it);
                }
                stack.push((name, prefixed, String::new()));
            }
            Event::Empty(e) => {
                if let Some(it) = item.as_mut()
                    && stack
                        .last()
                        .is_some_and(|(p, _, _)| matches!(p.as_str(), "item" | "entry"))
                {
                    attributes(&local(&e), &e, it);
                }
            }
            Event::Text(t) => {
                if let Some((_, _, s)) = stack.last_mut() {
                    push_capped(s, &t.into_inner(), MAX_DESCRIPTION + 64);
                }
            }
            Event::CData(c) => {
                if let Some((_, _, s)) = stack.last_mut() {
                    push_capped(s, &c.into_inner(), MAX_DESCRIPTION + 64);
                }
            }
            Event::GeneralRef(r) => {
                if let Some((_, _, s)) = stack.last_mut()
                    && s.len() < MAX_DESCRIPTION + 64
                {
                    match r.resolve_char_ref() {
                        Ok(Some(c)) => s.push(c),
                        _ => {
                            let name = r.into_inner();
                            match resolve_predefined_entity(&name) {
                                Some(v) => push_capped(s, v, MAX_DESCRIPTION + 64),
                                None => {
                                    s.push('&');
                                    push_capped(s, &name, MAX_DESCRIPTION + 64);
                                    if s.len() < MAX_DESCRIPTION + 64 {
                                        s.push(';');
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Event::End(_) => {
                let Some((name, prefixed, t)) = stack.pop() else {
                    continue;
                };
                let parent = stack.last().map_or("", |(n, _, _)| n.as_str());
                let grandparent = stack
                    .len()
                    .checked_sub(2)
                    .map_or("", |i| stack[i].0.as_str());
                if matches!(name.as_str(), "item" | "entry") && !prefixed {
                    if let Some(it) = item.take()
                        && (it.title.is_some() || it.torrent_url().is_some())
                        && feed.items.len() < MAX_ITEMS
                    {
                        feed.items.push(it);
                    }
                    continue;
                }
                if name == "title" && !prefixed && matches!(parent, "channel" | "feed") {
                    feed.title =
                        Some(bounded(t.trim().to_string(), MAX_FIELD)).filter(|t| !t.is_empty());
                    continue;
                }
                let unused = match item.as_mut() {
                    Some(it) => text(&name, prefixed, parent, grandparent, t, it),
                    None => Some(t),
                };
                // Markup inside a text element (XHTML in Atom): its text
                // belongs to the enclosing element, never bubbled into container
                // elements like `<item>` or `<rss>`.
                if let Some(t) = unused
                    && !t.is_empty()
                    && stack.iter().any(|(n, _, _)| takes_markup(n))
                    && let Some((_, _, s)) = stack.last_mut()
                {
                    push_capped(s, &t, MAX_DESCRIPTION + 64);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !seen_root {
        return Err("not a feed: the document is empty".into());
    }
    Ok(feed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rss_with_torznab() {
        let doc = br#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Indexer &amp; Co</title>
<item>
  <title>Show.S01E02.1080p.WEB</title>
  <guid isPermaLink="false">abc-123</guid>
  <link>https://indexer.example/details/123</link>
  <pubDate>Tue, 15 Sep 2026 10:30:00 +0000</pubDate>
  <description><![CDATA[<b>Nice</b> &amp; clean]]></description>
  <enclosure url="https://indexer.example/dl/123.torrent?passkey=x" length="734003200" type="application/x-bittorrent"/>
  <torznab:attr name="size" value="999"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"/>
</item>
<item><title>Only a magnet &#x2713;</title><link>magnet:?xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff</link></item>
<item><description>no title, no link: skipped</description></item>
</channel></rss>"#;
        let f = parse(doc).unwrap();
        assert_eq!(f.title.as_deref(), Some("Indexer & Co"));
        assert_eq!(f.items.len(), 2);
        let a = &f.items[0];
        assert_eq!(a.key(), "abc-123");
        assert_eq!(a.title.as_deref(), Some("Show.S01E02.1080p.WEB"));
        assert_eq!(a.date, Some(1_789_468_200));
        assert_eq!(a.description.as_deref(), Some("<b>Nice</b> &amp; clean"));
        assert_eq!(a.size, Some(734_003_200), "the enclosure's length first");
        assert_eq!(
            a.torrent_url().as_deref(),
            Some("https://indexer.example/dl/123.torrent?passkey=x")
        );
        let b = &f.items[1];
        assert_eq!(b.title.as_deref(), Some("Only a magnet \u{2713}"));
        assert!(b.torrent_url().unwrap().starts_with("magnet:"));
        assert_eq!(b.key(), b.link.clone().unwrap());
    }

    #[test]
    fn atom() {
        let doc = br#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Releases</title>
<entry><title>Distro 26.04</title><id>urn:uuid:1</id>
  <link rel="alternate" href="https://distro.example/news/1"/>
  <link rel="enclosure" type="application/x-bittorrent" href="https://distro.example/26.04.torrent"/>
  <updated>2026-04-20T12:00:00Z</updated>
  <author><name>Release Team</name></author>
  <content type="xhtml"><div>It is <em>out</em></div></content>
</entry></feed>"#;
        let f = parse(doc).unwrap();
        assert_eq!(f.title.as_deref(), Some("Releases"));
        let e = &f.items[0];
        assert_eq!(e.key(), "urn:uuid:1");
        assert_eq!(e.link.as_deref(), Some("https://distro.example/news/1"));
        assert_eq!(
            e.torrent_url().as_deref(),
            Some("https://distro.example/26.04.torrent")
        );
        assert_eq!(e.date, Some(1_776_686_400));
        assert_eq!(e.author.as_deref(), Some("Release Team"));
        assert_eq!(e.description.as_deref(), Some("It is out"));
    }

    #[test]
    fn not_feeds() {
        assert!(parse(b"<html><body>login</body></html>").is_err());
        assert!(parse(b"").is_err());
        // Cut short: what closed is kept.
        let f = parse(b"<rss><channel><title>t</title><item><title>x</title>").unwrap();
        assert_eq!(f.title.as_deref(), Some("t"));
        assert!(f.items.is_empty());
        // Deeply nested XML is refused rather than exploding memory or stack.
        let deep = format!(
            "<rss>{}{}</rss>",
            "<a>".repeat(MAX_DEPTH + 10),
            "</a>".repeat(MAX_DEPTH + 10)
        );
        assert!(parse(deep.as_bytes()).is_err());
    }

    #[test]
    fn prefixed_extensions_and_empty_attrs_do_not_clobber_fields() {
        let doc = br#"<rss xmlns:media="http://search.yahoo.com/mrss/"
                          xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
                          xmlns:torznab="http://torznab.com/schemas/2015/feed">
            <channel><title>Feed</title><item>
                <title>Real Title</title>
                <media:title>Thumbnail Title</media:title>
                <description>Real Desc</description>
                <itunes:summary>Podcast Summary</itunes:summary>
                <torznab:attr name="size" value="0"/>
                <torznab:attr name="magneturl" value=""/>
                <enclosure url="https://ex.test/file.torrent" type="application/x-bittorrent" length="42"/>
            </item></channel></rss>"#;
        let f = parse(doc).unwrap();
        let it = &f.items[0];
        assert_eq!(it.title.as_deref(), Some("Real Title"));
        assert_eq!(it.description.as_deref(), Some("Real Desc"));
        assert_eq!(it.magnet, None);
        assert_eq!(it.size, Some(42));

        let atom = br#"<feed xmlns="http://www.w3.org/2005/Atom"><entry>
            <title>Atom Item</title>
            <link rel="enclosure" href=""/>
            <link rel="enclosure" type="image/png" href="https://ex.test/cover.png"/>
            <link rel="enclosure" type="application/x-bittorrent" href="https://ex.test/a.torrent" length="123"/>
            <link rel="enclosure" type="image/jpeg" href="https://ex.test/thumb.jpg"/>
        </entry></feed>"#;
        let f = parse(atom).unwrap();
        let it = &f.items[0];
        assert_eq!(
            it.torrent_url().as_deref(),
            Some("https://ex.test/a.torrent")
        );
        assert_eq!(it.size, Some(123));
    }
}

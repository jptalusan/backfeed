//! RSS 2.0 and OPML writers. The whole article goes in `content:encoded`.
//!
//! No item carries comments, comment counts, points or discussion links.

use crate::store::{FeedItem, Source};
use chrono::SecondsFormat;
use rss::extension::ExtensionMap;
use rss::{ChannelBuilder, EnclosureBuilder, GuidBuilder, ItemBuilder};
use std::collections::BTreeMap;

/// `backfeed:{source_id}:e{epoch}:{article_id}`, or `:hn{external_id}` when the
/// discoverer supplied one. Never reused, so a reset looks new to the reader.
pub fn guid(source_id: i64, item: &FeedItem) -> String {
    match &item.external_id {
        Some(ext) => format!("backfeed:{source_id}:e{}:hn{ext}", item.guid_epoch),
        None => format!(
            "backfeed:{source_id}:e{}:{}",
            item.guid_epoch, item.article_id
        ),
    }
}

fn domain(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_string())
        })
        .unwrap_or_default()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The one-line header, the article body, then the read-on link.
fn body_html(item: &FeedItem) -> String {
    let site = domain(&item.url);
    let mut header = vec![escape(&site)];
    if let Some(p) = item.published_at {
        header.push(format!("Originally published {}", p.format("%-d %b %Y")));
    }
    if let Some(s) = &item.series {
        header.push(escape(s));
    }
    let header = format!(
        r#"<p style="font-size:0.9em;opacity:0.7">{}</p>"#,
        header.join(" &middot; ")
    );
    let read_on = format!(
        r#"<p><a href="{}">Read on {}</a></p>"#,
        escape(&item.url),
        escape(&site)
    );

    if item.status == "link_only" {
        return format!(
            r#"{header}<p><strong>PDF</strong></p><p><a href="{}">Open the PDF on {}</a></p>"#,
            escape(&item.url),
            escape(&site)
        );
    }
    let article = item.content_html.clone().unwrap_or_default();
    format!("{header}{article}{read_on}")
}

fn title_with_series(item: &FeedItem) -> String {
    match &item.series {
        Some(s) if !s.is_empty() => format!("[{s}] {}", item.title),
        _ => item.title.clone(),
    }
}

/// Builds the RSS document for one source.
pub fn render(source: &Source, items: &[FeedItem]) -> String {
    let rss_items: Vec<rss::Item> = items
        .iter()
        .map(|item| {
            let mut extensions = ExtensionMap::default();
            let mut content = BTreeMap::new();
            content.insert(
                "encoded".to_string(),
                vec![rss::extension::Extension {
                    name: "content:encoded".to_string(),
                    value: Some(body_html(item)),
                    attrs: BTreeMap::new(),
                    children: BTreeMap::new(),
                }],
            );
            extensions.insert("content".to_string(), content);

            let mut builder = ItemBuilder::default();
            builder
                .title(Some(title_with_series(item)))
                .link(Some(item.url.clone()))
                .description(item.summary.clone())
                .guid(Some(
                    GuidBuilder::default()
                        .value(guid(source.id, item))
                        .permalink(false)
                        .build(),
                ))
                .pub_date(Some(item.released_at.to_rfc2822()))
                .extensions(extensions);
            if let Some(series) = &item.series {
                builder.categories(vec![rss::Category {
                    name: series.clone(),
                    domain: None,
                }]);
            }
            if let Some(image) = &item.image_url {
                builder.enclosure(Some(
                    EnclosureBuilder::default()
                        .url(image.clone())
                        .mime_type("image/jpeg".to_string())
                        .length("0".to_string())
                        .build(),
                ));
            }
            builder.build()
        })
        .collect();

    let mut namespaces = BTreeMap::new();
    namespaces.insert(
        "content".to_string(),
        "http://purl.org/rss/1.0/modules/content/".to_string(),
    );

    let channel = ChannelBuilder::default()
        .title(source.name.clone())
        .link(source.url.to_string())
        .description(format!("Full-text replay of {}", source.url))
        .generator(Some("Backfeed".to_string()))
        .last_build_date(items.first().map(|i| i.released_at.to_rfc2822()))
        .namespaces(namespaces)
        .items(rss_items)
        .build();

    channel.to_string()
}

/// A weak ETag over the newest release, so an unchanged feed answers 304.
pub fn etag(source: &Source, items: &[FeedItem]) -> String {
    let newest = items
        .first()
        .map(|i| i.released_at.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| "empty".into());
    format!(
        "W/\"{}-{}-{}-{}\"",
        source.id,
        source.guid_epoch,
        items.len(),
        newest
    )
}

/// Every feed as OPML, for a one-step FreshRSS import.
pub fn opml(base_url: &str, sources: &[Source]) -> String {
    let base = base_url.trim_end_matches('/');
    let outlines: String = sources
        .iter()
        .map(|s| {
            format!(
                r#"    <outline type="rss" text="{name}" title="{name}" xmlUrl="{base}/feeds/{slug}.xml" htmlUrl="{html}"/>"#,
                name = escape(&s.name),
                slug = escape(&s.slug),
                html = escape(s.url.as_str()),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <head><title>Backfeed</title></head>
  <body>
{outlines}
  </body>
</opml>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn item(status: &str) -> FeedItem {
        FeedItem {
            article_id: 42,
            external_id: None,
            guid_epoch: 1,
            title: "The Griffin".into(),
            url: "https://magic.wizards.com/en/news/magic-story/the-griffin".into(),
            series: Some("Alara".into()),
            summary: Some("A summary.".into()),
            content_html: Some("<p>Body.</p>".into()),
            image_url: None,
            published_at: Some(
                DateTime::parse_from_rfc3339("2019-03-14T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            ),
            released_at: DateTime::parse_from_rfc3339("2026-06-10T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            status: status.into(),
        }
    }

    #[test]
    fn guid_never_collides_across_epochs() {
        let a = guid(1, &item("released"));
        let mut other = item("released");
        other.guid_epoch = 2;
        assert_ne!(a, guid(1, &other));
        assert_eq!(a, "backfeed:1:e1:42");
    }

    #[test]
    fn body_carries_the_header_and_the_read_on_link() {
        let html = body_html(&item("released"));
        assert!(html.contains("magic.wizards.com"));
        assert!(html.contains("Originally published 14 Mar 2019"));
        assert!(html.contains("<p>Body.</p>"));
        assert!(html.contains("Read on magic.wizards.com"));
    }

    #[test]
    fn a_link_only_item_shows_a_pdf_badge_and_no_body() {
        let html = body_html(&item("link_only"));
        assert!(html.contains("<strong>PDF</strong>"));
        assert!(!html.contains("<p>Body.</p>"));
    }
}

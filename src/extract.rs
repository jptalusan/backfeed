//! Turns a fetched page into a clean article.
//!
//! The body comes from `content_selector` when the source sets one. Otherwise
//! the densest block of text on the page wins, which stands in for a
//! Readability port behind the same `Extractor` trait.

use crate::core::{Extracted, Extractor, FetchedPage, SelectorOverrides, DEFAULT_REMOVE_SELECTORS};
use crate::dates;
use anyhow::Result;
use chrono::{DateTime, Utc};
use dom_smoothie::dom_query;
use scraper::{ElementRef, Html, Selector};
use url::Url;

pub struct HtmlExtractor;

/// A body shorter than this means extraction failed.
pub const MIN_BODY_CHARS: usize = 200;

fn sel(s: &str) -> Option<Selector> {
    Selector::parse(s).ok()
}

fn meta_content(doc: &Html, attr: &str, value: &str) -> Option<String> {
    let s = sel(&format!(r#"meta[{attr}="{value}"]"#))?;
    doc.select(&s)
        .next()
        .and_then(|e| e.attr("content"))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn text_of(e: ElementRef<'_>) -> String {
    let raw: String = e.text().collect::<Vec<_>>().join(" ");
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_text(doc: &Html, selector: &str) -> Option<String> {
    let s = sel(selector)?;
    doc.select(&s)
        .next()
        .map(text_of)
        .filter(|t| !t.trim().is_empty())
}

impl HtmlExtractor {
    fn title(&self, doc: &Html, overrides: &SelectorOverrides) -> Option<String> {
        if let Some(sl) = &overrides.title_selector {
            if let Some(t) = first_text(doc, sl) {
                return Some(t);
            }
        }
        meta_content(doc, "property", "og:title")
            .or_else(|| first_text(doc, "h1"))
            .or_else(|| first_text(doc, "title"))
    }
}

/// Pulls a publish date out of meta tags, JSON-LD or a `<time>` element.
fn published_at(doc: &Html, overrides: &SelectorOverrides) -> Option<DateTime<Utc>> {
    if let Some(sl) = &overrides.date_selector {
        if let Some(s) = sel(sl) {
            if let Some(e) = doc.select(&s).next() {
                let raw = e
                    .attr("datetime")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| text_of(e));
                if let Some(d) = dates::parse(&raw) {
                    return Some(d);
                }
            }
        }
    }
    for (attr, value) in [
        ("property", "article:published_time"),
        ("name", "article:published_time"),
        ("property", "og:article:published_time"),
        ("name", "date"),
        ("name", "pubdate"),
        ("itemprop", "datePublished"),
    ] {
        if let Some(raw) = meta_content(doc, attr, value) {
            if let Some(d) = dates::parse(&raw) {
                return Some(d);
            }
        }
    }
    if let Some(d) = jsonld_date(doc) {
        return Some(d);
    }
    let s = sel("time")?;
    doc.select(&s).find_map(|e| {
        e.attr("datetime")
            .and_then(dates::parse)
            .or_else(|| dates::parse(&text_of(e)))
    })
}

/// Walks every JSON-LD block looking for a `datePublished`.
fn jsonld_date(doc: &Html) -> Option<DateTime<Utc>> {
    let s = sel(r#"script[type="application/ld+json"]"#)?;
    for node in doc.select(&s) {
        let raw: String = node.text().collect();
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if let Some(d) = find_key(&json, "datePublished").and_then(dates::parse) {
            return Some(d);
        }
    }
    None
}

fn find_key<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    match v {
        serde_json::Value::Object(map) => {
            if let Some(s) = map.get(key).and_then(|v| v.as_str()) {
                return Some(s);
            }
            map.values().find_map(|v| find_key(v, key))
        }
        serde_json::Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
}

/// True when the page says its main entity is a video.
fn declares_video(doc: &Html) -> bool {
    if let Some(t) = meta_content(doc, "property", "og:type") {
        if t.starts_with("video") {
            return true;
        }
    }
    if let Some(s) = sel(r#"script[type="application/ld+json"]"#) {
        for node in doc.select(&s) {
            let raw: String = node.text().collect();
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                if find_key(&json, "@type") == Some("VideoObject") {
                    return true;
                }
            }
        }
    }
    false
}

/// True when the page embeds a player, which matters for thin pages.
fn has_media_player(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    [
        "<video",
        "<audio",
        "youtube.com/embed",
        "player.vimeo.com",
        "w.soundcloud.com",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Runs the Readability port over the page and returns its article HTML, its
/// byline and its publish date.
fn readability(html: &str, url: &Url) -> Result<ReadableArticle> {
    let cfg = dom_smoothie::Config {
        // Keep the classes the site uses, so the body still styles sensibly.
        keep_classes: true,
        ..Default::default()
    };
    let mut reader = dom_smoothie::Readability::new(html, Some(url.as_str()), Some(cfg))
        .map_err(|e| anyhow::anyhow!("readability could not load the page: {e}"))?;
    let article = reader
        .parse()
        .map_err(|e| anyhow::anyhow!("readability found no article: {e}"))?;
    Ok(ReadableArticle {
        html: article.content.to_string(),
        byline: article.byline,
        published_at: article.published_time.as_deref().and_then(dates::parse),
        image: article.image,
    })
}

struct ReadableArticle {
    html: String,
    byline: Option<String>,
    published_at: Option<DateTime<Utc>>,
    image: Option<String>,
}

/// Removes the junk selectors from the whole page. This runs before the article
/// is picked out, since a Readability pass unwraps a comment container and
/// folds its text into the article.
fn strip_junk(html: &str, extra: &[String]) -> String {
    let mut selectors: Vec<&str> = DEFAULT_REMOVE_SELECTORS.to_vec();
    selectors.extend(extra.iter().map(|s| s.as_str()));

    // A selector the matcher rejects is reported once and left out, so one bad
    // override never silently drops the rest of the list.
    let usable: Vec<&str> = selectors
        .into_iter()
        .filter(|s| match dom_query::Matcher::new(s) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!("remove selector `{s}` is not valid CSS ({e:?}), skipping it");
                false
            }
        })
        .collect();

    let doc = dom_query::Document::from(html);
    if let Some(hits) = doc.try_select(&usable.join(", ")) {
        hits.remove();
    }
    doc.html().to_string()
}

/// Resolves lazy images and makes links and image sources absolute. It runs on
/// a real DOM, so nothing depends on matching serialized HTML back to its text.
fn absolutize(html: &str, base: &Url) -> String {
    let doc = dom_query::Document::from(html);

    if let Some(images) = doc.try_select("img") {
        for img in images.iter() {
            let src = img
                .attr("src")
                .map(|v| v.to_string())
                .filter(|v| !v.trim().is_empty() && !v.starts_with("data:"))
                .or_else(|| img.attr("data-src").map(|v| v.to_string()))
                .or_else(|| {
                    img.attr("srcset").and_then(|v| {
                        v.split(',')
                            .next()
                            .and_then(|first| first.split_whitespace().next())
                            .map(|s| s.to_string())
                    })
                });
            img.remove_attrs(&["srcset", "data-src", "loading", "sizes"]);
            match src.and_then(|s| base.join(s.trim()).ok()) {
                Some(abs) => img.set_attr("src", abs.as_str()),
                None => img.remove(),
            }
        }
    }

    if let Some(links) = doc.try_select("a[href]") {
        for a in links.iter() {
            let Some(href) = a.attr("href") else { continue };
            if href.starts_with("http") || href.starts_with("mailto:") {
                continue;
            }
            if let Ok(abs) = base.join(href.trim()) {
                a.set_attr("href", abs.as_str());
            }
        }
    }

    doc.select("body").inner_html().to_string()
}

fn sanitize(html: &str) -> String {
    ammonia::Builder::default()
        .add_generic_attributes(["class"])
        .clean(html)
        .to_string()
}

fn plain_text(html: &str) -> String {
    let doc = Html::parse_fragment(html);
    text_of(doc.root_element())
}

impl Extractor for HtmlExtractor {
    fn extract(&self, page: &FetchedPage, overrides: &SelectorOverrides) -> Result<Extracted> {
        let doc = Html::parse_document(&page.body);
        let base = page.final_url.clone();

        // Junk comes off the whole page first, then the article is picked out.
        let cleaned = strip_junk(&page.body, &overrides.remove_selectors);
        let (raw_body, readable) = match &overrides.content_selector {
            Some(s) => {
                let cleaned_doc = Html::parse_document(&cleaned);
                (
                    sel(s)
                        .and_then(|parsed| cleaned_doc.select(&parsed).next())
                        .map(|e| e.html())
                        .ok_or_else(|| anyhow::anyhow!("content_selector `{s}` matched nothing"))?,
                    None,
                )
            }
            None => {
                let r = readability(&cleaned, &base)?;
                (r.html.clone(), Some(r))
            }
        };

        let content_html = sanitize(&absolutize(&raw_body, &base));
        let text = plain_text(&content_html);

        anyhow::ensure!(
            text.len() >= MIN_BODY_CHARS,
            "extracted body is {} characters, under the {MIN_BODY_CHARS} minimum",
            text.len()
        );

        let summary: String = {
            let mut s: String = text.chars().take(300).collect();
            if text.chars().count() > 300 {
                s.push('\u{2026}');
            }
            s
        };

        let series = overrides
            .series_selector
            .as_deref()
            .and_then(|s| first_text(&doc, s));

        let image_url = meta_content(&doc, "property", "og:image")
            .or_else(|| readable.as_ref().and_then(|r| r.image.clone()))
            .and_then(|v| base.join(&v).ok())
            .map(|u| u.to_string());

        Ok(Extracted {
            title: self.title(&doc, overrides),
            author: meta_content(&doc, "name", "author")
                .or_else(|| readable.as_ref().and_then(|r| r.byline.clone())),
            series,
            published_at: published_at(&doc, overrides)
                .or_else(|| readable.as_ref().and_then(|r| r.published_at)),
            word_count: text.split_whitespace().count(),
            text,
            summary,
            image_url,
            declares_video: declares_video(&doc),
            has_media_player: has_media_player(&page.body),
            content_html,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> FetchedPage {
        let url = Url::parse("https://example.com/news/story").unwrap();
        FetchedPage {
            url: url.clone(),
            final_url: url,
            status: 200,
            content_type: Some("text/html".into()),
            body: body.to_string(),
        }
    }

    const PROSE: &str = "The griffin circled the tower three times before it landed. \
Ajani watched from the courtyard below, counting the beats between each pass. \
Nothing about the bird was ordinary, and nothing about the morning had been either. \
He had come to Alara expecting a war and found instead a long and patient silence.";

    #[test]
    fn extracts_the_body_and_drops_comments() {
        let html = format!(
            r#"<html><head><meta property="og:title" content="The Griffin">
            <meta property="article:published_time" content="2019-03-14T09:30:00Z"></head>
            <body><nav>menu</nav><article><p>{PROSE}</p>
            <div class="comments"><p>first! this is a comment body that is long enough to matter</p></div>
            </article></body></html>"#
        );
        let x = HtmlExtractor
            .extract(&page(&html), &SelectorOverrides::default())
            .unwrap();
        assert_eq!(x.title.as_deref(), Some("The Griffin"));
        assert!(x.text.contains("griffin circled"));
        assert!(!x.text.contains("first!"), "comments survived: {}", x.text);
        assert_eq!(
            x.published_at.map(|d| d.to_rfc3339()),
            Some("2019-03-14T09:30:00+00:00".to_string())
        );
    }

    #[test]
    fn a_thin_page_fails_rather_than_publishing_nothing() {
        let html = "<html><body><article><p>Too short.</p></article></body></html>";
        assert!(HtmlExtractor
            .extract(&page(html), &SelectorOverrides::default())
            .is_err());
    }
}

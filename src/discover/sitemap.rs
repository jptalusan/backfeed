//! Reads robots.txt and /sitemap.xml, follows sitemap indexes, and keeps URLs
//! under the source's path prefix. `<lastmod>` is the fallback date.

use crate::core::{Candidate, CandidateHints, Discoverer, DiscoveryKind, SourceCtx};
use crate::dates;
use crate::fetch::Fetcher;
use crate::urls;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashSet;
use url::Url;

/// How many sitemap documents one crawl will read.
const MAX_SITEMAP_DOCS: usize = 50;

pub struct SitemapDiscoverer {
    fetcher: Fetcher,
}

impl SitemapDiscoverer {
    pub fn new(fetcher: Fetcher) -> Self {
        Self { fetcher }
    }
}

/// One `<url>` or `<sitemap>` entry.
#[derive(Debug)]
struct Entry {
    loc: String,
    lastmod: Option<DateTime<Utc>>,
    is_index: bool,
}

/// Pulls `<loc>` and `<lastmod>` pairs out of a sitemap or a sitemap index.
fn parse_sitemap(xml: &str) -> Vec<Entry> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut entries = Vec::new();
    let mut in_sitemap_index = false;
    let mut loc: Option<String> = None;
    let mut lastmod: Option<String> = None;
    let mut current: Option<&'static str> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "sitemapindex" => in_sitemap_index = true,
                "loc" => current = Some("loc"),
                "lastmod" => current = Some("lastmod"),
                _ => current = None,
            },
            Ok(Event::Text(t)) => {
                let value = t.xml10_content().trim().to_string();
                match current {
                    Some("loc") => loc = Some(value),
                    Some("lastmod") => lastmod = Some(value),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name().as_ref().to_string();
                current = None;
                if name == "url" || name == "sitemap" {
                    if let Some(l) = loc.take() {
                        entries.push(Entry {
                            loc: l,
                            lastmod: lastmod.take().as_deref().and_then(dates::parse),
                            is_index: name == "sitemap" || in_sitemap_index,
                        });
                    }
                    lastmod = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    entries
}

/// Sitemap URLs advertised by robots.txt, plus the conventional location.
async fn sitemap_roots(fetcher: &Fetcher, url: &Url) -> Vec<Url> {
    let mut roots = Vec::new();
    if let Ok(robots_url) = url.join("/robots.txt") {
        if let Ok(page) = fetcher.get_text(&robots_url, None, |_| Ok(())).await {
            for line in page.body.lines() {
                if let Some(rest) = line.trim().strip_prefix("Sitemap:") {
                    if let Ok(u) = Url::parse(rest.trim()) {
                        roots.push(u);
                    }
                }
            }
        }
    }
    if let Ok(u) = url.join("/sitemap.xml") {
        if !roots.contains(&u) {
            roots.push(u);
        }
    }
    roots
}

/// True when the site offers a sitemap with at least one entry.
pub async fn has_sitemap(fetcher: &Fetcher, url: &Url) -> bool {
    for root in sitemap_roots(fetcher, url).await {
        if let Ok(page) = fetcher.get_text(&root, None, |_| Ok(())).await {
            if !parse_sitemap(&page.body).is_empty() {
                return true;
            }
        }
    }
    false
}

#[async_trait]
impl Discoverer for SitemapDiscoverer {
    fn kind(&self) -> DiscoveryKind {
        DiscoveryKind::Sitemap
    }

    async fn discover(
        &self,
        ctx: &SourceCtx,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<Candidate>> {
        let prefix = ctx
            .discovery
            .path_prefix
            .clone()
            .unwrap_or_else(|| ctx.url.path().to_string());
        let interval = ctx
            .discovery
            .rate_limit_ms
            .map(std::time::Duration::from_millis);

        let mut queue: Vec<Url> = sitemap_roots(&self.fetcher, &ctx.url).await;
        let mut seen_docs: HashSet<String> = HashSet::new();
        // The section index is in the sitemap too, and it is not an article.
        let mut seen_urls: HashSet<String> = HashSet::from([urls::normalize(&ctx.url)]);
        let mut out: Vec<Candidate> = Vec::new();
        let mut docs_read = 0usize;

        while let Some(doc_url) = queue.pop() {
            if docs_read >= MAX_SITEMAP_DOCS || out.len() >= ctx.discovery.max_articles {
                break;
            }
            if !seen_docs.insert(doc_url.to_string()) {
                continue;
            }
            let page = match self.fetcher.get_text(&doc_url, interval, |_| Ok(())).await {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(source = %ctx.slug, url = %doc_url, "sitemap fetch failed: {e}");
                    continue;
                }
            };
            docs_read += 1;

            for entry in parse_sitemap(&page.body) {
                let Ok(u) = Url::parse(&entry.loc) else {
                    continue;
                };
                if entry.is_index {
                    queue.push(u);
                    continue;
                }
                if !urls::under_prefix(&u, &prefix) {
                    continue;
                }
                if let (Some(since), Some(lastmod)) = (since, entry.lastmod) {
                    if lastmod <= since {
                        continue;
                    }
                }
                if !seen_urls.insert(urls::normalize(&u)) {
                    continue;
                }
                out.push(Candidate {
                    url: u,
                    external_id: None,
                    title: None,
                    published_at: entry.lastmod,
                    hints: CandidateHints::default(),
                });
                if out.len() >= ctx.discovery.max_articles {
                    tracing::warn!(source = %ctx.slug, cap = ctx.discovery.max_articles, "max_articles cap hit");
                    break;
                }
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_urls_and_lastmod() {
        let xml = r#"<?xml version="1.0"?>
        <urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
          <url><loc>https://example.com/news/a</loc><lastmod>2019-03-14</lastmod></url>
          <url><loc>https://example.com/news/b</loc></url>
        </urlset>"#;
        let entries = parse_sitemap(xml);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].loc, "https://example.com/news/a");
        assert!(entries[0].lastmod.is_some());
        assert!(entries[1].lastmod.is_none());
        assert!(!entries[0].is_index);
    }

    #[test]
    fn marks_index_entries() {
        let xml = r#"<sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
          <sitemap><loc>https://example.com/sitemap-1.xml</loc></sitemap>
        </sitemapindex>"#;
        let entries = parse_sitemap(xml);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_index);
    }
}

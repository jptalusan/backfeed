//! Walks a listing page, collects article links, and follows the next-page
//! link or a `?page={n}` pattern until no new links appear.

use crate::core::{Candidate, CandidateHints, Discoverer, DiscoveryKind, SourceCtx};
use crate::fetch::Fetcher;
use crate::urls;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scraper::{Html, Selector};
use std::collections::HashSet;
use std::time::Duration;
use url::Url;

pub struct ListingDiscoverer {
    fetcher: Fetcher,
}

impl ListingDiscoverer {
    pub fn new(fetcher: Fetcher) -> Self {
        Self { fetcher }
    }
}

/// Collects `(url, link text)` pairs matching `selector`, resolved against `base`.
fn links(html: &str, base: &Url, selector: &str) -> Vec<(Url, Option<String>)> {
    let Ok(parsed) = Selector::parse(selector) else {
        return Vec::new();
    };
    let doc = Html::parse_document(html);
    doc.select(&parsed)
        .filter_map(|e| {
            let href = e.attr("href")?;
            let url = base.join(href.trim()).ok()?;
            let text = e.text().collect::<Vec<_>>().join(" ");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            Some((url, Some(text).filter(|t| !t.is_empty())))
        })
        .collect()
}

/// Builds the next page URL from `next_selector`, else from `page_param`.
fn next_page(html: &str, base: &Url, ctx: &SourceCtx, page_number: usize) -> Option<Url> {
    if let Some(sl) = &ctx.selectors.next_selector {
        return links(html, base, sl).into_iter().next().map(|(u, _)| u);
    }
    let param = ctx.discovery.page_param.as_deref()?;
    let mut u = ctx.url.clone();
    u.query_pairs_mut()
        .clear()
        .append_pair(param, &(page_number + 1).to_string());
    Some(u)
}

#[async_trait]
impl Discoverer for ListingDiscoverer {
    fn kind(&self) -> DiscoveryKind {
        DiscoveryKind::Listing
    }

    async fn discover(
        &self,
        ctx: &SourceCtx,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<Candidate>> {
        // A re-check reads page 1 only.
        let max_pages = if since.is_some() {
            1
        } else {
            ctx.discovery.max_pages
        };
        let prefix = ctx
            .discovery
            .path_prefix
            .clone()
            .unwrap_or_else(|| ctx.url.path().to_string());
        let link_selector = ctx
            .selectors
            .link_selector
            .clone()
            .unwrap_or_else(|| "a[href]".to_string());
        let interval = ctx.discovery.rate_limit_ms.map(Duration::from_millis);

        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<Candidate> = Vec::new();
        let mut page_url = ctx.url.clone();
        let mut visited_pages: HashSet<String> = HashSet::new();

        for page_number in 1..=max_pages {
            if !visited_pages.insert(page_url.to_string()) {
                break;
            }
            let page = match self.fetcher.get_text(&page_url, interval, |_| Ok(())).await {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(source = %ctx.slug, url = %page_url, "listing fetch failed: {e}");
                    break;
                }
            };

            let found = links(&page.body, &page.final_url, &link_selector);
            let before = out.len();
            for (u, text) in found {
                if u.scheme() != "http" && u.scheme() != "https" {
                    continue;
                }
                if u.host_str() != ctx.url.host_str() || !urls::under_prefix(&u, &prefix) {
                    continue;
                }
                if urls::normalize(&u) == urls::normalize(&ctx.url) {
                    continue;
                }
                if !seen.insert(urls::normalize(&u)) {
                    continue;
                }
                out.push(Candidate {
                    url: u,
                    external_id: None,
                    title: text,
                    published_at: None,
                    hints: CandidateHints::default(),
                });
                if out.len() >= ctx.discovery.max_articles {
                    tracing::warn!(source = %ctx.slug, cap = ctx.discovery.max_articles, "max_articles cap hit");
                    return Ok(out);
                }
            }
            if out.len() == before {
                break;
            }

            match next_page(&page.body, &page.final_url, ctx, page_number) {
                Some(u) => page_url = u,
                None => break,
            }
        }

        if out.len() >= ctx.discovery.max_articles {
            tracing::warn!(source = %ctx.slug, "max_articles cap hit");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_links_with_their_text() {
        let html = r#"<ul>
          <li><a class="story" href="/news/a">Story A</a></li>
          <li><a class="story" href="https://example.com/news/b">Story B</a></li>
          <li><a class="other" href="/about">About</a></li>
        </ul>"#;
        let base = Url::parse("https://example.com/news").unwrap();
        let found = links(html, &base, "a.story");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0.as_str(), "https://example.com/news/a");
        assert_eq!(found[0].1.as_deref(), Some("Story A"));
    }
}

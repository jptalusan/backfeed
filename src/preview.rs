//! A dry run of the pipeline for one URL. Nothing is written to the database.
//!
//! The preview answers the three questions the add-source form asks: which
//! strategy was found, which items it would pick up, and what one of those
//! items looks like once extracted.

use crate::core::*;
use crate::discover::{self, Registry};
use crate::extract::HtmlExtractor;
use crate::fetch::Fetcher;
use crate::filter::{content_type_stop, StandardFilters};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::time::Duration;
use url::Url;

/// Items the preview lists. The form shows what the backfill lane releases
/// first, so the oldest come first here too.
pub const PREVIEW_ITEMS: usize = 10;

#[derive(Debug, Serialize)]
pub struct PreviewCandidate {
    pub url: String,
    pub title: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    /// `keep`, `drop` or `link_only`, from the pre-fetch filters.
    pub verdict: String,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PreviewArticle {
    pub url: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub word_count: usize,
    pub content_html: String,
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub detected_kind: String,
    /// How many items discovery found, before the preview trimmed the list.
    pub found: usize,
    pub capped: bool,
    pub candidates: Vec<PreviewCandidate>,
    pub article: Option<PreviewArticle>,
    /// Why no article was rendered, when none was.
    pub article_error: Option<String>,
}

/// What the caller asks a preview about.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PreviewRequest {
    pub url: String,
    #[serde(default)]
    pub discovery_kind: Option<String>,
    #[serde(default)]
    pub discovery: DiscoveryCfg,
    #[serde(default)]
    pub selectors: SelectorOverrides,
    #[serde(default)]
    pub filters: FilterCfg,
}

/// Runs discovery, the pre-fetch filters, and one extraction. Saves nothing.
pub async fn run(fetcher: &Fetcher, registry: &Registry, req: &PreviewRequest) -> Result<Preview> {
    let url =
        Url::parse(req.url.trim()).with_context(|| format!("`{}` is not a URL", req.url.trim()))?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "a source URL is http or https, not `{}`",
        url.scheme()
    );

    let kind = match &req.discovery_kind {
        Some(k) if !k.is_empty() && k != "auto" => DiscoveryKind::parse(k)?,
        _ => discover::detect(fetcher, &url).await,
    };

    // A preview stops early, so pasting a 500 page archive stays quick.
    let mut discovery = req.discovery.clone();
    discovery.max_articles = discovery.max_articles.min(PREVIEW_ITEMS);
    discovery.max_pages = discovery.max_pages.min(2);

    let ctx = SourceCtx {
        id: 0,
        slug: "preview".into(),
        url: url.clone(),
        discovery,
        selectors: req.selectors.clone(),
    };

    let mut candidates = registry.get(kind)?.discover(&ctx, None).await?;
    let found = candidates.len();
    candidates.sort_by_key(|c| c.published_at);
    let capped = found >= PREVIEW_ITEMS;
    candidates.truncate(PREVIEW_ITEMS);

    let mut listed = Vec::with_capacity(candidates.len());
    let mut first_keeper: Option<Candidate> = None;
    for c in &candidates {
        let (verdict, reason) = match StandardFilters.pre_fetch(c, &req.filters) {
            Verdict::Keep => {
                if first_keeper.is_none() {
                    first_keeper = Some(c.clone());
                }
                ("keep", None)
            }
            Verdict::Drop(why) => ("drop", Some(why)),
            Verdict::LinkOnly(why) => ("link_only", Some(why)),
        };
        listed.push(PreviewCandidate {
            url: c.url.to_string(),
            title: c.title.clone(),
            published_at: c.published_at,
            verdict: verdict.into(),
            reason,
        });
    }

    let (article, article_error) = match first_keeper {
        None => (None, Some("no item passed the filters".into())),
        Some(c) => match extract_one(fetcher, req, &c).await {
            Ok(a) => (Some(a), None),
            Err(e) => (None, Some(e.to_string())),
        },
    };

    Ok(Preview {
        detected_kind: kind.to_string(),
        found,
        capped,
        candidates: listed,
        article,
        article_error,
    })
}

/// Fetches and extracts one candidate, applying the post-fetch filters so the
/// preview shows the same verdict a real run would reach.
async fn extract_one(
    fetcher: &Fetcher,
    req: &PreviewRequest,
    c: &Candidate,
) -> Result<PreviewArticle> {
    if req.discovery.obey_robots && !fetcher.robots_allows(&c.url).await {
        anyhow::bail!("robots.txt disallows this page, so a real crawl would skip it");
    }
    let interval = req.discovery.rate_limit_ms.map(Duration::from_millis);
    let page = fetcher
        .get_text(&c.url, interval, |head| {
            match content_type_stop(head.content_type.as_deref()) {
                Some(reason) => Err(reason),
                None => Ok(()),
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let extracted = HtmlExtractor.extract(&page, &req.selectors)?;
    match StandardFilters.post_fetch(c, &page, &extracted, &req.filters) {
        Verdict::Drop(why) => anyhow::bail!("the filters would drop this item: {why}"),
        Verdict::LinkOnly(why) => anyhow::bail!("this item is published as a link only: {why}"),
        Verdict::Keep => {}
    }

    Ok(PreviewArticle {
        url: c.url.to_string(),
        title: extracted.title.clone(),
        author: extracted.author.clone(),
        published_at: extracted.published_at.or(c.published_at),
        word_count: extracted.word_count,
        content_html: extracted.content_html,
    })
}

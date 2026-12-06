//! The job runner. Jobs live in SQLite, so a restart resumes where it stopped.
//!
//! Three kinds: `discover` crawls a source, `fetch` turns one article into
//! clean HTML, `poll` re-checks a source for new articles.

use crate::core::*;
use crate::discover::Registry;
use crate::extract::HtmlExtractor;
use crate::fetch::{FetchError, Fetcher};
use crate::filter::{content_type_stop, StandardFilters};
use crate::store::{Source, Store};
use anyhow::Result;
use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration as StdDuration;
use tokio::sync::Semaphore;

/// Renders bytes as lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Backoff per attempt, in minutes. A fifth failure gives up.
const BACKOFF_MINUTES: &[i64] = &[1, 5, 30, 120];

pub struct Worker {
    pub store: Store,
    pub fetcher: Fetcher,
    pub registry: Arc<Registry>,
    pub max_parallel: usize,
}

impl Worker {
    /// Takes runnable jobs and runs up to `max_parallel` at a time.
    pub async fn run_once(&self) -> Result<usize> {
        let jobs = self.store.claim_jobs(self.max_parallel as i64 * 4).await?;
        if jobs.is_empty() {
            return Ok(0);
        }
        let permits = Arc::new(Semaphore::new(self.max_parallel));
        let mut handles = Vec::new();
        let count = jobs.len();

        for job in jobs {
            let permits = permits.clone();
            let store = self.store.clone();
            let fetcher = self.fetcher.clone();
            let registry = self.registry.clone();
            handles.push(tokio::spawn(async move {
                let _permit = permits.acquire().await;
                let outcome = run_job(&store, &fetcher, &registry, &job).await;
                match outcome {
                    Ok(()) => {
                        let _ = store.finish_job(job.id).await;
                        let _ = store.clear_failures(job.source_id).await;
                    }
                    Err(e) => {
                        let message = e.to_string();
                        tracing::warn!(job = job.id, kind = %job.kind, "job failed: {message}");
                        let fetch_error = e.downcast_ref::<FetchError>();
                        let retryable = fetch_error
                            .map(|fe| matches!(fe, FetchError::Retry { .. }))
                            .unwrap_or(true);
                        // A 429 tells us when to come back, which beats our backoff.
                        let retry_after = match fetch_error {
                            Some(FetchError::Retry { retry_after, .. }) => *retry_after,
                            _ => None,
                        };
                        let attempt = job.attempts as usize;
                        match (retryable, BACKOFF_MINUTES.get(attempt.saturating_sub(1))) {
                            (true, Some(minutes)) => {
                                let wait = retry_after
                                    .and_then(|d| Duration::from_std(d).ok())
                                    .unwrap_or_else(|| Duration::minutes(*minutes));
                                let at = Utc::now() + wait;
                                let _ = store.retry_job(job.id, &message, at).await;
                            }
                            _ => {
                                let _ = store.fail_job(job.id, &message).await;
                            }
                        }
                        if let Ok(true) = store.record_failure(job.source_id, &message).await {
                            tracing::error!(
                                source_id = job.source_id,
                                "ten failures in a row, source paused"
                            );
                        }
                    }
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }
        Ok(count)
    }
}

async fn run_job(
    store: &Store,
    fetcher: &Fetcher,
    registry: &Registry,
    job: &crate::store::Job,
) -> Result<()> {
    let Some(source) = store.source(job.source_id).await? else {
        return Ok(());
    };
    match job.kind.as_str() {
        "discover" => discover(store, registry, &source, None).await,
        "poll" => {
            let since = store.latest_published(source.id).await?;
            discover(store, registry, &source, since).await?;
            let next = Utc::now() + Duration::minutes(source.poll_interval_min.max(1));
            store.set_next_poll(source.id, next).await?;
            store
                .enqueue(
                    source.id,
                    "poll",
                    serde_json::json!({}),
                    source.url.host_str().unwrap_or_default(),
                    next,
                )
                .await
        }
        "fetch" => {
            let id = job
                .payload
                .get("article_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow::anyhow!("fetch job has no article_id"))?;
            fetch_one(store, fetcher, &source, id).await
        }
        other => anyhow::bail!("unknown job kind `{other}`"),
    }
}

/// Runs the source's discoverer and queues a fetch for every new candidate.
async fn discover(
    store: &Store,
    registry: &Registry,
    source: &Source,
    since: Option<chrono::DateTime<Utc>>,
) -> Result<()> {
    let backfilling = since.is_none();
    if backfilling {
        store.set_state(source.id, SourceState::Discovering).await?;
    }

    let discoverer = registry.get(source.discovery_kind)?;
    let mut candidates = discoverer.discover(&source.ctx(), since).await?;

    // Oldest first, so the backfill lane releases in publication order and
    // undated items keep their discovery order.
    candidates.sort_by_key(|c| c.published_at);
    if source.backfill.mode == BackfillMode::Recent && backfilling {
        if let Some(n) = source.backfill.recent_items {
            let cut = candidates.len().saturating_sub(n);
            candidates.drain(..cut);
        }
        if let Some(days) = source.backfill.recent_days {
            let floor = Utc::now() - Duration::days(days);
            candidates.retain(|c| c.published_at.map(|p| p >= floor).unwrap_or(true));
        }
    }

    let host = source.url.host_str().unwrap_or_default().to_string();
    let mut order = store.next_discovered_order(source.id).await?;
    let mut added = 0usize;

    for c in &candidates {
        let Some(article_id) = store.insert_candidate(source, c, order).await? else {
            continue;
        };
        order += 1;
        added += 1;

        // Cheap filters run before anything is fetched.
        match StandardFilters.pre_fetch(c, &source.filters) {
            Verdict::Drop(reason) => {
                store
                    .set_article_status(article_id, ArticleStatus::Filtered, Some(&reason))
                    .await?;
                continue;
            }
            Verdict::LinkOnly(reason) => {
                store
                    .set_article_status(article_id, ArticleStatus::LinkOnly, Some(&reason))
                    .await?;
                continue;
            }
            Verdict::Keep => {}
        }

        let article_host = c.url.host_str().unwrap_or(&host).to_string();
        store
            .enqueue(
                source.id,
                "fetch",
                serde_json::json!({ "article_id": article_id }),
                &article_host,
                Utc::now(),
            )
            .await?;
    }

    tracing::info!(
        source = %source.slug,
        found = candidates.len(),
        new = added,
        "discovery done"
    );

    store.set_state(source.id, SourceState::Active).await?;
    if backfilling {
        let next = Utc::now() + Duration::minutes(source.poll_interval_min.max(1));
        store.set_next_poll(source.id, next).await?;
        store
            .enqueue(source.id, "poll", serde_json::json!({}), &host, next)
            .await?;
    }
    Ok(())
}

/// Fetches one article, extracts it, and runs the post-fetch filters.
async fn fetch_one(
    store: &Store,
    fetcher: &Fetcher,
    source: &Source,
    article_id: ArticleId,
) -> Result<()> {
    let Some(article) = store.article(article_id).await? else {
        return Ok(());
    };

    if source.discovery.obey_robots && !fetcher.robots_allows(&article.url).await {
        store
            .set_article_status(article_id, ArticleStatus::Skipped, Some("robots.txt"))
            .await?;
        return Ok(());
    }

    let interval = source.discovery.rate_limit_ms.map(StdDuration::from_millis);
    let page = match fetcher
        .get_text(&article.url, interval, |head| {
            match content_type_stop(head.content_type.as_deref()) {
                Some(reason) => Err(reason),
                None => Ok(()),
            }
        })
        .await
    {
        Ok(p) => p,
        Err(FetchError::Permanent(reason)) => {
            store
                .set_article_status(article_id, ArticleStatus::Failed, Some(&reason))
                .await?;
            return Ok(());
        }
        Err(e) => return Err(anyhow::Error::new(e)),
    };

    // A PDF only shows up as one once the headers are in.
    if page
        .content_type
        .as_deref()
        .is_some_and(|ct| ct.starts_with("application/pdf"))
    {
        let status = match source.filters.pdf_mode {
            PdfMode::Link => ArticleStatus::LinkOnly,
            PdfMode::Block => ArticleStatus::Filtered,
        };
        store
            .set_article_status(article_id, status, Some("pdf: content-type"))
            .await?;
        return Ok(());
    }

    let candidate = Candidate {
        url: article.url.clone(),
        external_id: None,
        title: article.title.clone(),
        published_at: article.published_at,
        hints: CandidateHints::default(),
    };

    let extracted = match HtmlExtractor.extract(&page, &source.selectors) {
        Ok(x) => x,
        Err(e) => {
            // Archive sources skip what they cannot extract.
            store
                .set_article_status(article_id, ArticleStatus::Failed, Some(&e.to_string()))
                .await?;
            return Ok(());
        }
    };

    match StandardFilters.post_fetch(&candidate, &page, &extracted, &source.filters) {
        Verdict::Drop(reason) => {
            store
                .set_article_status(article_id, ArticleStatus::Filtered, Some(&reason))
                .await?;
            return Ok(());
        }
        Verdict::LinkOnly(reason) => {
            store
                .set_article_status(article_id, ArticleStatus::LinkOnly, Some(&reason))
                .await?;
            return Ok(());
        }
        Verdict::Keep => {}
    }

    let hash = hex(&Sha256::digest(extracted.content_html.as_bytes()));
    if store.hash_seen(source.id, &hash, article_id).await? {
        store
            .set_article_status(article_id, ArticleStatus::Filtered, Some("duplicate body"))
            .await?;
        return Ok(());
    }

    store.save_extracted(article_id, &extracted, &hash).await?;
    Ok(())
}

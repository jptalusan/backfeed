//! Every SQLite query, plus the migration runner.
//!
//! Timestamps are stored as RFC 3339 text so they sort lexically.

use crate::core::*;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;
use url::Url;

pub fn now_text() -> String {
    Utc::now().to_rfc3339()
}

fn to_text(t: &DateTime<Utc>) -> String {
    t.to_rfc3339()
}

fn from_text(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

fn json_or_default<T: serde::de::DeserializeOwned + Default>(raw: &str, what: &str) -> T {
    match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("{what} is not valid JSON ({e}), falling back to defaults");
            T::default()
        }
    }
}

// --------------------------------------------------------------------- rows

#[derive(Debug, Clone)]
pub struct Source {
    pub id: SourceId,
    pub slug: String,
    pub name: String,
    pub url: Url,
    pub discovery_kind: DiscoveryKind,
    pub discovery: DiscoveryCfg,
    pub selectors: SelectorOverrides,
    pub filters: FilterCfg,
    pub backfill: BackfillCfg,
    pub fresh: FreshCfg,
    pub timezone: Tz,
    pub feed_window: i64,
    pub cutoff_at: DateTime<Utc>,
    pub poll_interval_min: i64,
    pub next_poll_at: Option<DateTime<Utc>>,
    pub state: SourceState,
    pub guid_epoch: i64,
    pub consecutive_failures: i64,
    pub last_error: Option<String>,
}

impl Source {
    pub fn ctx(&self) -> SourceCtx {
        SourceCtx {
            id: self.id,
            slug: self.slug.clone(),
            url: self.url.clone(),
            discovery: self.discovery.clone(),
            selectors: self.selectors.clone(),
        }
    }

    /// Articles published before the cutoff backfill. Undated ones backfill too.
    pub fn lane_for(&self, published_at: Option<DateTime<Utc>>) -> Lane {
        match published_at {
            Some(p) if p >= self.cutoff_at => Lane::Fresh,
            _ => Lane::Backfill,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Article {
    pub id: ArticleId,
    pub source_id: SourceId,
    pub url: Url,
    pub title: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub source_id: SourceId,
    pub kind: String,
    pub payload: serde_json::Value,
    pub host: String,
    pub attempts: i64,
}

/// One released article, as the feed writer needs it.
#[derive(Debug, Clone)]
pub struct FeedItem {
    pub article_id: ArticleId,
    pub external_id: Option<String>,
    pub guid_epoch: i64,
    pub title: String,
    pub url: String,
    pub series: Option<String>,
    pub summary: Option<String>,
    pub content_html: Option<String>,
    pub image_url: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub released_at: DateTime<Utc>,
    pub status: String,
}

/// A source as the seed file and the API describe it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SourceSpec {
    pub slug: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub discovery_kind: Option<String>,
    #[serde(default)]
    pub discovery: DiscoveryCfg,
    #[serde(default)]
    pub selectors: SelectorOverrides,
    #[serde(default)]
    pub filters: FilterCfg,
    #[serde(default)]
    pub backfill: BackfillCfg,
    #[serde(default)]
    pub fresh: FreshCfg,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub feed_window: Option<i64>,
    #[serde(default)]
    pub poll_interval_min: Option<i64>,
}

// -------------------------------------------------------------------- store

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Opens the database in WAL mode and runs the embedded migrations.
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await
            .with_context(|| format!("opening {}", path.display()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("running migrations")?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ------------------------------------------------------------- sources

    fn row_to_source(row: &sqlx::sqlite::SqliteRow) -> Result<Source> {
        let slug: String = row.try_get("slug")?;
        let url: String = row.try_get("url")?;
        let tz: String = row.try_get("timezone")?;
        let cutoff: String = row.try_get("cutoff_at")?;
        Ok(Source {
            id: row.try_get("id")?,
            url: Url::parse(&url).with_context(|| format!("source {slug} has a bad URL {url}"))?,
            discovery_kind: DiscoveryKind::parse(row.try_get("discovery_kind")?)?,
            discovery: json_or_default(row.try_get("discovery_cfg")?, "discovery_cfg"),
            selectors: json_or_default(row.try_get("selectors")?, "selectors"),
            filters: json_or_default(row.try_get("filter_cfg")?, "filter_cfg"),
            backfill: json_or_default(row.try_get("backfill_cfg")?, "backfill_cfg"),
            fresh: json_or_default(row.try_get("fresh_cfg")?, "fresh_cfg"),
            timezone: Tz::from_str(&tz).unwrap_or(chrono_tz::UTC),
            feed_window: row.try_get("feed_window")?,
            cutoff_at: from_text(&cutoff).unwrap_or_else(Utc::now),
            poll_interval_min: row.try_get("poll_interval_min")?,
            next_poll_at: row
                .try_get::<Option<String>, _>("next_poll_at")?
                .and_then(|s| from_text(&s)),
            state: SourceState::parse(row.try_get("state")?),
            guid_epoch: row.try_get("guid_epoch")?,
            consecutive_failures: row.try_get("consecutive_failures")?,
            last_error: row.try_get("last_error")?,
            name: row.try_get("name")?,
            slug,
        })
    }

    pub async fn sources(&self) -> Result<Vec<Source>> {
        let rows = sqlx::query("SELECT * FROM sources ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(Self::row_to_source).collect()
    }

    pub async fn source_by_slug(&self, slug: &str) -> Result<Option<Source>> {
        let row = sqlx::query("SELECT * FROM sources WHERE slug = ?")
            .bind(slug)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(Self::row_to_source).transpose()
    }

    pub async fn source(&self, id: SourceId) -> Result<Option<Source>> {
        let row = sqlx::query("SELECT * FROM sources WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(Self::row_to_source).transpose()
    }

    /// Creates the source, or updates its settings when the slug already exists.
    /// The cutoff and the guid epoch are set once and left alone after that.
    pub async fn upsert_source(&self, spec: &SourceSpec, kind: DiscoveryKind) -> Result<SourceId> {
        let now = now_text();
        let tz = spec
            .timezone
            .clone()
            .unwrap_or_else(|| "America/Chicago".into());
        let poll = spec.poll_interval_min.unwrap_or(360);
        let window = spec.feed_window.unwrap_or(30);

        sqlx::query(
            r#"INSERT INTO sources
               (slug, name, url, discovery_kind, discovery_cfg, selectors, filter_cfg,
                backfill_cfg, fresh_cfg, timezone, feed_window, cutoff_at,
                poll_interval_min, state, created_at, updated_at)
               VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,'draft',?,?)
               ON CONFLICT(slug) DO UPDATE SET
                 name = excluded.name,
                 url = excluded.url,
                 discovery_kind = excluded.discovery_kind,
                 discovery_cfg = excluded.discovery_cfg,
                 selectors = excluded.selectors,
                 filter_cfg = excluded.filter_cfg,
                 backfill_cfg = excluded.backfill_cfg,
                 fresh_cfg = excluded.fresh_cfg,
                 timezone = excluded.timezone,
                 feed_window = excluded.feed_window,
                 poll_interval_min = excluded.poll_interval_min,
                 updated_at = excluded.updated_at"#,
        )
        .bind(&spec.slug)
        .bind(&spec.name)
        .bind(&spec.url)
        .bind(kind.as_str())
        .bind(serde_json::to_string(&spec.discovery)?)
        .bind(serde_json::to_string(&spec.selectors)?)
        .bind(serde_json::to_string(&spec.filters)?)
        .bind(serde_json::to_string(&spec.backfill)?)
        .bind(serde_json::to_string(&spec.fresh)?)
        .bind(&tz)
        .bind(window)
        .bind(&now)
        .bind(poll)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let id: i64 = sqlx::query_scalar("SELECT id FROM sources WHERE slug = ?")
            .bind(&spec.slug)
            .fetch_one(&self.pool)
            .await?;
        Ok(id)
    }

    /// Updates a source's settings in place, keeping its cutoff, guid epoch and
    /// articles. The slug is part of the feed URL, so it changes only when asked.
    pub async fn update_source(
        &self,
        id: SourceId,
        spec: &SourceSpec,
        kind: DiscoveryKind,
    ) -> Result<()> {
        sqlx::query(
            r#"UPDATE sources SET
                 slug = ?, name = ?, url = ?, discovery_kind = ?, discovery_cfg = ?,
                 selectors = ?, filter_cfg = ?, backfill_cfg = ?, fresh_cfg = ?,
                 timezone = ?, feed_window = ?, poll_interval_min = ?, updated_at = ?
               WHERE id = ?"#,
        )
        .bind(&spec.slug)
        .bind(&spec.name)
        .bind(&spec.url)
        .bind(kind.as_str())
        .bind(serde_json::to_string(&spec.discovery)?)
        .bind(serde_json::to_string(&spec.selectors)?)
        .bind(serde_json::to_string(&spec.filters)?)
        .bind(serde_json::to_string(&spec.backfill)?)
        .bind(serde_json::to_string(&spec.fresh)?)
        .bind(
            spec.timezone
                .clone()
                .unwrap_or_else(|| "America/Chicago".into()),
        )
        .bind(spec.feed_window.unwrap_or(30))
        .bind(spec.poll_interval_min.unwrap_or(360))
        .bind(now_text())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a source with its articles, releases and jobs.
    pub async fn delete_source(&self, id: SourceId) -> Result<bool> {
        let r = sqlx::query("DELETE FROM sources WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    /// The slugs already taken, so a generated one can avoid them.
    pub async fn slugs(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar("SELECT slug FROM sources")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn set_state(&self, id: SourceId, state: SourceState) -> Result<()> {
        sqlx::query("UPDATE sources SET state = ?, updated_at = ? WHERE id = ?")
            .bind(state.as_str())
            .bind(now_text())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_next_poll(&self, id: SourceId, at: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE sources SET next_poll_at = ?, updated_at = ? WHERE id = ?")
            .bind(to_text(&at))
            .bind(now_text())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Counts one failure. Ten in a row pause the source.
    pub async fn record_failure(&self, id: SourceId, error: &str) -> Result<bool> {
        let failures: i64 = sqlx::query_scalar(
            r#"UPDATE sources
               SET consecutive_failures = consecutive_failures + 1,
                   last_error = ?, updated_at = ?
               WHERE id = ?
               RETURNING consecutive_failures"#,
        )
        .bind(error)
        .bind(now_text())
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        if failures >= 10 {
            self.set_state(id, SourceState::Paused).await?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn clear_failures(&self, id: SourceId) -> Result<()> {
        sqlx::query("UPDATE sources SET consecutive_failures = 0, last_error = NULL WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Clears releases and starts a new guid epoch, so FreshRSS sees new items.
    pub async fn reset_source(&self, id: SourceId) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM releases WHERE source_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE articles SET status = 'fetched' WHERE source_id = ? AND status = 'released'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE sources SET guid_epoch = guid_epoch + 1, updated_at = ? WHERE id = ?")
            .bind(now_text())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    // ------------------------------------------------------------ articles

    /// Inserts a candidate, or returns `None` when the source already has it.
    pub async fn insert_candidate(
        &self,
        source: &Source,
        c: &Candidate,
        order: i64,
    ) -> Result<Option<ArticleId>> {
        let lane = source.lane_for(c.published_at);
        let id: Option<i64> = sqlx::query_scalar(
            r#"INSERT INTO articles
               (source_id, url, url_norm, external_id, title, published_at,
                discovered_order, lane, status, hints, created_at)
               VALUES (?,?,?,?,?,?,?,?,'discovered',?,?)
               ON CONFLICT DO NOTHING
               RETURNING id"#,
        )
        .bind(source.id)
        .bind(c.url.as_str())
        .bind(crate::urls::normalize(&c.url))
        .bind(c.external_id.as_deref())
        .bind(c.title.as_deref())
        .bind(c.published_at.map(|d| to_text(&d)))
        .bind(order)
        .bind(lane.as_str())
        .bind(serde_json::to_string(&c.hints)?)
        .bind(now_text())
        .fetch_optional(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn article(&self, id: ArticleId) -> Result<Option<Article>> {
        let row = sqlx::query(
            "SELECT id, source_id, url, title, published_at, status FROM articles WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let url: String = row.try_get("url")?;
        Ok(Some(Article {
            id: row.try_get("id")?,
            source_id: row.try_get("source_id")?,
            url: Url::parse(&url)?,
            title: row.try_get("title")?,
            published_at: row
                .try_get::<Option<String>, _>("published_at")?
                .and_then(|s| from_text(&s)),
            status: row.try_get("status")?,
        }))
    }

    pub async fn save_extracted(
        &self,
        id: ArticleId,
        x: &Extracted,
        content_hash: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"UPDATE articles SET
                 title = COALESCE(?, title),
                 author = ?, series = COALESCE(?, series),
                 published_at = COALESCE(?, published_at),
                 status = 'fetched', filter_reason = NULL, error = NULL,
                 content_html = ?, summary = ?, image_url = ?,
                 word_count = ?, content_hash = ?, fetched_at = ?
               WHERE id = ?"#,
        )
        .bind(x.title.as_deref())
        .bind(x.author.as_deref())
        .bind(x.series.as_deref())
        .bind(x.published_at.map(|d| to_text(&d)))
        .bind(&x.content_html)
        .bind(&x.summary)
        .bind(x.image_url.as_deref())
        .bind(x.word_count as i64)
        .bind(content_hash)
        .bind(now_text())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_article_status(
        &self,
        id: ArticleId,
        status: ArticleStatus,
        reason: Option<&str>,
    ) -> Result<()> {
        // Two fixed statements, so no SQL is ever built from a value.
        let sql = match status {
            ArticleStatus::Failed => {
                "UPDATE articles SET status = ?, error = ?, fetched_at = ? WHERE id = ?"
            }
            _ => "UPDATE articles SET status = ?, filter_reason = ?, fetched_at = ? WHERE id = ?",
        };
        sqlx::query(sql)
            .bind(status.as_str())
            .bind(reason)
            .bind(now_text())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// True when another article of this source already carries this body.
    pub async fn hash_seen(
        &self,
        source_id: SourceId,
        hash: &str,
        exclude: ArticleId,
    ) -> Result<bool> {
        let hit: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM articles WHERE source_id = ? AND content_hash = ? AND id <> ? LIMIT 1",
        )
        .bind(source_id)
        .bind(hash)
        .bind(exclude)
        .fetch_optional(&self.pool)
        .await?;
        Ok(hit.is_some())
    }

    /// Articles ready to release in one lane, oldest discovery first.
    pub async fn queued(&self, source_id: SourceId, lane: Lane) -> Result<Vec<QueuedArticle>> {
        let rows = sqlx::query(
            r#"SELECT id, published_at, discovered_order, series
               FROM articles
               WHERE source_id = ? AND lane = ? AND status IN ('fetched','link_only')
               ORDER BY discovered_order"#,
        )
        .bind(source_id)
        .bind(lane.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(QueuedArticle {
                    id: row.try_get("id")?,
                    published_at: row
                        .try_get::<Option<String>, _>("published_at")?
                        .and_then(|s| from_text(&s)),
                    discovered_order: row.try_get("discovered_order")?,
                    series: row.try_get("series")?,
                })
            })
            .collect()
    }

    pub async fn next_discovered_order(&self, source_id: SourceId) -> Result<i64> {
        let max: Option<i64> =
            sqlx::query_scalar("SELECT MAX(discovered_order) FROM articles WHERE source_id = ?")
                .bind(source_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(max.unwrap_or(-1) + 1)
    }

    /// The newest publish date this source has seen, used as the poll `since`.
    pub async fn latest_published(&self, source_id: SourceId) -> Result<Option<DateTime<Utc>>> {
        let raw: Option<String> =
            sqlx::query_scalar("SELECT MAX(published_at) FROM articles WHERE source_id = ?")
                .bind(source_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(raw.as_deref().and_then(from_text))
    }

    pub async fn status_counts(&self, source_id: SourceId) -> Result<Vec<(String, i64)>> {
        let rows = sqlx::query(
            "SELECT status, COUNT(*) AS n FROM articles WHERE source_id = ? GROUP BY status",
        )
        .bind(source_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("status")?, r.try_get("n")?)))
            .collect()
    }

    // ------------------------------------------------------------ releases

    pub async fn last_release(
        &self,
        source_id: SourceId,
        lane: Lane,
    ) -> Result<Option<DateTime<Utc>>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT MAX(released_at) FROM releases WHERE source_id = ? AND lane = ?",
        )
        .bind(source_id)
        .bind(lane.as_str())
        .fetch_one(&self.pool)
        .await?;
        Ok(raw.as_deref().and_then(from_text))
    }

    /// Writes one batch of releases and marks the articles released, in one
    /// transaction, so a crash never leaves a half-released batch.
    pub async fn release(
        &self,
        source_id: SourceId,
        lane: Lane,
        epoch: i64,
        ids: &[ArticleId],
        at: DateTime<Utc>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let at = to_text(&at);
        let mut tx = self.pool.begin().await?;
        for id in ids {
            sqlx::query(
                r#"INSERT INTO releases (source_id, article_id, lane, guid_epoch, released_at)
                   VALUES (?,?,?,?,?)"#,
            )
            .bind(source_id)
            .bind(id)
            .bind(lane.as_str())
            .bind(epoch)
            .bind(&at)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE articles SET status = 'released' WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn feed_items(&self, source_id: SourceId, limit: i64) -> Result<Vec<FeedItem>> {
        let rows = sqlx::query(
            r#"SELECT a.id AS article_id, a.external_id, a.title, a.url, a.series,
                      a.summary, a.content_html, a.image_url, a.published_at, a.status,
                      r.released_at, r.guid_epoch
               FROM releases r JOIN articles a ON a.id = r.article_id
               WHERE r.source_id = ?
               ORDER BY r.released_at DESC, r.id DESC
               LIMIT ?"#,
        )
        .bind(source_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let released: String = row.try_get("released_at")?;
                Ok(FeedItem {
                    article_id: row.try_get("article_id")?,
                    external_id: row.try_get("external_id")?,
                    guid_epoch: row.try_get("guid_epoch")?,
                    title: row
                        .try_get::<Option<String>, _>("title")?
                        .unwrap_or_else(|| "Untitled".into()),
                    url: row.try_get("url")?,
                    series: row.try_get("series")?,
                    summary: row.try_get("summary")?,
                    content_html: row.try_get("content_html")?,
                    image_url: row.try_get("image_url")?,
                    published_at: row
                        .try_get::<Option<String>, _>("published_at")?
                        .and_then(|s| from_text(&s)),
                    released_at: from_text(&released).unwrap_or_else(Utc::now),
                    status: row.try_get("status")?,
                })
            })
            .collect()
    }

    // ---------------------------------------------------------------- jobs

    pub async fn enqueue(
        &self,
        source_id: SourceId,
        kind: &str,
        payload: serde_json::Value,
        host: &str,
        run_after: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"INSERT INTO jobs (source_id, kind, payload, host, run_after, status)
               VALUES (?,?,?,?,?,'queued')"#,
        )
        .bind(source_id)
        .bind(kind)
        .bind(payload.to_string())
        .bind(host)
        .bind(to_text(&run_after))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Takes up to `limit` runnable jobs and marks them running, so a second
    /// runner pass never picks the same job twice.
    pub async fn claim_jobs(&self, limit: i64) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"UPDATE jobs SET status = 'running', attempts = attempts + 1
               WHERE id IN (
                 SELECT j.id FROM jobs j JOIN sources s ON s.id = j.source_id
                 WHERE j.status = 'queued' AND j.run_after <= ? AND s.state <> 'paused'
                 ORDER BY j.run_after LIMIT ?
               )
               RETURNING id, source_id, kind, payload, host, attempts"#,
        )
        .bind(now_text())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let payload: String = row.try_get("payload")?;
                Ok(Job {
                    id: row.try_get("id")?,
                    source_id: row.try_get("source_id")?,
                    kind: row.try_get("kind")?,
                    payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
                    host: row.try_get("host")?,
                    attempts: row.try_get("attempts")?,
                })
            })
            .collect()
    }

    /// Puts any job left running by a crash back in the queue.
    pub async fn requeue_running(&self) -> Result<u64> {
        let r = sqlx::query("UPDATE jobs SET status = 'queued' WHERE status = 'running'")
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected())
    }

    pub async fn finish_job(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM jobs WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn retry_job(&self, id: i64, error: &str, run_after: DateTime<Utc>) -> Result<()> {
        sqlx::query(
            "UPDATE jobs SET status = 'queued', last_error = ?, run_after = ? WHERE id = ?",
        )
        .bind(error)
        .bind(to_text(&run_after))
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn fail_job(&self, id: i64, error: &str) -> Result<()> {
        sqlx::query("UPDATE jobs SET status = 'failed', last_error = ? WHERE id = ?")
            .bind(error)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn queued_job_count(&self, source_id: SourceId) -> Result<i64> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE source_id = ? AND status IN ('queued','running')",
        )
        .bind(source_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }
}

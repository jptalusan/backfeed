//! Backfeed: one process holding the web server, the job runner and the
//! release ticker, with SQLite alongside them.

// The traits and settings Phase 2 plugs into ship in Phase 1, so some of the
// surface here has no caller yet.
#![allow(dead_code)]

mod core;
mod dates;
mod discover;
mod extract;
mod feed;
mod fetch;
mod filter;
mod forms;
mod preview;
mod release;
mod slug;
mod store;
mod urls;
mod web;
mod worker;

use anyhow::{Context, Result};
use chrono::Utc;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

/// Environment settings, read once at startup.
struct Config {
    bind: String,
    data_dir: PathBuf,
    base_url: String,
    admin_password: Option<String>,
    rate_limit_ms: u64,
    max_parallel_hosts: usize,
    user_agent: String,
}

fn env_or<T: std::str::FromStr>(key: &str, fallback: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(fallback)
}

impl Config {
    fn from_env() -> Self {
        let bind = std::env::var("BACKFEED_BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
        let data_dir =
            PathBuf::from(std::env::var("BACKFEED_DATA_DIR").unwrap_or_else(|_| "./data".into()));
        Self {
            base_url: std::env::var("BACKFEED_BASE_URL")
                .unwrap_or_else(|_| format!("http://{bind}")),
            admin_password: std::env::var("BACKFEED_ADMIN_PASSWORD")
                .ok()
                .filter(|p| !p.is_empty()),
            rate_limit_ms: env_or("BACKFEED_RATE_LIMIT_MS", 3000),
            max_parallel_hosts: env_or("BACKFEED_MAX_PARALLEL_HOSTS", 4),
            user_agent: std::env::var("BACKFEED_USER_AGENT")
                .unwrap_or_else(|_| fetch::DEFAULT_USER_AGENT.to_string()),
            bind,
            data_dir,
        }
    }
}

#[derive(serde::Deserialize)]
struct SeedFile {
    #[serde(default)]
    source: Vec<store::SourceSpec>,
}

/// Loads `sources.toml` from the data directory, if it is there. Phase 1 has no
/// add-source UI, so this is how a source gets in.
async fn seed(
    store: &store::Store,
    fetcher: &fetch::Fetcher,
    path: &std::path::Path,
) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: SeedFile =
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;

    for spec in &file.source {
        let url = url::Url::parse(&spec.url)
            .with_context(|| format!("source {} has a bad URL {}", spec.slug, spec.url))?;
        let kind = match &spec.discovery_kind {
            Some(k) => crate::core::DiscoveryKind::parse(k)?,
            None => discover::detect(fetcher, &url).await,
        };
        let existing = store.source_by_slug(&spec.slug).await?;
        let id = store.upsert_source(spec, kind).await?;
        if existing.is_none() {
            tracing::info!(slug = %spec.slug, kind = %kind, "seeded a new source, queuing discovery");
            store
                .enqueue(
                    id,
                    "discover",
                    serde_json::json!({}),
                    url.host_str().unwrap_or_default(),
                    Utc::now(),
                )
                .await?;
        }
    }
    Ok(())
}

/// `--healthcheck` asks the running server whether it is up, which is how the
/// distroless image checks itself without a shell or curl.
async fn healthcheck(bind: &str) -> Result<()> {
    let host = bind.replace("0.0.0.0", "127.0.0.1");
    let body = reqwest::get(format!("http://{host}/healthz"))
        .await
        .context("calling /healthz")?
        .text()
        .await?;
    anyhow::ensure!(body.trim() == "ok", "/healthz answered `{body}`");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().any(|a| a == "--healthcheck") {
        let bind = std::env::var("BACKFEED_BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
        return healthcheck(&bind).await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();

    let cfg = Config::from_env();
    let db_path = cfg.data_dir.join("backfeed.db");
    let store = store::Store::open(&db_path).await?;
    tracing::info!(db = %db_path.display(), "database ready");

    let requeued = store.requeue_running().await?;
    if requeued > 0 {
        tracing::info!(
            requeued,
            "put jobs left running by the last shutdown back in the queue"
        );
    }

    let fetcher = fetch::Fetcher::new(
        cfg.user_agent.clone(),
        Duration::from_millis(cfg.rate_limit_ms),
    )?;
    seed(&store, &fetcher, &cfg.data_dir.join("sources.toml")).await?;

    let worker = Arc::new(worker::Worker {
        store: store.clone(),
        fetcher: fetcher.clone(),
        registry: Arc::new(discover::Registry::new(fetcher.clone())),
        max_parallel: cfg.max_parallel_hosts,
    });

    let job_loop = {
        let worker = worker.clone();
        tokio::spawn(async move {
            loop {
                match worker.run_once().await {
                    Ok(0) => tokio::time::sleep(Duration::from_secs(5)).await,
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!("the job runner stumbled: {e}");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        })
    };

    let ticker = {
        let store = store.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                if let Err(e) = release::tick(&store, Utc::now()).await {
                    tracing::error!("the release ticker stumbled: {e}");
                }
            }
        })
    };

    let app = Arc::new(web::App {
        store: store.clone(),
        base_url: cfg.base_url.clone(),
        admin_password: cfg.admin_password.clone(),
        fetcher: fetcher.clone(),
        registry: worker.registry.clone(),
    });
    let listener = tokio::net::TcpListener::bind(&cfg.bind)
        .await
        .with_context(|| format!("binding {}", cfg.bind))?;
    tracing::info!(bind = %cfg.bind, base_url = %cfg.base_url, "serving");

    axum::serve(listener, web::router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
        })
        .await?;

    job_loop.abort();
    ticker.abort();
    Ok(())
}

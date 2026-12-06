//! One shared HTTP client with a per-host token bucket and a robots.txt cache.

use crate::core::FetchedPage;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

pub const DEFAULT_USER_AGENT: &str = "Backfeed/0.1 (+personal RSS archive reader)";

/// What happened to one request, enough for the retry logic to decide.
#[derive(Debug)]
pub enum FetchError {
    /// Worth another attempt: network trouble, 429 or 5xx.
    Retry {
        reason: String,
        retry_after: Option<Duration>,
    },
    /// Final: 404, 410 or a body we cannot use.
    Permanent(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retry { reason, .. } => write!(f, "{reason}"),
            Self::Permanent(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for FetchError {}

/// A HEAD-style peek at the response, taken before the body is read.
#[derive(Debug, Clone, Default)]
pub struct Head {
    pub content_type: Option<String>,
    pub status: u16,
}

/// robots.txt per host, with the time it was fetched.
type RobotsCache = HashMap<String, (Instant, Option<Vec<u8>>)>;

#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    user_agent: String,
    default_interval: Duration,
    last_hit: Arc<Mutex<HashMap<String, Instant>>>,
    robots: Arc<Mutex<RobotsCache>>,
}

impl Fetcher {
    pub fn new(user_agent: String, default_interval: Duration) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent.clone())
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            client,
            user_agent,
            default_interval,
            last_hit: Arc::new(Mutex::new(HashMap::new())),
            robots: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Waits until this host's token bucket allows another request.
    async fn throttle(&self, host: &str, interval: Option<Duration>) {
        let interval = interval.unwrap_or(self.default_interval);
        let wait = {
            let mut map = self.last_hit.lock().await;
            let now = Instant::now();
            let wait = match map.get(host) {
                Some(prev) => interval.checked_sub(now.duration_since(*prev)),
                None => None,
            };
            map.insert(host.to_string(), now + wait.unwrap_or_default());
            wait
        };
        if let Some(w) = wait {
            tokio::time::sleep(w).await;
        }
    }

    /// True when robots.txt allows this URL. A missing or broken robots.txt allows.
    pub async fn robots_allows(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let body = {
            let cached = {
                let map = self.robots.lock().await;
                map.get(host)
                    .filter(|(at, _)| at.elapsed() < Duration::from_secs(86_400))
                    .map(|(_, b)| b.clone())
            };
            match cached {
                Some(b) => b,
                None => {
                    let robots_url = match url.join("/robots.txt") {
                        Ok(u) => u,
                        Err(_) => return true,
                    };
                    self.throttle(host, None).await;
                    let fetched = self
                        .client
                        .get(robots_url)
                        .send()
                        .await
                        .ok()
                        .filter(|r| r.status().is_success());
                    let bytes = match fetched {
                        Some(r) => r.bytes().await.ok().map(|b| b.to_vec()),
                        None => None,
                    };
                    self.robots
                        .lock()
                        .await
                        .insert(host.to_string(), (Instant::now(), bytes.clone()));
                    bytes
                }
            }
        };
        let Some(bytes) = body else { return true };
        match texting_robots::Robot::new(&self.user_agent, &bytes) {
            Ok(robot) => robot.allowed(url.as_str()),
            Err(_) => true,
        }
    }

    /// Fetches a page as text. `peek` sees the response headers before the body
    /// is read, so a media Content-Type can stop the download.
    pub async fn get_text<F>(
        &self,
        url: &Url,
        interval: Option<Duration>,
        peek: F,
    ) -> Result<FetchedPage, FetchError>
    where
        F: FnOnce(&Head) -> Result<(), String>,
    {
        let host = url.host_str().unwrap_or_default().to_string();
        self.throttle(&host, interval).await;

        let res = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| FetchError::Retry {
                reason: format!("request failed: {e}"),
                retry_after: None,
            })?;

        let status = res.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            return Err(FetchError::Permanent(format!("HTTP {status}")));
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            let retry_after = res
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs);
            return Err(FetchError::Retry {
                reason: format!("HTTP {status}"),
                retry_after,
            });
        }
        if !status.is_success() {
            return Err(FetchError::Permanent(format!("HTTP {status}")));
        }

        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase());
        let head = Head {
            content_type: content_type.clone(),
            status: status.as_u16(),
        };
        peek(&head).map_err(FetchError::Permanent)?;

        let final_url = res.url().clone();
        let body = res.text().await.map_err(|e| FetchError::Retry {
            reason: format!("reading the body failed: {e}"),
            retry_after: None,
        })?;

        Ok(FetchedPage {
            url: url.clone(),
            final_url,
            status: status.as_u16(),
            content_type,
            body,
        })
    }
}

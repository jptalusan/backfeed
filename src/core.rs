//! Domain types, settings structs and the four pipeline traits.
//!
//! Every settings struct uses `#[serde(default)]` so a saved source keeps
//! deserializing when Phase 2 adds fields.

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

// ---------------------------------------------------------------- identifiers

pub type SourceId = i64;
pub type ArticleId = i64;

// ------------------------------------------------------------- discovery kind

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryKind {
    Sitemap,
    Listing,
    Wayback,
    Feed,
    HackerNews,
}

impl DiscoveryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sitemap => "sitemap",
            Self::Listing => "listing",
            Self::Wayback => "wayback",
            Self::Feed => "feed",
            Self::HackerNews => "hackernews",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "sitemap" => Self::Sitemap,
            "listing" => Self::Listing,
            "wayback" => Self::Wayback,
            "feed" => Self::Feed,
            "hackernews" => Self::HackerNews,
            other => anyhow::bail!("unknown discovery kind {other}"),
        })
    }
}

impl fmt::Display for DiscoveryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ------------------------------------------------------------------- lanes

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    Backfill,
    Fresh,
}

impl Lane {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Backfill => "backfill",
            Self::Fresh => "fresh",
        }
    }
}

// ------------------------------------------------------------------ statuses

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArticleStatus {
    Discovered,
    Fetched,
    Filtered,
    LinkOnly,
    Failed,
    Skipped,
    Released,
}

impl ArticleStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Fetched => "fetched",
            Self::Filtered => "filtered",
            Self::LinkOnly => "link_only",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Released => "released",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Draft,
    Discovering,
    Active,
    Paused,
}

impl SourceState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Discovering => "discovering",
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "discovering" => Self::Discovering,
            "active" => Self::Active,
            "paused" => Self::Paused,
            _ => Self::Draft,
        }
    }
}

// ----------------------------------------------------------------- candidates

/// A discovered item before its page is fetched.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub url: Url,
    /// P2: the HN item id or feed guid. Phase 1 leaves this empty.
    pub external_id: Option<String>,
    pub title: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub hints: CandidateHints,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CandidateHints {
    /// Tags lifted out of the title, such as `video` from `... [video]`.
    pub title_tags: Vec<String>,
    /// P2: used only to pick stories and never rendered.
    pub score: Option<i64>,
    /// P2: an HN self-post body.
    pub self_text: Option<String>,
}

// ---------------------------------------------------------------- fetch result

#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub url: Url,
    pub final_url: Url,
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, Default)]
pub struct Extracted {
    pub title: Option<String>,
    pub author: Option<String>,
    pub series: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub content_html: String,
    pub text: String,
    pub summary: String,
    pub image_url: Option<String>,
    pub word_count: usize,
    pub declares_video: bool,
    pub has_media_player: bool,
}

// ------------------------------------------------------------------ selectors

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectorOverrides {
    pub link_selector: Option<String>,
    pub next_selector: Option<String>,
    pub title_selector: Option<String>,
    pub date_selector: Option<String>,
    pub content_selector: Option<String>,
    pub remove_selectors: Vec<String>,
    pub series_selector: Option<String>,
    /// Captures a series name out of the URL, group 1.
    pub series_url_regex: Option<String>,
}

/// Comment areas, share bars, newsletter boxes and page furniture. Removed
/// from the whole page before the article is picked out, because a Readability
/// pass unwraps a comment container and promotes its text into the article.
pub const DEFAULT_REMOVE_SELECTORS: &[&str] = &[
    "#comments",
    ".comments",
    ".comment",
    ".comment-list",
    ".comments-area",
    "#disqus_thread",
    ".disqus",
    "#commento",
    ".giscus",
    "#utterances",
    ".share",
    ".sharing",
    ".social-share",
    ".newsletter",
    ".newsletter-signup",
    ".subscribe",
    ".related-posts",
    "nav",
    "aside",
    "footer",
    "header",
    "form",
    "noscript",
    "[role=navigation]",
    "[role=banner]",
    "[role=contentinfo]",
];

// -------------------------------------------------------------------- filters

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfMode {
    #[default]
    Link,
    Block,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterCfg {
    pub min_words: usize,
    pub blocked_domains: Vec<String>,
    pub allowed_domains: Vec<String>,
    pub title_exclude: Vec<String>,
    pub pdf_mode: PdfMode,
}

impl Default for FilterCfg {
    fn default() -> Self {
        Self {
            min_words: 250,
            blocked_domains: Vec::new(),
            allowed_domains: Vec::new(),
            title_exclude: Vec::new(),
            pdf_mode: PdfMode::default(),
        }
    }
}

/// Global blocklist, editable in settings. Per-source lists add to it.
pub const DEFAULT_BLOCKED_DOMAINS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "vimeo.com",
    "twitch.tv",
    "tiktok.com",
    "dailymotion.com",
    "open.spotify.com",
    "podcasts.apple.com",
    "soundcloud.com",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    Drop(String),
    /// Publish the item with a link and no body, used for PDFs.
    LinkOnly(String),
}

// -------------------------------------------------------------- lane settings

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillMode {
    None,
    Recent,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseOrder {
    OldestFirst,
    NewestFirst,
    Random,
    SeriesThenDate,
}

/// `daily 07:00`, `weekdays 07:00` or `every 6h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    DailyAt { hour: u32, minute: u32 },
    WeekdaysAt { hour: u32, minute: u32 },
    EveryHours(i64),
}

impl Schedule {
    pub fn time_of_day(&self) -> Option<NaiveTime> {
        match self {
            Self::DailyAt { hour, minute } | Self::WeekdaysAt { hour, minute } => {
                NaiveTime::from_hms_opt(*hour, *minute, 0)
            }
            Self::EveryHours(_) => None,
        }
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DailyAt { hour, minute } => write!(f, "daily {hour:02}:{minute:02}"),
            Self::WeekdaysAt { hour, minute } => write!(f, "weekdays {hour:02}:{minute:02}"),
            Self::EveryHours(h) => write!(f, "every {h}h"),
        }
    }
}

impl std::str::FromStr for Schedule {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("every ") {
            let hours: i64 = rest.trim_end_matches('h').trim().parse()?;
            anyhow::ensure!(hours > 0, "schedule `{s}` needs a positive hour count");
            return Ok(Self::EveryHours(hours));
        }
        let (word, hhmm) = s
            .split_once(' ')
            .ok_or_else(|| anyhow::anyhow!("schedule `{s}` is not `daily HH:MM` or `every Nh`"))?;
        let (h, m) = hhmm
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("schedule time `{hhmm}` is not HH:MM"))?;
        let hour: u32 = h.parse()?;
        let minute: u32 = m.parse()?;
        anyhow::ensure!(
            hour < 24 && minute < 60,
            "schedule time `{hhmm}` is out of range"
        );
        match word {
            "daily" => Ok(Self::DailyAt { hour, minute }),
            "weekdays" => Ok(Self::WeekdaysAt { hour, minute }),
            other => anyhow::bail!("unknown schedule `{other}`"),
        }
    }
}

impl Serialize for Schedule {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackfillCfg {
    pub mode: BackfillMode,
    /// Used when `mode` is `recent`.
    pub recent_items: Option<usize>,
    pub recent_days: Option<i64>,
    pub items_per_release: usize,
    pub schedule: Schedule,
    pub order: ReleaseOrder,
    pub start_from_date: Option<DateTime<Utc>>,
    pub finish_by: Option<DateTime<Utc>>,
    pub catch_up: bool,
}

impl Default for BackfillCfg {
    fn default() -> Self {
        Self {
            mode: BackfillMode::Full,
            recent_items: None,
            recent_days: None,
            items_per_release: 1,
            schedule: Schedule::DailyAt { hour: 7, minute: 0 },
            order: ReleaseOrder::OldestFirst,
            start_from_date: None,
            finish_by: None,
            catch_up: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewItems {
    Immediate,
    Digest,
    Append,
    Ignore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FreshCfg {
    pub new_items: NewItems,
    /// HH:MM in the source timezone.
    pub digest_time: String,
    pub digest_size: usize,
}

impl Default for FreshCfg {
    fn default() -> Self {
        Self {
            new_items: NewItems::Immediate,
            digest_time: "07:00".into(),
            digest_size: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveryCfg {
    pub max_pages: usize,
    pub max_articles: usize,
    pub crawl_budget_min: Option<i64>,
    /// Keep only URLs under this path prefix. Defaults to the source URL's path.
    pub path_prefix: Option<String>,
    /// `?page={n}` style pagination for listing crawls.
    pub page_param: Option<String>,
    pub obey_robots: bool,
    pub rate_limit_ms: Option<u64>,
}

impl Default for DiscoveryCfg {
    fn default() -> Self {
        Self {
            max_pages: 500,
            max_articles: 5_000,
            crawl_budget_min: None,
            path_prefix: None,
            page_param: None,
            obey_robots: true,
            rate_limit_ms: None,
        }
    }
}

// ------------------------------------------------------------------- the traits

/// What a discoverer needs to know about the source it is crawling.
#[derive(Debug, Clone)]
pub struct SourceCtx {
    pub id: SourceId,
    pub slug: String,
    pub url: Url,
    pub discovery: DiscoveryCfg,
    pub selectors: SelectorOverrides,
}

/// Finds candidate items for a source.
#[async_trait]
pub trait Discoverer: Send + Sync {
    fn kind(&self) -> DiscoveryKind;

    /// Called once for a backfill crawl, then on every poll for fresh items.
    async fn discover(
        &self,
        ctx: &SourceCtx,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<Candidate>>;
}

/// Turns a fetched page into a clean article.
pub trait Extractor: Send + Sync {
    fn extract(&self, page: &FetchedPage, sel: &SelectorOverrides) -> Result<Extracted>;
}

/// Runs before fetch on the candidate, and again after extraction. First `Drop` wins.
pub trait ContentFilter: Send + Sync {
    fn pre_fetch(&self, c: &Candidate, cfg: &FilterCfg) -> Verdict;
    fn post_fetch(
        &self,
        c: &Candidate,
        page: &FetchedPage,
        x: &Extracted,
        cfg: &FilterCfg,
    ) -> Verdict;
}

/// One queued article, as the release policy sees it.
#[derive(Debug, Clone)]
pub struct QueuedArticle {
    pub id: ArticleId,
    pub published_at: Option<DateTime<Utc>>,
    pub discovered_order: i64,
    pub series: Option<String>,
}

/// Where a lane stands right now.
#[derive(Debug, Clone)]
pub struct LaneState {
    pub lane: Lane,
    pub last_released_at: Option<DateTime<Utc>>,
    pub timezone: chrono_tz::Tz,
    /// The tick's clock, so a policy never reads the wall clock itself.
    pub now: DateTime<Utc>,
}

/// Decides which queued articles to release at a tick.
pub trait ReleasePolicy: Send + Sync {
    fn due(&self, now: DateTime<Utc>, state: &LaneState) -> bool;
    fn pick(&self, queue: &[QueuedArticle], state: &LaneState) -> Vec<ArticleId>;
}

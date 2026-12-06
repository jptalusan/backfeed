//! The add-source form. A browser posts flat urlencoded fields, so this maps
//! them onto the nested settings structs the store wants.

use crate::core::*;
use crate::preview::PreviewRequest;
use crate::store::SourceSpec;
use anyhow::Result;
use serde::Deserialize;

/// Splits a textarea or comma-separated field into trimmed, non-empty lines.
fn list(raw: &Option<String>) -> Vec<String> {
    raw.as_deref()
        .unwrap_or_default()
        .split(['\n', ','])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn opt(raw: &Option<String>) -> Option<String> {
    raw.as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// An HTML checkbox sends nothing when it is off.
fn checked(raw: &Option<String>) -> bool {
    matches!(raw.as_deref(), Some("on" | "true" | "1"))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SourceForm {
    pub url: Option<String>,
    pub name: Option<String>,
    pub slug: Option<String>,
    pub discovery_kind: Option<String>,

    // Discovery
    pub path_prefix: Option<String>,
    pub max_articles: Option<String>,
    pub max_pages: Option<String>,
    pub page_param: Option<String>,
    pub rate_limit_ms: Option<String>,
    pub obey_robots: Option<String>,

    // Selectors
    pub link_selector: Option<String>,
    pub next_selector: Option<String>,
    pub title_selector: Option<String>,
    pub date_selector: Option<String>,
    pub content_selector: Option<String>,
    pub remove_selectors: Option<String>,
    pub series_selector: Option<String>,

    // Filters
    pub min_words: Option<String>,
    pub pdf_mode: Option<String>,
    pub blocked_domains: Option<String>,
    pub allowed_domains: Option<String>,
    pub title_exclude: Option<String>,

    // Lanes
    pub backfill_mode: Option<String>,
    pub items_per_release: Option<String>,
    pub schedule: Option<String>,
    pub order: Option<String>,
    pub catch_up: Option<String>,
    pub new_items: Option<String>,
    pub digest_time: Option<String>,
    pub digest_size: Option<String>,

    // Shared
    pub timezone: Option<String>,
    pub feed_window: Option<String>,
    pub poll_interval_min: Option<String>,
}

/// Parses a numeric field, falling back to the default when it is blank. A
/// value that is present but not a number is an error rather than a silent
/// fallback, so a typo never turns into a surprising setting.
fn number<T: std::str::FromStr>(raw: &Option<String>, field: &str, fallback: T) -> Result<T> {
    match opt(raw) {
        None => Ok(fallback),
        Some(v) => v
            .parse()
            .map_err(|_| anyhow::anyhow!("`{field}` is `{v}`, which is not a number")),
    }
}

impl SourceForm {
    pub fn discovery(&self) -> Result<DiscoveryCfg> {
        let d = DiscoveryCfg::default();
        Ok(DiscoveryCfg {
            max_pages: number(&self.max_pages, "max_pages", d.max_pages)?,
            max_articles: number(&self.max_articles, "max_articles", d.max_articles)?,
            crawl_budget_min: None,
            path_prefix: opt(&self.path_prefix),
            page_param: opt(&self.page_param),
            // A select always sends a value, so an absent field means the
            // caller never offered the choice and robots stays on.
            obey_robots: match opt(&self.obey_robots).as_deref() {
                None => true,
                Some(v) => matches!(v, "on" | "true" | "1" | "yes"),
            },
            rate_limit_ms: match opt(&self.rate_limit_ms) {
                None => None,
                Some(v) => Some(
                    v.parse()
                        .map_err(|_| anyhow::anyhow!("`rate_limit_ms` is `{v}`, not a number"))?,
                ),
            },
        })
    }

    pub fn selectors(&self) -> SelectorOverrides {
        SelectorOverrides {
            link_selector: opt(&self.link_selector),
            next_selector: opt(&self.next_selector),
            title_selector: opt(&self.title_selector),
            date_selector: opt(&self.date_selector),
            content_selector: opt(&self.content_selector),
            remove_selectors: list(&self.remove_selectors),
            series_selector: opt(&self.series_selector),
            series_url_regex: None,
        }
    }

    pub fn filters(&self) -> Result<FilterCfg> {
        let d = FilterCfg::default();
        Ok(FilterCfg {
            min_words: number(&self.min_words, "min_words", d.min_words)?,
            blocked_domains: list(&self.blocked_domains),
            allowed_domains: list(&self.allowed_domains),
            title_exclude: list(&self.title_exclude),
            pdf_mode: match opt(&self.pdf_mode).as_deref() {
                Some("block") => PdfMode::Block,
                _ => PdfMode::Link,
            },
        })
    }

    pub fn backfill(&self) -> Result<BackfillCfg> {
        let d = BackfillCfg::default();
        Ok(BackfillCfg {
            mode: match opt(&self.backfill_mode).as_deref() {
                Some("none") => BackfillMode::None,
                Some("recent") => BackfillMode::Recent,
                _ => BackfillMode::Full,
            },
            recent_items: None,
            recent_days: None,
            items_per_release: number(
                &self.items_per_release,
                "items_per_release",
                d.items_per_release,
            )?
            .max(1),
            schedule: match opt(&self.schedule) {
                None => d.schedule,
                Some(v) => v.parse()?,
            },
            order: match opt(&self.order).as_deref() {
                Some("newest_first") => ReleaseOrder::NewestFirst,
                Some("random") => ReleaseOrder::Random,
                Some("series_then_date") => ReleaseOrder::SeriesThenDate,
                _ => ReleaseOrder::OldestFirst,
            },
            start_from_date: None,
            finish_by: None,
            catch_up: checked(&self.catch_up),
        })
    }

    pub fn fresh(&self) -> Result<FreshCfg> {
        let d = FreshCfg::default();
        Ok(FreshCfg {
            new_items: match opt(&self.new_items).as_deref() {
                Some("digest") => NewItems::Digest,
                Some("append") => NewItems::Append,
                Some("ignore") => NewItems::Ignore,
                _ => NewItems::Immediate,
            },
            digest_time: opt(&self.digest_time).unwrap_or(d.digest_time),
            digest_size: number(&self.digest_size, "digest_size", d.digest_size)?.max(1),
        })
    }

    pub fn to_preview_request(&self) -> Result<PreviewRequest> {
        Ok(PreviewRequest {
            url: opt(&self.url).ok_or_else(|| anyhow::anyhow!("a URL is required"))?,
            discovery_kind: opt(&self.discovery_kind),
            discovery: self.discovery()?,
            selectors: self.selectors(),
            filters: self.filters()?,
        })
    }

    /// Builds the stored settings. `taken` is the slugs already in use, so a
    /// generated slug avoids them.
    pub fn to_spec(&self, taken: &[String]) -> Result<SourceSpec> {
        let url = opt(&self.url).ok_or_else(|| anyhow::anyhow!("a URL is required"))?;
        let name = opt(&self.name).ok_or_else(|| anyhow::anyhow!("a name is required"))?;
        let slug = match opt(&self.slug) {
            Some(s) => {
                let cleaned = crate::slug::slugify(&s);
                anyhow::ensure!(
                    !cleaned.is_empty(),
                    "`{s}` leaves nothing usable as a slug, since a slug is in the feed URL"
                );
                cleaned
            }
            None => crate::slug::generate(&name, taken),
        };
        Ok(SourceSpec {
            slug,
            name,
            url,
            discovery_kind: opt(&self.discovery_kind).filter(|k| k != "auto"),
            discovery: self.discovery()?,
            selectors: self.selectors(),
            filters: self.filters()?,
            backfill: self.backfill()?,
            fresh: self.fresh()?,
            timezone: opt(&self.timezone),
            feed_window: match opt(&self.feed_window) {
                None => None,
                Some(v) => Some(number(&Some(v), "feed_window", 30)?),
            },
            poll_interval_min: match opt(&self.poll_interval_min) {
                None => None,
                Some(v) => Some(number(&Some(v), "poll_interval_min", 360)?),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> SourceForm {
        SourceForm {
            url: Some("https://example.com/news".into()),
            name: Some("Example News".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_blank_form_keeps_every_default() {
        let f = form();
        let spec = f.to_spec(&[]).unwrap();
        assert_eq!(spec.slug, "example-news");
        assert_eq!(
            spec.discovery.max_articles,
            DiscoveryCfg::default().max_articles
        );
        assert_eq!(spec.filters.min_words, FilterCfg::default().min_words);
        assert_eq!(spec.backfill.items_per_release, 1);
        assert!(!spec.backfill.catch_up);
        assert!(spec.discovery.obey_robots);
    }

    #[test]
    fn a_number_that_is_not_a_number_is_an_error() {
        let f = SourceForm {
            min_words: Some("lots".into()),
            ..form()
        };
        let e = f.to_spec(&[]).unwrap_err().to_string();
        assert!(e.contains("min_words"), "{e}");
    }

    #[test]
    fn lists_split_on_commas_and_newlines() {
        let f = SourceForm {
            blocked_domains: Some("youtube.com, vimeo.com\n\n tiktok.com ".into()),
            ..form()
        };
        let spec = f.to_spec(&[]).unwrap();
        assert_eq!(
            spec.filters.blocked_domains,
            vec!["youtube.com", "vimeo.com", "tiktok.com"]
        );
    }

    #[test]
    fn robots_can_actually_be_turned_off() {
        // The form sends a select, so "off" arrives as a real value. An earlier
        // checkbox sent nothing when unchecked, which left the option dead.
        let off = SourceForm {
            obey_robots: Some("off".into()),
            ..form()
        };
        assert!(!off.to_spec(&[]).unwrap().discovery.obey_robots);

        let on = SourceForm {
            obey_robots: Some("on".into()),
            ..form()
        };
        assert!(on.to_spec(&[]).unwrap().discovery.obey_robots);

        // A caller that never offered the choice keeps the safe default.
        assert!(form().to_spec(&[]).unwrap().discovery.obey_robots);
    }

    #[test]
    fn an_unchecked_catch_up_box_stays_off() {
        let f = SourceForm {
            catch_up: Some("on".into()),
            ..form()
        };
        assert!(f.to_spec(&[]).unwrap().backfill.catch_up);
        assert!(!form().to_spec(&[]).unwrap().backfill.catch_up);
    }
}

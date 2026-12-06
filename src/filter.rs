//! Content filters, cheapest first. The first match decides.
//!
//! 1. title tags, 2. blocked domains, 3. URL extension, 4. Content-Type,
//! 5. what extraction found. PDFs follow `pdf_mode` instead of being dropped.

use crate::core::{
    Candidate, ContentFilter, Extracted, FetchedPage, FilterCfg, PdfMode, Verdict,
    DEFAULT_BLOCKED_DOMAINS,
};
use url::Url;

const MEDIA_EXTENSIONS: &[&str] = &[".mp4", ".webm", ".mov", ".mp3", ".m4a", ".ogg", ".flac"];

pub struct StandardFilters;

/// Lifts `[video]`-style tags off the end of a title.
pub fn title_tags(title: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut rest = title.trim();
    while rest.ends_with(']') {
        let Some(open) = rest.rfind('[') else { break };
        let tag = rest[open + 1..rest.len() - 1].trim().to_ascii_lowercase();
        if tag.is_empty() || tag.len() > 12 {
            break;
        }
        tags.push(tag);
        rest = rest[..open].trim();
    }
    tags
}

fn registrable(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    parts[parts.len() - 2..].join(".")
}

/// True when the URL's host, or its parent domain, is on `list`.
fn host_on_list(url: &Url, list: &[String], defaults: &[&str]) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let base = registrable(&host);
    let hit = list
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .chain(defaults.iter().map(|s| s.to_string()))
        .find(|d| host == *d || base == *d || host.ends_with(&format!(".{d}")));
    hit
}

fn is_pdf_url(url: &Url) -> bool {
    url.path().to_ascii_lowercase().ends_with(".pdf")
}

fn pdf_verdict(cfg: &FilterCfg, why: &str) -> Verdict {
    match cfg.pdf_mode {
        PdfMode::Link => Verdict::LinkOnly(format!("pdf: {why}")),
        PdfMode::Block => Verdict::Drop("pdf".into()),
    }
}

impl ContentFilter for StandardFilters {
    fn pre_fetch(&self, c: &Candidate, cfg: &FilterCfg) -> Verdict {
        let title = c.title.as_deref().unwrap_or_default();
        let tags = title_tags(title);

        if tags.iter().any(|t| t == "pdf") || is_pdf_url(&c.url) {
            return pdf_verdict(cfg, "title tag or .pdf URL");
        }
        for tag in ["video", "audio"] {
            if tags.iter().any(|t| t == tag) {
                return Verdict::Drop(format!("title tag: [{tag}]"));
            }
        }
        let lower_title = title.to_ascii_lowercase();
        for pattern in &cfg.title_exclude {
            let p = pattern.trim().to_ascii_lowercase();
            if !p.is_empty() && lower_title.contains(&p) {
                return Verdict::Drop(format!("title pattern: {pattern}"));
            }
        }

        // The allow list wins over both the global and the per-source blocklist.
        if host_on_list(&c.url, &cfg.allowed_domains, &[]).is_none() {
            if let Some(d) = host_on_list(&c.url, &cfg.blocked_domains, DEFAULT_BLOCKED_DOMAINS) {
                return Verdict::Drop(format!("domain: {d}"));
            }
        }

        let path = c.url.path().to_ascii_lowercase();
        if let Some(ext) = MEDIA_EXTENSIONS.iter().find(|e| path.ends_with(**e)) {
            return Verdict::Drop(format!("url extension: {ext}"));
        }

        Verdict::Keep
    }

    fn post_fetch(
        &self,
        _c: &Candidate,
        page: &FetchedPage,
        x: &Extracted,
        cfg: &FilterCfg,
    ) -> Verdict {
        if let Some(ct) = &page.content_type {
            if ct.starts_with("application/pdf") {
                return pdf_verdict(cfg, "content-type");
            }
            if ct.starts_with("video/") || ct.starts_with("audio/") {
                return Verdict::Drop(format!("content-type: {ct}"));
            }
        }
        if x.declares_video {
            return Verdict::Drop("page declares itself a video".into());
        }
        if x.word_count < cfg.min_words && x.has_media_player {
            return Verdict::Drop(format!("{} words + media embed", x.word_count));
        }
        Verdict::Keep
    }
}

/// Checks the response headers before the body is read, so a media download
/// never starts. Returns the reason when the fetch should stop.
pub fn content_type_stop(content_type: Option<&str>) -> Option<String> {
    let ct = content_type?;
    if ct.starts_with("video/") || ct.starts_with("audio/") {
        return Some(format!("content-type: {ct}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::CandidateHints;

    fn candidate(url: &str, title: &str) -> Candidate {
        Candidate {
            url: Url::parse(url).unwrap(),
            external_id: None,
            title: Some(title.to_string()),
            published_at: None,
            hints: CandidateHints::default(),
        }
    }

    #[test]
    fn pre_fetch_decides_in_the_documented_order() {
        let cfg = FilterCfg::default();
        let cases: &[(&str, &str, Verdict)] = &[
            ("https://example.com/a", "A story", Verdict::Keep),
            (
                "https://example.com/a",
                "A talk [video]",
                Verdict::Drop("title tag: [video]".into()),
            ),
            (
                "https://www.youtube.com/watch?v=1",
                "A story",
                Verdict::Drop("domain: youtube.com".into()),
            ),
            (
                "https://example.com/clip.mp4",
                "A story",
                Verdict::Drop("url extension: .mp4".into()),
            ),
            (
                "https://example.com/paper.pdf",
                "A paper",
                Verdict::LinkOnly("pdf: title tag or .pdf URL".into()),
            ),
        ];
        for (url, title, want) in cases {
            let got = StandardFilters.pre_fetch(&candidate(url, title), &cfg);
            assert_eq!(&got, want, "{url} / {title}");
        }
    }

    #[test]
    fn an_allowed_domain_beats_the_blocklist() {
        let cfg = FilterCfg {
            allowed_domains: vec!["youtube.com".into()],
            ..Default::default()
        };
        let c = candidate("https://www.youtube.com/watch?v=1", "A story");
        assert_eq!(StandardFilters.pre_fetch(&c, &cfg), Verdict::Keep);
    }

    #[test]
    fn pdf_mode_block_drops_instead_of_linking() {
        let cfg = FilterCfg {
            pdf_mode: PdfMode::Block,
            ..Default::default()
        };
        let c = candidate("https://example.com/paper.pdf", "A paper");
        assert_eq!(
            StandardFilters.pre_fetch(&c, &cfg),
            Verdict::Drop("pdf".into())
        );
    }

    #[test]
    fn post_fetch_drops_a_thin_page_with_a_player() {
        let cfg = FilterCfg::default();
        let url = Url::parse("https://example.com/a").unwrap();
        let page = FetchedPage {
            url: url.clone(),
            final_url: url,
            status: 200,
            content_type: Some("text/html".into()),
            body: String::new(),
        };
        let thin = Extracted {
            word_count: 212,
            has_media_player: true,
            ..Default::default()
        };
        assert_eq!(
            StandardFilters.post_fetch(
                &candidate("https://example.com/a", "t"),
                &page,
                &thin,
                &cfg
            ),
            Verdict::Drop("212 words + media embed".into())
        );

        let long = Extracted {
            word_count: 900,
            has_media_player: true,
            ..Default::default()
        };
        assert_eq!(
            StandardFilters.post_fetch(
                &candidate("https://example.com/a", "t"),
                &page,
                &long,
                &cfg
            ),
            Verdict::Keep
        );
    }

    #[test]
    fn title_tags_come_off_the_end() {
        assert_eq!(title_tags("A talk [video]"), vec!["video"]);
        assert_eq!(title_tags("A paper [pdf] [audio]"), vec!["audio", "pdf"]);
        assert!(title_tags("Plain title").is_empty());
    }
}

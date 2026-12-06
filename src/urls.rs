//! URL normalization, used for per-source dedupe.

use url::Url;

/// Tracking parameters dropped before a URL is compared.
const TRACKING_PREFIXES: &[&str] = &["utm_"];
const TRACKING_PARAMS: &[&str] = &[
    "fbclid", "gclid", "mc_cid", "mc_eid", "ref", "ref_src", "igshid", "yclid", "msclkid",
    "_hsenc", "_hsmi",
];

fn is_tracking(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    TRACKING_PREFIXES.iter().any(|p| k.starts_with(p)) || TRACKING_PARAMS.contains(&k.as_str())
}

/// Lowercases the host, drops the fragment and tracking parameters, drops a
/// default port, and trims one trailing slash from the path.
pub fn normalize(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);

    if let Some(host) = u.host_str() {
        let lower = host.to_ascii_lowercase();
        let _ = u.set_host(Some(&lower));
    }
    let _ = u.set_port(None);

    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !is_tracking(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        let mut sorted = kept;
        sorted.sort();
        let mut q = u.query_pairs_mut();
        q.clear();
        for (k, v) in &sorted {
            q.append_pair(k, v);
        }
        drop(q);
    }

    let path = u.path().to_string();
    if path.len() > 1 {
        if let Some(trimmed) = path.strip_suffix('/') {
            u.set_path(trimmed);
        }
    }

    u.to_string()
}

/// True when `url`'s path sits under `prefix`.
pub fn under_prefix(url: &Url, prefix: &str) -> bool {
    if prefix.is_empty() || prefix == "/" {
        return true;
    }
    let prefix = prefix.trim_end_matches('/');
    let path = url.path();
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        normalize(&Url::parse(s).unwrap())
    }

    #[test]
    fn normalizes_to_one_form() {
        let cases = [
            ("https://Example.COM/a/b/", "https://example.com/a/b"),
            (
                "https://example.com/a?utm_source=x",
                "https://example.com/a",
            ),
            ("https://example.com/a#frag", "https://example.com/a"),
            ("https://example.com:443/a", "https://example.com/a"),
            (
                "https://example.com/a?b=2&a=1",
                "https://example.com/a?a=1&b=2",
            ),
            ("https://example.com/", "https://example.com/"),
            (
                "https://example.com/a?id=7&fbclid=zz",
                "https://example.com/a?id=7",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(n(input), want, "input {input}");
        }
    }

    #[test]
    fn prefix_match_needs_a_path_boundary() {
        let u = Url::parse("https://example.com/news/story/one").unwrap();
        assert!(under_prefix(&u, "/news/story"));
        assert!(under_prefix(&u, "/news/story/"));
        assert!(!under_prefix(&u, "/news/stories"));
        assert!(under_prefix(&u, "/"));
    }
}

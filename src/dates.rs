//! Publish-date parsing. Sites disagree on format, so try the common ones.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};

const NAIVE_FORMATS: &[&str] = &[
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%dT%H:%M",
    "%Y/%m/%d %H:%M:%S",
];

const DATE_FORMATS: &[&str] = &[
    "%Y-%m-%d",
    "%Y/%m/%d",
    "%d %B %Y",
    "%B %d, %Y",
    "%b %d, %Y",
    "%d %b %Y",
];

/// Parses a date string into UTC. Date-only values land at midnight UTC.
pub fn parse(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.with_timezone(&Utc));
    }
    for f in NAIVE_FORMATS {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, f) {
            return Some(Utc.from_utc_datetime(&dt));
        }
    }
    for f in DATE_FORMATS {
        if let Ok(d) = NaiveDate::parse_from_str(s, f) {
            return Some(Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?));
        }
    }
    // A bare `2019-03-14T12:00:00+0000` style offset with no colon.
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z") {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;

    #[test]
    fn parses_the_formats_sites_use() {
        let cases = [
            "2019-03-14T09:30:00Z",
            "2019-03-14T09:30:00+00:00",
            "Thu, 14 Mar 2019 09:30:00 +0000",
            "2019-03-14 09:30:00",
            "2019-03-14",
            "2019/03/14",
            "14 March 2019",
            "March 14, 2019",
            "Mar 14, 2019",
            "2019-03-14T09:30:00+0000",
        ];
        for c in cases {
            let got = parse(c).unwrap_or_else(|| panic!("failed to parse {c}"));
            assert_eq!((got.year(), got.month(), got.day()), (2019, 3, 14), "{c}");
        }
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        for c in ["", "   ", "yesterday", "not a date"] {
            assert!(parse(c).is_none(), "{c} should not parse");
        }
    }
}

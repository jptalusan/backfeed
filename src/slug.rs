//! Slug generation. A slug is in the feed URL, so it stays stable once set.

/// Longest slug we generate, so a feed URL stays readable.
const MAX_LEN: usize = 48;

/// Turns a name into a URL-safe slug, then avoids the slugs already taken by
/// appending `-2`, `-3` and so on.
pub fn generate(name: &str, taken: &[String]) -> String {
    let base = slugify(name);
    let base = if base.is_empty() {
        "source".to_string()
    } else {
        base
    };
    if !taken.iter().any(|t| t == &base) {
        return base;
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        if !taken.iter().any(|t| t == &candidate) {
            return candidate;
        }
    }
    unreachable!("the loop returns on the first free candidate")
}

/// Lowercases, turns every run of other characters into one dash, and trims
/// dashes off both ends.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
            if out.len() >= MAX_LEN {
                break;
            }
        } else {
            pending_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugifies_the_shapes_a_name_takes() {
        let cases = [
            ("MTG Story Archive", "mtg-story-archive"),
            ("Julia Evans", "julia-evans"),
            ("  spaced  out  ", "spaced-out"),
            ("Dashes---and___underscores", "dashes-and-underscores"),
            ("Ünïcödé Name", "n-c-d-name"),
            ("!!!", "source"),
            ("", "source"),
        ];
        for (input, want) in cases {
            assert_eq!(generate(input, &[]), want, "input {input:?}");
        }
    }

    #[test]
    fn avoids_a_slug_already_taken() {
        let taken = vec!["mtg-story".to_string(), "mtg-story-2".to_string()];
        assert_eq!(generate("MTG Story", &taken), "mtg-story-3");
        assert_eq!(generate("Other", &taken), "other");
    }

    #[test]
    fn stays_short_enough_for_a_url() {
        let long = "a ".repeat(200);
        assert!(generate(&long, &[]).len() <= MAX_LEN + 1);
    }
}

//! Case-insensitive fuzzy scoring shared by the command palette and the `Go to File` picker.
//!
//! Scores are ordered so lower is better: `0` exact, `1` prefix, `2` substring,
//! `3` subsequence. `None` means the needle does not match.

/// Scores `haystack` against an already lower-cased `needle`.
pub fn score_lower(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(10);
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle.as_bytes();
        if nb.len() > hb.len() || !subsequence_ascii_ci(hb, nb) {
            return None;
        }
        if hb.len() == nb.len() && hb.eq_ignore_ascii_case(nb) {
            return Some(0);
        }
        if hb[..nb.len()].eq_ignore_ascii_case(nb) {
            return Some(1);
        }
        if contains_ascii_ci(hb, nb) {
            return Some(2);
        }
        return Some(3);
    }
    let hay = haystack.to_lowercase();
    if hay == needle {
        Some(0)
    } else if hay.starts_with(needle) {
        Some(1)
    } else if hay.contains(needle) {
        Some(2)
    } else if subsequence(&hay, needle) {
        Some(3)
    } else {
        None
    }
}

/// Returns the indices of the best `limit` labels for `query`, best first.
///
/// Ties are broken by shorter label, which keeps shallow paths above deep ones.
pub fn filter_labels<'a>(labels: impl Iterator<Item = &'a str>, query: &str, limit: usize) -> Vec<usize> {
    let needle = query.to_lowercase();
    let mut hits: Vec<(i32, usize, usize)> = Vec::new();
    for (index, label) in labels.enumerate() {
        if let Some(score) = score_lower(label, &needle) {
            hits.push((score, label.len(), index));
        }
    }
    hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    hits.truncate(limit);
    hits.into_iter().map(|(_, _, index)| index).collect()
}

fn subsequence_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let mut h_idx = 0usize;
    for &nb in needle {
        let mut found = false;
        while h_idx < haystack.len() {
            let hb = haystack[h_idx].to_ascii_lowercase();
            h_idx += 1;
            if hb == nb {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let first = needle[0];
    let end = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= end {
        if haystack[i].to_ascii_lowercase() == first && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return true;
        }
        i += 1;
    }
    false
}

fn subsequence(haystack: &str, needle: &str) -> bool {
    let mut rest = haystack.chars();
    needle.chars().all(|ch| rest.any(|next| next == ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_rank_exact_prefix_substring_subsequence() {
        assert_eq!(score_lower("main.rs", "main.rs"), Some(0));
        assert_eq!(score_lower("main.rs", "main"), Some(1));
        assert_eq!(score_lower("src/main.rs", "main"), Some(2));
        assert_eq!(score_lower("src/main.rs", "smr"), Some(3));
        assert_eq!(score_lower("src/main.rs", "xyz"), None);
        assert_eq!(score_lower("Café.md", "café"), Some(1));
    }

    #[test]
    fn filter_prefers_better_scores_then_shorter_labels() {
        let labels = ["src/deep/app.rs", "app.rs", "src/app.rs", "readme.md"];
        let hits = filter_labels(labels.iter().copied(), "app", 10);
        assert_eq!(hits, vec![1, 2, 0]);
    }
}

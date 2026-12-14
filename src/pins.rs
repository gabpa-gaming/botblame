//! Anchoring of comments, threads and pins by content plus a last-known line.
//! (Pin storage and overlap checks arrive with Milestone 5.)

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Find the 1-based start line of `anchor` (a block of lines) in `lines`.
///
/// Exact block match first (closest to `last_start` if several), then a
/// whitespace-insensitive match; `None` means the anchor is stale.
pub fn resolve_anchor(lines: &[&str], anchor: &[String], last_start: u32) -> Option<u32> {
    if anchor.is_empty() || anchor.len() > lines.len() {
        return None;
    }
    let find = |eq: &dyn Fn(&str, &str) -> bool| -> Option<u32> {
        (0..=lines.len() - anchor.len())
            .filter(|&i| anchor.iter().enumerate().all(|(k, a)| eq(lines[i + k], a)))
            .map(|i| i as u32 + 1)
            .min_by_key(|&l| l.abs_diff(last_start))
    };
    find(&|a, b| a.trim_end_matches('\r') == b.trim_end_matches('\r'))
        .or_else(|| find(&|a, b| norm(a) == norm(b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn exact_single_and_block() {
        let lines = ["fn a() {", "    x();", "}", "fn b() {", "    x();", "}"];
        assert_eq!(resolve_anchor(&lines, &a(&["fn b() {", "    x();"]), 1), Some(4));
    }

    #[test]
    fn closest_of_several() {
        let lines = ["x", "y", "x", "y", "x"];
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 1), Some(1));
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 4), Some(3));
        assert_eq!(resolve_anchor(&lines, &a(&["x"]), 5), Some(5));
    }

    #[test]
    fn whitespace_insensitive_fallback() {
        let lines = ["fn   main( ) {", "}"];
        assert_eq!(resolve_anchor(&lines, &a(&["fn main( ) {"]), 1), Some(1));
        let lines = ["\tlet  x = 1;"];
        assert_eq!(resolve_anchor(&lines, &a(&["    let x = 1;"]), 1), Some(1));
    }

    #[test]
    fn stale_when_missing_or_empty() {
        assert_eq!(resolve_anchor(&["a", "b"], &a(&["zzz"]), 1), None);
        assert_eq!(resolve_anchor(&["a"], &[], 1), None);
        assert_eq!(resolve_anchor(&["a"], &a(&["a", "b"]), 1), None);
    }

    #[test]
    fn crlf_lines_match() {
        assert_eq!(resolve_anchor(&["foo\r", "bar\r"], &a(&["bar"]), 1), Some(2));
    }
}

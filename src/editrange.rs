//! Which lines of the current file an Edit / MultiEdit / Write call will touch.
//!
//! All ranges are 1-based, inclusive, in the line numbers of the file as it is
//! *now* (before the tool runs). CRLF files are matched as if LF.

use serde_json::Value;

pub type Range = (u32, u32);

/// Number of lines in `s` (a trailing newline does not start a new line).
fn nlines(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.matches('\n').count() + usize::from(!s.ends_with('\n'))
    }
}

/// Merge overlapping and adjacent ranges.
fn merge(mut v: Vec<Range>) -> Vec<Range> {
    v.sort_unstable();
    let mut out: Vec<Range> = Vec::new();
    for r in v {
        match out.last_mut() {
            Some(last) if r.0 <= last.1 + 1 => last.1 = last.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

struct Edit {
    old: String,
    new: String,
    replace_all: bool,
}

fn parse_edit(v: &Value) -> Option<Edit> {
    Some(Edit {
        old: v["old_string"].as_str()?.replace("\r\n", "\n"),
        new: v["new_string"].as_str()?.replace("\r\n", "\n"),
        replace_all: v["replace_all"].as_bool().unwrap_or(false),
    })
}

/// Apply one edit to the working copy. `map[i]` is the original line number of
/// working line `i` (`None` for lines an earlier edit created). Returns the
/// original lines this edit touched, or `None` if `old` is not in the text.
fn apply(text: &mut String, map: &mut Vec<Option<u32>>, e: &Edit) -> Option<Vec<u32>> {
    if e.old.is_empty() {
        return None;
    }
    let mut spans: Vec<usize> = text.match_indices(&e.old).map(|(i, _)| i).collect();
    if spans.is_empty() {
        return None;
    }
    if !e.replace_all {
        spans.truncate(1);
    }
    let mut touched = Vec::new();
    // Last to first, so earlier offsets and line indices stay valid.
    for &s in spans.iter().rev() {
        let end = s + e.old.len();
        let a = text[..s].matches('\n').count();
        let mut b = text[..end - 1].matches('\n').count();
        let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
        let line_end = |from: usize| text[from..].find('\n').map_or(text.len(), |i| from + i + 1);
        let mut le = if text.as_bytes()[end - 1] == b'\n' { end } else { line_end(end) };
        let mut slice = format!("{}{}{}", &text[ls..s], e.new, &text[end..le]);
        // A replacement that doesn't end in a newline joins the following line.
        if !slice.is_empty() && !slice.ends_with('\n') && le < text.len() {
            let le2 = line_end(le);
            slice.push_str(&text[le..le2]);
            le = le2;
            b += 1;
        }
        touched.extend(map[a..=b.min(map.len() - 1)].iter().flatten().copied());
        let k = nlines(&slice);
        map.splice(a..=b.min(map.len() - 1), std::iter::repeat_n(None, k));
        text.replace_range(ls..le, &slice);
    }
    Some(touched)
}

fn ranges_of(mut lines: Vec<u32>) -> Vec<Range> {
    lines.sort_unstable();
    lines.dedup();
    merge(lines.into_iter().map(|l| (l, l)).collect())
}

fn simulate(current: &str, edits: &[Edit]) -> Vec<Range> {
    let mut text = current.replace("\r\n", "\n");
    let mut map: Vec<Option<u32>> = (1..=nlines(&text) as u32).map(Some).collect();
    let mut touched = Vec::new();
    for e in edits {
        match apply(&mut text, &mut map, e) {
            Some(t) => touched.extend(t),
            None => return vec![], // the tool call will fail as a whole
        }
    }
    ranges_of(touched)
}

/// Line ranges touched by the tool call. `current` is the file's present text
/// (`None` if it doesn't exist).
pub fn affected_ranges(tool: &str, input: &Value, current: Option<&str>) -> Vec<Range> {
    let Some(text) = current else { return vec![] };
    match tool {
        "Write" => match nlines(text) {
            0 => vec![],
            n => vec![(1, n as u32)],
        },
        "Edit" => parse_edit(input).map(|e| simulate(text, &[e])).unwrap_or_default(),
        "MultiEdit" => {
            let edits: Option<Vec<Edit>> = input["edits"].as_array().map(|a| a.iter().filter_map(parse_edit).collect());
            match edits {
                Some(e) if !e.is_empty() => simulate(text, &e),
                _ => vec![],
            }
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edit(text: &str, old: &str, new: &str, all: bool) -> Vec<Range> {
        affected_ranges("Edit", &json!({ "old_string": old, "new_string": new, "replace_all": all }), Some(text))
    }

    #[test]
    fn write_existing_whole_file_new_none() {
        assert_eq!(affected_ranges("Write", &json!({}), Some("a\nb\nc\n")), [(1, 3)]);
        assert_eq!(affected_ranges("Write", &json!({}), Some("a\nb")), [(1, 2)]);
        assert!(affected_ranges("Write", &json!({}), None).is_empty());
        assert!(affected_ranges("Write", &json!({}), Some("")).is_empty());
    }

    #[test]
    fn single_and_multi_line_old_string() {
        let t = "a\nb\nc\nd\ne\n";
        assert_eq!(edit(t, "c", "C", false), [(3, 3)]);
        assert_eq!(edit(t, "b\nc\nd", "X", false), [(2, 4)]);
        assert_eq!(edit(t, "b\nc\n", "", false), [(2, 3)]);
    }

    #[test]
    fn start_and_end_of_file() {
        let t = "first\nmid\nlast\n";
        assert_eq!(edit(t, "first", "1", false), [(1, 1)]);
        assert_eq!(edit(t, "last\n", "z\n", false), [(3, 3)]);
        assert_eq!(edit("only", "only", "x", false), [(1, 1)]);
        assert_eq!(edit("a\nb", "b", "B", false), [(2, 2)]);
    }

    #[test]
    fn first_occurrence_vs_replace_all() {
        let t = "x\ny\nx\ny\nx\n";
        assert_eq!(edit(t, "x", "z", false), [(1, 1)]);
        assert_eq!(edit(t, "x", "z", true), [(1, 1), (3, 3), (5, 5)]);
        assert_eq!(edit("x\nx\nx\n", "x", "z", true), [(1, 3)]); // adjacent ranges merge
    }

    #[test]
    fn not_found_or_empty_old_is_none() {
        assert!(edit("a\nb\n", "zzz", "y", false).is_empty());
        assert!(edit("a\nb\n", "", "y", false).is_empty());
    }

    #[test]
    fn crlf_files_match_lf_old_string() {
        let t = "one\r\ntwo\r\nthree\r\n";
        assert_eq!(edit(t, "two\nthree", "x", false), [(2, 3)]);
        assert_eq!(edit(t, "two\r\nthree", "x", false), [(2, 3)]);
        assert_eq!(affected_ranges("Write", &json!({}), Some(t)), [(1, 3)]);
    }

    #[test]
    fn partial_line_match_touches_that_line() {
        assert_eq!(edit("let a = 1;\nlet b = 2;\n", "b = 2", "b = 3", false), [(2, 2)]);
    }

    fn multi(text: &str, edits: Value) -> Vec<Range> {
        affected_ranges("MultiEdit", &json!({ "edits": edits }), Some(text))
    }

    #[test]
    fn multiedit_union_in_original_numbers() {
        let t = "a\nb\nc\nd\ne\nf\n";
        assert_eq!(
            multi(t, json!([{ "old_string": "b", "new_string": "b1\nb2\nb3" }, { "old_string": "e", "new_string": "E" }])),
            [(2, 2), (5, 5)],
            "the second edit must map back past the three lines the first one added"
        );
    }

    #[test]
    fn multiedit_later_edit_targets_text_from_earlier_one() {
        let t = "a\nb\nc\nd\n";
        // edit 2 changes text created by edit 1: only edit 1's original line counts
        assert_eq!(
            multi(t, json!([{ "old_string": "b", "new_string": "NEW" }, { "old_string": "NEW", "new_string": "NEWER" }])),
            [(2, 2)]
        );
        // replacing two lines by one, then touching the line after it
        assert_eq!(
            multi(t, json!([{ "old_string": "b\nc", "new_string": "bc" }, { "old_string": "d", "new_string": "D" }])),
            [(2, 4)]
        );
    }

    #[test]
    fn multiedit_deleting_lines_shifts_later_ranges() {
        let t = "a\nb\nc\nd\ne\n";
        assert_eq!(
            multi(t, json!([{ "old_string": "a\nb\n", "new_string": "" }, { "old_string": "e", "new_string": "E" }])),
            [(1, 2), (5, 5)]
        );
    }

    #[test]
    fn multiedit_failing_edit_fails_everything() {
        assert!(multi("a\nb\n", json!([{ "old_string": "a", "new_string": "A" }, { "old_string": "nope", "new_string": "x" }])).is_empty());
    }

    #[test]
    fn replacement_without_trailing_newline_joins_next_line() {
        // "b\n" -> "B" glues B to "c": both original lines 2 and 3 change.
        assert_eq!(edit("a\nb\nc\nd\n", "b\n", "B", false), [(2, 3)]);
    }
}

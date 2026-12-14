//! Defensive parsing of Claude Code transcripts (JSONL; the format may change).
//!
//! Observed in Claude Code 2.1.x: entries with `type` "user" / "assistant",
//! `message.content` either a string or a list of blocks, and a `promptId` on
//! user entries that equals the hook payload's `prompt_id`. Everything else
//! (attachments, api-request blobs, …) is ignored.

use serde_json::Value;

const MAX_REPLY: usize = 1500;

enum Entry {
    /// A real user prompt (not a tool result).
    Prompt { text: String, prompt_id: Option<String> },
    /// Assistant text blocks.
    Assistant(Vec<String>),
}

fn parse_entries(raw: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) || v["isMeta"].as_bool() == Some(true) {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => {
                let text = match content {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(blocks) => {
                        if blocks.iter().any(|b| b["type"] == "tool_result") {
                            None
                        } else {
                            let t: Vec<&str> =
                                blocks.iter().filter_map(|b| b["text"].as_str()).collect();
                            (!t.is_empty()).then(|| t.join("\n"))
                        }
                    }
                    _ => None,
                };
                if let Some(text) = text {
                    out.push(Entry::Prompt {
                        text,
                        prompt_id: v["promptId"].as_str().map(str::to_string),
                    });
                }
            }
            Some("assistant") => {
                let texts: Vec<String> = content
                    .as_array()
                    .map(|bs| {
                        bs.iter()
                            .filter(|b| b["type"] == "text")
                            .filter_map(|b| b["text"].as_str())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(Entry::Assistant(texts));
            }
            _ => {}
        }
    }
    out
}

/// Truncate to `max` chars at a word boundary, adding an ellipsis.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    let cut = match cut.rfind(char::is_whitespace) {
        Some(i) if i > max / 2 => &cut[..i],
        _ => &cut,
    };
    format!("{}…", cut.trim_end())
}

/// The agent's final text reply for the turn started by `prompt`.
pub fn reply_for_turn(raw: &str, prompt: &str, prompt_id: Option<&str>) -> Option<String> {
    let entries = parse_entries(raw);
    let is_prompt = |e: &Entry| matches!(e, Entry::Prompt { .. });
    let by_id = prompt_id.and_then(|id| {
        entries.iter().position(|e| matches!(e, Entry::Prompt { prompt_id: Some(p), .. } if p == id))
    });
    let start = by_id
        .or_else(|| {
            entries.iter().position(|e| matches!(e, Entry::Prompt { text, .. } if text == prompt))
        })
        .or_else(|| {
            let t = prompt.trim();
            entries.iter().position(|e| matches!(e, Entry::Prompt { text, .. } if text.trim() == t))
        })
        .or_else(|| {
            let t = prompt.trim();
            (!t.is_empty()).then_some(()).and_then(|_| {
                entries.iter().position(|e| {
                    matches!(e, Entry::Prompt { text, .. }
                        if text.trim().starts_with(t) || t.starts_with(text.trim()))
                })
            })
        })?;
    let reply = entries[start + 1..]
        .iter()
        .take_while(|e| !is_prompt(e))
        .filter_map(|e| match e {
            Entry::Assistant(t) => t.iter().rev().find(|s| !s.trim().is_empty()),
            _ => None,
        })
        .last()?;
    Some(truncate(reply.trim(), MAX_REPLY))
}

pub fn reply_from_file(path: &str, prompt: &str, prompt_id: Option<&str>) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    reply_for_turn(&raw, prompt, prompt_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../tests/fixtures/transcript_real.jsonl");
    const PROMPT: &str = "In lib.rs add fn add(a: i32, b: i32) -> i32 returning a+b. Edit only that file. Reply with one short sentence.";

    #[test]
    fn real_transcript_reply_by_text() {
        let r = reply_for_turn(REAL, PROMPT, None).unwrap();
        assert!(r.starts_with("I added `fn add"), "{r}");
    }

    #[test]
    fn real_transcript_trimmed_and_prefix_match() {
        assert!(reply_for_turn(REAL, &format!("  {PROMPT}\n"), None).is_some());
        assert!(reply_for_turn(REAL, "In lib.rs add fn add", None).is_some());
        assert!(reply_for_turn(REAL, "something else entirely", None).is_none());
    }

    #[test]
    fn match_by_prompt_id_even_if_text_differs() {
        let raw = r#"{"type":"user","promptId":"p1","message":{"role":"user","content":"hello"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi there"}]}}"#;
        assert_eq!(reply_for_turn(raw, "different", Some("p1")).unwrap(), "hi there");
    }

    #[test]
    fn stops_at_next_prompt_and_skips_tool_results_and_sidechains() {
        let raw = r#"{"type":"user","message":{"role":"user","content":"one"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working"},{"type":"tool_use","name":"Edit"}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}
{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"subagent noise"}]}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done one"}]}}
{"type":"user","message":{"role":"user","content":"two"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done two"}]}}"#;
        assert_eq!(reply_for_turn(raw, "one", None).unwrap(), "done one");
        assert_eq!(reply_for_turn(raw, "two", None).unwrap(), "done two");
    }

    #[test]
    fn broken_and_truncated_files_do_not_panic() {
        assert!(reply_for_turn("", "x", None).is_none());
        assert!(reply_for_turn("not json\n{\"type\":", "x", None).is_none());
        let cut = &REAL[..REAL.len() - 40]; // last line truncated mid-JSON
        assert!(reply_for_turn(cut, PROMPT, None).is_none());
        assert!(reply_for_turn("{\"type\":\"user\",\"message\":{\"content\":5}}\n", "x", None).is_none());
    }

    #[test]
    fn truncation_at_word_boundary() {
        let long = "word ".repeat(600);
        let t = truncate(long.trim(), 1500);
        assert!(t.chars().count() <= 1501);
        assert!(t.ends_with("word…"), "{}", &t[t.len() - 10..]);
    }
}

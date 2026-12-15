//! `@agent` marker detection, the feedback queue and threads.

use crate::store::Store;
use crate::util;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;

// ---- marker detection -------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum MarkerKind {
    /// `@agent <text>`: feedback for the agent.
    Comment,
    /// `@agent pin [reason]`: pin the block below.
    Pin,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    /// 0-based line index.
    pub line: usize,
    /// The whole line is a comment (it can be deleted entirely).
    pub whole_line: bool,
    /// Byte offset where removal starts: 0 for whole-line comments, otherwise
    /// the end of the code before a trailing comment.
    pub remove_from: usize,
    pub kind: MarkerKind,
    /// Text after `@agent` (after `pin` for pins), trimmed.
    pub text: String,
}

/// Which comment syntaxes a language has. Using the wrong set is dangerous:
/// capture deletes the comment from the buffer, so `#` in C (`#define`) or
/// `//` in Python (floor division) must never be read as a comment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Prefixes recognised at the start of a line.
    pub line: &'static [&'static str],
    /// Prefixes recognised after code on the same line.
    pub trailing: &'static [&'static str],
    /// Single-line `/* … */`.
    pub block: bool,
}

const HASH: Style = Style {
    line: &["#"],
    trailing: &["#"],
    block: false,
};
const DASH: Style = Style {
    line: &["--"],
    trailing: &["--"],
    block: false,
};
const SEMI: Style = Style {
    line: &[";"],
    trailing: &[],
    block: false,
};
/// C-family, Rust, Go, JS/TS, and the default for unknown or plain-text files.
const SLASH: Style = Style {
    line: &["//"],
    trailing: &["//"],
    block: true,
};

pub fn style_for(language_id: &str) -> Style {
    match language_id {
        "python" | "shellscript" | "sh" | "bash" | "zsh" | "fish" | "ruby" | "perl" | "yaml"
        | "toml" | "makefile" | "dockerfile" | "nix" | "r" | "powershell" | "elixir"
        | "coffeescript" | "conf" | "properties" | "gitignore" | "just" => HASH,
        "lua" | "sql" | "haskell" | "elm" | "ada" | "vhdl" => DASH,
        "lisp" | "clojure" | "scheme" | "emacs-lisp" | "commonlisp" | "asm" | "nasm" | "ini" => {
            SEMI
        }
        _ => SLASH,
    }
}

/// Find the start byte of a comment on `line`, if any: tracks `"` and `'`
/// quotes (with backslash escapes) before the prefix. Limits: no multi-line
/// strings or block comments; a lone `'` (a Rust lifetime, say) is treated as
/// a quote only if it closes on the same line.
fn comment_start(line: &str, st: Style) -> Option<(usize, bool)> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if st.line.iter().any(|p| trimmed.starts_with(p)) || (st.block && trimmed.starts_with("/*")) {
        return Some((indent, true));
    }
    let b = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if let Some(end) = raw_string_end(b, i) {
                    i = end; // skip a Rust raw string `r#"…"#` entirely
                    continue;
                }
                if c == b'"' {
                    quote = Some(c);
                } else if c == b'\'' {
                    // Only a quote if it closes later on the line.
                    let mut j = i + 1;
                    let mut closes = false;
                    while j < b.len() {
                        if b[j] == b'\\' {
                            j += 1;
                        } else if b[j] == b'\'' {
                            closes = true;
                            break;
                        }
                        j += 1;
                    }
                    if closes {
                        quote = Some(c);
                    }
                } else if st.trailing.iter().any(|p| line[i..].starts_with(p)) // @agent why? What
                // does that mean???
                    || (st.block && line[i..].starts_with("/*"))
                {
                    return Some((i, false));
                }
            }
        }
        i += 1;
    }
    None
}

/// If a Rust raw string (`r"…"`, `r#"…"#`, `br#"…"#`) starts at `i`, the index
/// just past it (or the end of the line if it doesn't close there).
fn raw_string_end(b: &[u8], i: usize) -> Option<usize> {
    if b[i] != b'r' {
        return None;
    }
    let prev_ident = |k: usize| k > 0 && (b[k - 1].is_ascii_alphanumeric() || b[k - 1] == b'_');
    if prev_ident(i) && !(b[i - 1] == b'b' && !prev_ident(i - 1)) {
        return None;
    }
    let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
    if b.get(i + 1 + hashes) != Some(&b'"') {
        return None;
    }
    let body = i + 2 + hashes;
    let close: Vec<u8> = std::iter::once(b'"')
        .chain(std::iter::repeat_n(b'#', hashes))
        .collect();
    Some(
        b[body..]
            .windows(close.len())
            .position(|w| w == close.as_slice())
            .map_or(b.len(), |p| body + p + close.len()),
    )
}

/// Text of the comment starting at `start`, with prefix and any `*/` removed.
fn comment_body(line: &str, start: usize, st: Style) -> &str {
    let rest = &line[start..];
    let rest = if let Some(r) = rest.strip_prefix("/*").filter(|_| st.block) {
        r.split("*/").next().unwrap_or(r)
    } else {
        st.line
            .iter()
            .chain(st.trailing)
            .find_map(|p| rest.strip_prefix(p))
            .unwrap_or(rest)
    };
    rest.trim()
}

/// Is `line` a comment-only line (used to skip to the anchor line)?
pub fn is_comment_line(line: &str, language_id: &str) -> bool {
    matches!(comment_start(line, style_for(language_id)), Some((_, true)))
}

pub fn find_markers(text: &str, language_id: &str) -> Vec<Marker> {
    let st = style_for(language_id);
    let mut out = Vec::new();
    for (idx, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches('\r');
        let Some((start, whole)) = comment_start(line, st) else {
            continue;
        };
        let body = comment_body(line, start, st);
        let Some(pos) = body.find("@agent") else {
            continue;
        };
        let after = &body[pos + "@agent".len()..];
        if after
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue; // `@agents`, `@agent_x`
        }
        let after = after.trim();
        let (kind, text) = match after.strip_prefix("pin") {
            Some(r) if r.is_empty() || r.starts_with(char::is_whitespace) => {
                (MarkerKind::Pin, r.trim().to_string())
            }
            _ => (MarkerKind::Comment, after.to_string()),
        };
        let remove_from = if whole {
            0
        } else {
            line[..start].trim_end().len()
        };
        out.push(Marker {
            line: idx,
            whole_line: whole,
            remove_from,
            kind,
            text,
        });
    }
    out
}

// ---- queue --------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Delivered {
    pub session: String,
    pub turn: u32,
    pub via: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct QueueItem {
    pub id: String,
    /// `comment`, `ask` or `revert`.
    pub kind: String,
    pub path: String,
    pub line: u32,
    pub anchor: String,
    pub text: String,
    #[serde(default)]
    pub context: Vec<String>,
    /// `pending` → `delivered` → `answered`.
    pub status: String,
    pub created: String,
    pub delivered: Option<Delivered>,
}

impl QueueItem {
    pub fn new(
        kind: &str,
        path: &str,
        line: u32,
        anchor: &str,
        text: &str,
        context: Vec<String>,
    ) -> Self {
        QueueItem {
            id: util::short_id(),
            kind: kind.into(),
            path: path.into(),
            line,
            anchor: anchor.into(),
            text: text.into(),
            context,
            status: "pending".into(),
            created: util::now_iso(),
            delivered: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ThreadEntry {
    pub id: String,
    pub queue_id: String,
    pub path: String,
    pub anchor: String,
    pub line: u32,
    /// `human` or `agent`.
    pub author: String,
    pub text: String,
    pub ts: String,
}

fn read_jsonl<T: for<'a> Deserialize<'a>>(path: &std::path::Path) -> Vec<T> {
    fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn append_jsonl<T: Serialize>(path: &std::path::Path, v: &T) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all((serde_json::to_string(v)? + "\n").as_bytes())?;
    Ok(())
}

fn queue_path(store: &Store) -> std::path::PathBuf {
    store.dir.join("queue.jsonl")
}

fn threads_path(store: &Store) -> std::path::PathBuf {
    store.dir.join("threads.jsonl")
}

pub fn read_queue(store: &Store) -> Vec<QueueItem> {
    read_jsonl(&queue_path(store))
}

pub fn read_threads(store: &Store) -> Vec<ThreadEntry> {
    read_jsonl(&threads_path(store))
}

fn write_queue_locked(store: &Store, items: &[QueueItem]) -> Result<()> {
    let path = queue_path(store);
    let tmp = store.dir.join(format!(".queue.tmp{}", std::process::id()));
    let body: String = items
        .iter()
        .map(|i| serde_json::to_string(i).map(|s| s + "\n"))
        .collect::<Result<_, _>>()?;
    fs::write(&tmp, body)?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn thread_entry(item: &QueueItem, author: &str, text: &str) -> ThreadEntry {
    ThreadEntry {
        id: util::short_id(),
        queue_id: item.id.clone(),
        path: item.path.clone(),
        anchor: item.anchor.clone(),
        line: item.line,
        author: author.into(),
        text: text.into(),
        ts: util::now_iso(),
    }
}

/// Queue an item (and the human's side of its thread). Skips an exact
/// duplicate that is still open. Returns whether it was added.
pub fn enqueue(store: &Store, item: QueueItem) -> Result<bool> {
    store.with_lock(|| {
        fs::create_dir_all(&store.dir)?;
        let dup = read_queue(store).iter().any(|q| {
            q.status != "answered"
                && q.kind == item.kind
                && q.path == item.path
                && q.text == item.text
                && q.anchor == item.anchor
        });
        if dup {
            return Ok(false);
        }
        append_jsonl(&queue_path(store), &item)?;
        if item.kind != "revert" {
            append_jsonl(&threads_path(store), &thread_entry(&item, "human", &item.text))?;
        }
        Ok(true)
    })
}

/// Mark all pending items delivered and return them. Caller holds the lock.
pub fn deliver_pending_locked(
    store: &Store,
    session: &str,
    turn: u32,
    via: &str,
) -> Result<Vec<QueueItem>> {
    let mut items = read_queue(store);
    let mut out = Vec::new();
    for it in items.iter_mut().filter(|i| i.status == "pending") {
        it.status = "delivered".into();
        it.delivered = Some(Delivered {
            session: session.into(),
            turn,
            via: via.into(),
        });
        out.push(it.clone());
    }
    if !out.is_empty() {
        write_queue_locked(store, &items)?;
    }
    Ok(out)
}

/// The agent's answer: add it to the thread and mark the item answered.
pub fn reply(store: &Store, id: &str, text: &str) -> Result<()> {
    store.with_lock(|| {
        let mut items = read_queue(store);
        let Some(it) = items.iter_mut().find(|i| i.id == id) else {
            bail!("no queue item with id {id}");
        };
        it.status = "answered".into();
        let entry = thread_entry(it, "agent", text);
        write_queue_locked(store, &items)?;
        append_jsonl(&threads_path(store), &entry)
    })
}

// ---- delivery message ---------------------------------------------------

pub fn format_delivery(items: &[QueueItem]) -> String {
    let mut s = String::from(
        "The user left feedback in their editor while you were working. Handle every item, then continue your task.\n",
    );
    for it in items {
        s.push('\n');
        match it.kind.as_str() {
            "revert" => s.push_str(&format!("[{}] {}\n", it.id, it.text)),
            "ask" => s.push_str(&format!(
                "[{}] question about {}:{}\n  \"{}\"\n",
                it.id, it.path, it.line, it.text
            )),
            _ => {
                s.push_str(&format!("[{}] comment on {}:{}\n", it.id, it.path, it.line));
                if !it.anchor.trim().is_empty() {
                    s.push_str(&format!("    {}\n", it.anchor.trim()));
                }
                s.push_str(&format!("  \"{}\"\n", it.text));
            }
        }
    }
    s.push_str(
        "\nRules:\n\
         - If an item only asks a question, answer it without changing code.\n\
         - If it gives an instruction, make the change.\n\
         - For every item run: botblame reply <id> \"<your short answer or what you changed>\"",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_in(lang: &str, text: &str) -> Marker {
        let m = find_markers(text, lang);
        assert_eq!(m.len(), 1, "{lang}: {text:?} -> {m:?}");
        m.into_iter().next().unwrap()
    }

    fn one(text: &str) -> Marker {
        one_in("rust", text)
    }

    fn none(lang: &str, text: &str) {
        assert!(
            find_markers(text, lang).is_empty(),
            "{lang}: {text:?} must not be a marker"
        );
    }

    #[test]
    fn comment_styles_per_language() {
        assert_eq!(one("    // @agent why unwrap?").text, "why unwrap?");
        assert_eq!(one_in("python", "# @agent use a dict").text, "use a dict");
        assert_eq!(one_in("lua", "-- @agent index this").text, "index this");
        assert_eq!(one_in("lisp", "; @agent hmm").text, "hmm");
        assert_eq!(one("/* @agent single line */").text, "single line");
        assert_eq!(one("//@agent no space").text, "no space");
        // Unknown and plain-text files use the C family syntax.
        assert_eq!(one_in("plaintext", "// @agent note").text, "note");
        assert_eq!(one_in("some-new-language", "// @agent note").text, "note");
    }

    #[test]
    fn other_languages_prefixes_are_not_comments() {
        none("rust", "# @agent no");
        none("rust", "-- @agent no");
        none("rust", "; @agent no");
        none("python", "// @agent no");
        none("python", "/* @agent no */");
        none("lua", "// @agent no");
        none("lua", "# @agent no");
        none("plaintext", "# @agent no");
    }

    #[test]
    fn code_that_looks_like_a_comment_is_never_a_marker() {
        // The comment-prefix characters of another language must not cut code.
        none(
            "rust",
            r##"assert!(find_markers(r#"let s = "// @agent nope";"#).is_empty());"##,
        );
        none("rust", r##"let a = r"// @agent in a plain raw string";"##);
        assert_eq!(
            one(r##"let a = r#"x"#; // @agent real after raw"##).text,
            "real after raw"
        );
        none(
            "rust",
            r###"let b = br#"# @agent "# "#;"###
                .replace("# @agent", "// @agent")
                .as_str(),
        );
        assert_eq!(
            one_in("c", "#define MAX 10 // @agent why 10?").remove_from,
            "#define MAX 10".len()
        );
        // Python floor division is not a comment; the real `#` comment is.
        let m = one_in("python", "x = a // b  # @agent why");
        assert_eq!(m.remove_from, "x = a // b".len());
        // JS private fields use `#`.
        let m = one_in("javascript", "this.#client.send(); // @agent why?");
        assert_eq!(m.remove_from, "this.#client.send();".len());
        none("javascript", "this.#client.send(); // plain comment");
    }

    #[test]
    fn trailing_comment_keeps_code() {
        let m = one("let x = 1;   // @agent why 1?");
        assert!(!m.whole_line);
        assert_eq!(m.remove_from, "let x = 1;".len());
        assert_eq!(m.text, "why 1?");
        assert_eq!(
            one_in("python", "x = 2  # @agent q").remove_from,
            "x = 2".len()
        );
        assert_eq!(one("call(); /* @agent q */").remove_from, "call();".len());
        // `;` is only a comment at the start of a line: it terminates statements elsewhere.
        none(
            "lisp",
            "(f x) ; @agent trailing semicolons are not captured",
        );
    }

    #[test]
    fn not_inside_strings() {
        none("rust", r#"let s = "// @agent nope";"#);
        none("python", r#"s = '# @agent nope'"#);
        none("rust", r#"let s = "a \" // @agent nope";"#);
        // a string followed by a real comment
        assert_eq!(one(r#"let s = "x"; // @agent real"#).text, "real");
        // lifetime apostrophe does not swallow the comment
        assert_eq!(
            one("fn f<'a>(x: &'a str) {} // @agent lifetimes").text,
            "lifetimes"
        );
    }

    #[test]
    fn requires_comment_and_word_boundary() {
        none("rust", "let agent = 1; @agent");
        none("rust", "// @agents are great");
        none("rust", "// mention of agent");
        assert_eq!(one("// please @agent check this").text, "check this");
    }

    #[test]
    fn pin_shortcut() {
        let m = one("// @agent pin hand tuned");
        assert_eq!(m.kind, MarkerKind::Pin);
        assert_eq!(m.text, "hand tuned");
        assert_eq!(one("// @agent pin").kind, MarkerKind::Pin);
        assert_eq!(one("// @agent pinball wizard").kind, MarkerKind::Comment);
    }

    #[test]
    fn crlf_and_line_numbers() {
        let ms = find_markers("a\r\n// @agent one\r\nb\n// @agent two", "rust");
        assert_eq!(
            ms.iter()
                .map(|m| (m.line, m.text.as_str()))
                .collect::<Vec<_>>(),
            [(1, "one"), (3, "two")]
        );
    }

    #[test]
    fn delivery_format() {
        let mut c = QueueItem::new(
            "comment",
            "src/config.rs",
            41,
            "    let text = fs::read_to_string(path).unwrap();",
            "why unwrap?? return Result instead",
            vec![],
        );
        c.id = "c7f3a1".into();
        let mut r = QueueItem::new(
            "revert",
            "src/main.rs",
            10,
            "",
            "the user REVERTED your change at src/main.rs:10-14 (turn 2). Don't reapply it unless they ask.",
            vec![],
        );
        r.id = "a91b02".into();
        let msg = format_delivery(&[c, r]);
        assert!(msg.starts_with("The user left feedback in their editor while you were working."));
        assert!(msg.contains("[c7f3a1] comment on src/config.rs:41\n    let text = fs::read_to_string(path).unwrap();\n  \"why unwrap?? return Result instead\""));
        assert!(msg.contains("[a91b02] the user REVERTED"));
        assert!(msg.contains("botblame reply <id>"));
    }
}

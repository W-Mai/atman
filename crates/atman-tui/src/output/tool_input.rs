//! The input of a tool call as key/value rows.
//!
//! The rows come from the call's input JSON, which is already parsed, and they are cut to fixed
//! caps while they are built, so a call that carries a whole file stays cheap. The layout is a pure
//! function of the rows and the width: the same function sets the card height, the fold decision
//! and the drawn lines. Values come from the model, so they lose control characters, and a field
//! that carries a credential is never drawn.

use super::{DOCUMENT_PAD, RIGHT_PAD};
use crate::history::summary::{clean_text, is_secret_key};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

/// Widest label column. A longer key is cut with an ellipsis.
const LABEL_CAP: usize = 14;
const LABEL_GAP: usize = 2;
/// Objects nested deeper than this show only their field count.
const MAX_DEPTH: usize = 2;
/// Items of an array shown under it.
const LIST_ITEMS: usize = 3;
/// Rows one value may take. A longer value ends with a count of what was cut.
const VALUE_ROWS: usize = 12;
/// Characters kept of one value when the rows are built.
const VALUE_CHARS: usize = 8192;
/// Rows built for one call.
const MAX_ROWS: usize = 200;
const HIDDEN: &str = "••••••••";
const INDENT: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Value,
    Meta,
}

/// One field, bullet or bare line, before it is laid out for a width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InputRow {
    indent: usize,
    /// The label and the width of the label column of its level.
    label: Option<(String, usize)>,
    bullet: bool,
    value: String,
    /// Characters of the value left out when the row was built.
    cut: usize,
    tone: Tone,
    note: Option<&'static str>,
}

impl InputRow {
    fn bare(value: String, tone: Tone) -> Self {
        Self {
            indent: 0,
            label: None,
            bullet: false,
            value,
            cut: 0,
            tone,
            note: None,
        }
    }

    /// A line of text with no label.
    pub(super) fn plain(value: impl Into<String>) -> Self {
        let (value, cut) = text_value(&value.into());
        Self {
            cut,
            ..Self::bare(value, Tone::Value)
        }
    }

    /// Labelled rows that share one label column.
    pub(super) fn fields(pairs: Vec<(&str, String)>) -> Vec<Self> {
        let width = pairs
            .iter()
            .map(|(label, _)| crate::width::width(label))
            .max()
            .unwrap_or(0)
            .min(LABEL_CAP);
        pairs
            .into_iter()
            .map(|(label, value)| {
                let (value, cut) = text_value(&value);
                Self {
                    label: Some((label.to_owned(), width)),
                    cut,
                    ..Self::bare(value, Tone::Value)
                }
            })
            .collect()
    }
}

fn one_line(text: &str) -> String {
    clean_text(text).replace(['\n', '\t'], " ")
}

/// The text of a value, cleaned and cut to `VALUE_CHARS`, and the number of characters cut.
fn text_value(text: &str) -> (String, usize) {
    let text = &crate::history::summary::url_safe_text(text);
    let head: String = text.chars().take(VALUE_CHARS).collect();
    let cut = text[head.len()..].chars().count();
    (clean_text(&head).replace('\t', "  "), cut)
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The rows of a call input. Objects give one row per field; nothing else gets a label.
pub(super) fn json_rows(root: &Value) -> Vec<InputRow> {
    let mut rows = Vec::new();
    match root {
        Value::Object(fields) => push_object(&mut rows, fields, 0),
        Value::Array(items) => {
            rows.push(InputRow::bare(
                count(items.len(), "item", "items"),
                Tone::Meta,
            ));
            push_items(&mut rows, items, 0);
        }
        other => rows.push(scalar_row(other)),
    }
    rows
}

/// The arguments a workflow node recorded, when they are a non-empty JSON object. Older logs hold
/// Rust Debug text instead, which is not parsed. The text is at most a few thousand characters.
pub(super) fn recorded_args(args_preview: &str) -> Option<serde_json::Map<String, Value>> {
    let text = args_preview.trim_start();
    if !text.starts_with('{') {
        return None;
    }
    match serde_json::from_str(text) {
        Ok(Value::Object(fields)) if !fields.is_empty() => Some(fields),
        _ => None,
    }
}

/// Recorded arguments as plain text for a section with no card layout: the key/value rows of the
/// tool input for JSON, the recorded text as it is for older logs. A JSON text that was cut at the
/// size limit and names a credential is not shown.
pub(super) fn recorded_args_text(args_preview: &str, width: usize) -> String {
    if let Some(fields) = recorded_args(args_preview) {
        let mut rows = Vec::new();
        push_object(&mut rows, &fields, 0);
        return layout(&rows, width)
            .into_iter()
            .map(|row| format!("{}{}{}", " ".repeat(row.indent), row.lead, row.text))
            .collect::<Vec<_>>()
            .join("\n");
    }
    if args_preview.trim_start().starts_with('{') && draft_names_secret(args_preview) {
        return "arguments hidden".into();
    }
    args_preview.to_owned()
}

/// Recorded arguments as card lines for JSON; otherwise the text to show (see
/// `recorded_args_text`).
pub(super) fn recorded_args_lines(
    args_preview: &str,
    width: usize,
) -> Result<Vec<Line<'static>>, String> {
    let Some(fields) = recorded_args(args_preview) else {
        return Err(recorded_args_text(args_preview, width));
    };
    let mut rows = Vec::new();
    push_object(&mut rows, &fields, 0);
    Ok(lines(&rows, width, Color::Reset))
}

/// Rows for arguments that are still streaming. The text may name a credential before the object
/// is complete, so it is not drawn then.
pub(super) fn draft_rows(draft: &str) -> Vec<InputRow> {
    if draft_names_secret(draft) {
        return vec![InputRow::bare(
            "arguments hidden while streaming".into(),
            Tone::Meta,
        )];
    }
    draft.lines().map(InputRow::plain).take(MAX_ROWS).collect()
}

/// True when streaming arguments contain a string that names a credential field, that is a JSON
/// string (escapes read) followed by `:`. A string that is still open at the end counts too.
// shortcut: scans the whole draft per call (the draft is capped at 16 KiB); upgrade by keeping the
// scan state on the draft when a profile shows it.
pub(super) fn draft_names_secret(draft: &str) -> bool {
    let mut chars = draft.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        if c != '"' {
            if !c.is_whitespace() {
                previous = c;
            }
            continue;
        }
        let key_position = matches!(previous, '{' | ',');
        previous = '"';
        let (mut text, mut escaped, mut closed) = (String::new(), false, false);
        while let Some(c) = chars.next() {
            match (escaped, c) {
                (true, 'u') => {
                    escaped = false;
                    // `\u005f` is `_`: the escape names the same key as the letter.
                    let hex: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_hexdigit))
                        .take(4)
                        .collect();
                    text.push(
                        u32::from_str_radix(&hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or('\u{fffd}'),
                    );
                }
                (true, c) => {
                    escaped = false;
                    text.push(c);
                }
                (false, '\\') => escaped = true,
                (false, '"') => {
                    closed = true;
                    break;
                }
                (false, c) => text.push(c),
            }
        }
        if !closed {
            return key_position && is_secret_key(&text);
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek() == Some(&':') && is_secret_key(&text) {
            return true;
        }
    }
    false
}

fn scalar_row(value: &Value) -> InputRow {
    match value {
        Value::String(text) => InputRow::plain(text),
        Value::Null => InputRow::bare("null".into(), Tone::Value),
        Value::Array(items) => InputRow::bare(
            format!("[{}]", count(items.len(), "item", "items")),
            Tone::Meta,
        ),
        Value::Object(fields) => InputRow::bare(
            format!("{{{}}}", count(fields.len(), "field", "fields")),
            Tone::Meta,
        ),
        other => InputRow::bare(other.to_string(), Tone::Value),
    }
}

fn push_object(rows: &mut Vec<InputRow>, fields: &serde_json::Map<String, Value>, depth: usize) {
    let labels: Vec<String> = fields.keys().map(|key| one_line(key)).collect();
    let width = labels
        .iter()
        .map(|label| crate::width::width(label))
        .max()
        .unwrap_or(0)
        .min(LABEL_CAP);
    for ((key, value), label) in fields.iter().zip(labels) {
        if rows.len() >= MAX_ROWS {
            rows.push(InputRow::bare("… more fields".into(), Tone::Meta));
            return;
        }
        let row = |value: String, tone: Tone| InputRow {
            indent: INDENT * depth,
            label: Some((label.clone(), width)),
            ..InputRow::bare(value, tone)
        };
        if is_secret_key(key) {
            rows.push(InputRow {
                note: Some("hidden"),
                ..row(HIDDEN.into(), Tone::Value)
            });
            continue;
        }
        match value {
            // A capability reference is a name plus two long hashes; only the name is useful.
            Value::Object(reference)
                if reference.contains_key("fingerprint")
                    && reference.get("name").is_some_and(Value::is_string) =>
            {
                let name = reference["name"].as_str().unwrap_or_default();
                rows.push(InputRow {
                    value: one_line(name),
                    ..row(String::new(), Tone::Value)
                });
            }
            Value::Array(items) => {
                rows.push(row(count(items.len(), "item", "items"), Tone::Meta));
                push_items(rows, items, depth + 1);
            }
            Value::Object(inner) if depth < MAX_DEPTH && !inner.is_empty() => {
                rows.push(row(String::new(), Tone::Meta));
                push_object(rows, inner, depth + 1);
            }
            Value::String(text) => {
                let (text, cut) = text_value(text);
                rows.push(InputRow {
                    cut,
                    ..row(text, Tone::Value)
                });
            }
            other => {
                let scalar = scalar_row(other);
                rows.push(row(scalar.value, scalar.tone));
            }
        }
    }
}

fn push_items(rows: &mut Vec<InputRow>, items: &[Value], depth: usize) {
    let bullet = |value: String, tone: Tone| InputRow {
        indent: INDENT * depth,
        bullet: true,
        ..InputRow::bare(value, tone)
    };
    for item in items.iter().take(LIST_ITEMS) {
        let scalar = scalar_row(item);
        rows.push(InputRow {
            cut: scalar.cut,
            ..bullet(scalar.value, scalar.tone)
        });
    }
    if items.len() > LIST_ITEMS {
        rows.push(bullet(
            format!("… {} more", items.len() - LIST_ITEMS),
            Tone::Meta,
        ));
    }
}

/// A value wrapped to `room` columns, one entry per row with the characters it used up. A break
/// falls at the last space that fits, else inside the word; leading spaces stay.
fn wrap(text: &str, room: usize) -> Vec<(String, usize)> {
    let room = room.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let graphemes: Vec<(&str, usize)> = crate::width::graphemes(line).collect();
        if graphemes.is_empty() {
            rows.push((String::new(), 1));
            continue;
        }
        let mut start = 0;
        while start < graphemes.len() {
            let (mut used, mut end, mut space) = (0, start, None);
            while end < graphemes.len() && used + graphemes[end].1 <= room {
                used += graphemes[end].1;
                if graphemes[end].0 == " " {
                    space = Some(end);
                }
                end += 1;
            }
            let (cut, next) = if end == graphemes.len() {
                (end, end)
            } else if let Some(space) = space.filter(|space| *space > start) {
                (space, space + 1)
            } else {
                let cut = end.max(start + 1);
                (cut, cut)
            };
            let row: String = graphemes[start..cut].iter().map(|(g, _)| *g).collect();
            let last = next >= graphemes.len();
            // The newline between two lines counts as one character of the earlier line.
            rows.push((row, next - start + usize::from(last)));
            start = next;
        }
    }
    rows
}

/// One drawn row: the lead is the label, bullet or blank space before the text.
struct Laid {
    indent: usize,
    lead: String,
    text: String,
    tone: Tone,
    note: Option<&'static str>,
}

fn layout(rows: &[InputRow], total: usize) -> Vec<Laid> {
    let mut out = Vec::new();
    for row in rows {
        let first = match &row.label {
            Some((label, width)) => format!(
                "{}{}",
                crate::width::pad_right(&crate::width::truncate(label, *width), *width),
                " ".repeat(LABEL_GAP)
            ),
            None if row.bullet => "· ".to_owned(),
            None => String::new(),
        };
        let rest = " ".repeat(crate::width::width(&first));
        let room = total.saturating_sub(row.indent + rest.len());
        let mut parts = wrap(&row.value, room);
        let marker = parts.len() > VALUE_ROWS || row.cut > 0;
        if marker {
            let keep = (VALUE_ROWS - 1).min(parts.len());
            let left_out: usize = parts.drain(keep..).map(|(_, used)| used).sum();
            parts.push((format!("… {} more chars", left_out + row.cut), 0));
        }
        let last = parts.len() - 1;
        for (index, (text, _)) in parts.into_iter().enumerate() {
            out.push(Laid {
                indent: row.indent,
                lead: if index == 0 {
                    first.clone()
                } else {
                    rest.clone()
                },
                // The count of what was cut reads as a note, not as the value.
                tone: if marker && index == last {
                    Tone::Meta
                } else {
                    row.tone
                },
                note: row.note.filter(|_| index == last),
                text,
            });
        }
    }
    out
}

/// The lines for `width` columns, every one exactly `width` wide.
pub(super) fn lines(rows: &[InputRow], width: usize, bg: Color) -> Vec<Line<'static>> {
    let t = crate::theme::theme();
    let base = Style::default().bg(bg);
    let meta = base.fg(t.work_meta_fg.into());
    let value_style = |tone: Tone| match tone {
        Tone::Value => base.fg(t.work_title_fg.into()),
        Tone::Meta => meta,
    };
    let total = width.saturating_sub(DOCUMENT_PAD.len() + RIGHT_PAD).max(1);
    layout(rows, total)
        .into_iter()
        .map(|row| {
            let mut spans = vec![
                Span::styled(DOCUMENT_PAD, base),
                Span::styled(" ".repeat(row.indent), base),
                Span::styled(row.lead, meta),
                Span::styled(row.text, value_style(row.tone)),
            ];
            if let Some(note) = row.note {
                spans.push(Span::styled(format!("{DOCUMENT_PAD}{note}"), meta));
            }
            let mut spans =
                crate::width::truncate_spans(spans, width.saturating_sub(RIGHT_PAD), Some(bg));
            let used = crate::width::spans_width(spans.iter());
            if used < width {
                spans.push(Span::styled(" ".repeat(width - used), base));
            }
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recorded_args_read_json_and_leave_old_debug_text_alone() {
        let json = r#"{"path":"a.rs","api_key":"sk-live-1"}"#;
        let text = recorded_args_text(json, 60);
        assert!(text.contains("path") && text.contains("a.rs") && text.contains(HIDDEN));
        assert!(!text.contains("sk-live-1") && !text.contains('{'));
        let debug = r#"Struct([("path", Str("a.rs"))])"#;
        assert_eq!(recorded_args_text(debug, 60), debug);
        assert!(recorded_args(debug).is_none());
        // Text cut at the size limit: shown as it is unless it names a credential.
        assert_eq!(recorded_args_text(r#"{"path":"a.r"#, 60), r#"{"path":"a.r"#);
        assert_eq!(
            recorded_args_text(r#"{"token":"abc","path":"a.r"#, 60),
            "arguments hidden"
        );
        assert!(recorded_args("{}").is_none());
    }

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn drawn(input: &Value, width: usize) -> Vec<String> {
        let lines = lines(&json_rows(input), width, Color::Reset);
        for line in &lines {
            assert_eq!(
                crate::width::spans_width(line.spans.iter()),
                width,
                "{}",
                text(line)
            );
        }
        lines.iter().map(text).collect()
    }

    #[test]
    fn fields_align_and_nested_values_indent() {
        let input = json!({
            "flow": "subagent.at@research",
            "arguments": {"task": "read it", "depth": 2, "scope": {"read": ["a", "b", "c", "d", "e"], "deep": {"x": {"y": 1}}}},
            "workspace": "auto",
        });
        for width in [60, 100] {
            let rows = drawn(&input, width).join("\n");
            assert!(rows.contains("  arguments"), "{rows}");
            assert!(rows.contains("    task   read it"), "{rows}");
            assert!(rows.contains("      read  5 items"), "{rows}");
            assert!(rows.contains("· a"), "{rows}");
            assert!(rows.contains("… 2 more"), "{rows}");
            // Depth two is the last level that opens; the next one is a field count.
            assert!(rows.contains("{1 field}"), "{rows}");
        }
    }

    #[test]
    fn credentials_are_hidden_and_capability_refs_show_only_the_name() {
        let hash = "a1b2c3d4".repeat(8);
        let input = json!({
            "spawn_token": "spawn_s3cr3t",
            "max_tokens": 200,
            "ref": {"name": "bash.spawn", "version": hash, "fingerprint": hash},
            "headers": {"Authorization": "Bearer abc", "accept": "text/plain"},
        });
        for width in [60, 100] {
            let rows = drawn(&input, width).join("\n");
            assert!(rows.contains("spawn_token  ••••••••  hidden"), "{rows}");
            assert!(rows.contains("max_tokens   200"), "{rows}");
            assert!(rows.contains("ref          bash.spawn"), "{rows}");
            assert!(rows.contains("Authorization  ••••••••  hidden"), "{rows}");
            assert!(!rows.contains("s3cr3t") && !rows.contains("a1b2") && !rows.contains("abc"));
        }
        assert!(is_secret_key("accessToken") && !is_secret_key("max_tokens"));
        // Names a review found missing; plain `key`, `author` and counts stay visible.
        for name in [
            "private_key",
            "privateKey",
            "AWS_ACCESS_KEY_ID",
            "passphrase",
            "Bearer",
            "session_id",
            "jwt",
            "auth",
            "pwd",
        ] {
            assert!(is_secret_key(name), "{name}");
        }
        for name in ["key", "author", "authority", "pwd_len", "keys", "monkey"] {
            assert!(!is_secret_key(name), "{name}");
        }
        // Streaming text that names a credential is not drawn.
        let draft = draft_rows("{\"spawn_token\": \"spawn_s3");
        assert_eq!(draft.len(), 1);
        assert!(!draft[0].value.contains("spawn_s3"));
        assert_eq!(draft_rows("{\"query\": \"bash").len(), 1);
    }

    #[test]
    fn more_credential_names_and_escaped_keys_are_hidden() {
        for name in ["ssh_key", "sshKey", "otp", "pin"] {
            assert!(is_secret_key(name), "{name}");
        }
        for name in ["pinned", "footprint", "spinner", "options"] {
            assert!(!is_secret_key(name), "{name}");
        }
        // `\u005f` is `_` and `\u0070` is `p`: the escaped key is the same key.
        for draft in [
            r#"{"api\u005fkey": "sk-123"#,
            r#"{"\u0070assword": "hunter2"#,
            r#"{"a": 1, "ssh\u005Fkey": "x"}"#,
        ] {
            assert!(draft_names_secret(draft), "{draft}");
        }
        assert!(!draft_names_secret(r#"{"na\u006de": "x"}"#));
    }

    #[test]
    fn a_url_value_hides_its_login_and_secret_query_values() {
        let rows = drawn(
            &json!({"url": "https://u:pw@x.test/a?access_token=abc123&page=2", "note": "see https://x.test/?token=zz"}),
            100,
        )
        .join("\n");
        assert!(
            rows.contains("https://x.test/a?access_token=••••••••&page=2"),
            "{rows}"
        );
        assert!(!rows.contains("abc123") && !rows.contains("pw@"), "{rows}");
        // Text that only mentions a URL is not rewritten.
        assert!(rows.contains("see https://x.test/?token=zz"), "{rows}");
    }

    #[test]
    fn draft_guard_reads_escaped_quotes_and_ignores_secret_words_in_values() {
        for draft in [
            r#"{"cmd": "say \"hi", "spawn_token": "tok_abc"#,
            r#"{"task": "fix \"x\"", "spawn_token": "tok_abc"#,
            r#"{"a": "x\"", "b": "y", "api_key": "sk-123"#,
            r#"{"a": 1, "private_key"#,
            r#"{"env": {"AWS_ACCESS_KEY_ID" : "AKIA"#,
        ] {
            assert!(draft_names_secret(draft), "{draft}");
            assert_eq!(draft_rows(draft).len(), 1, "{draft}");
            assert!(draft_rows(draft)[0].value.contains("hidden"), "{draft}");
        }
        // A value that mentions a credential word is not a credential field.
        for draft in [
            r#"{"task": "rotate the password"#,
            r#"{"task": "rotate the password", "cwd": "/tmp"#,
            r#"{"text": "say \"password\": ok"#,
        ] {
            assert!(!draft_names_secret(draft), "{draft}");
        }
    }

    #[test]
    fn long_values_wrap_under_the_value_column_and_end_with_a_count() {
        let long = "word ".repeat(400);
        let input = json!({"cmd": "ls", "task": long});
        for width in [60, 100] {
            let rows = drawn(&input, width);
            let first = rows.iter().position(|row| row.contains("task")).unwrap();
            // The label column is `task`, two spaces, so continuation rows start there.
            assert!(
                rows[first + 1].starts_with(&format!("  {}word", " ".repeat(6))),
                "{rows:?}"
            );
            assert_eq!(rows.len() - first, VALUE_ROWS, "{rows:?}");
            let last = rows.last().unwrap();
            assert!(last.contains("more chars"), "{last}");
            let left: usize = last
                .split("… ")
                .nth(1)
                .and_then(|rest| rest.split(' ').next())
                .and_then(|n| n.parse().ok())
                .unwrap();
            assert!(left > 0 && left < long.len());
        }
        // Control characters from the model never reach the screen.
        let rows = drawn(&json!({"x": "a\u{1b}[31mb\u{7}c"}), 60).join("\n");
        assert!(rows.contains("abc") && !rows.contains('\u{1b}'));
    }

    #[test]
    fn a_wide_value_and_a_tiny_width_never_overrun() {
        let rows = drawn(&json!({"path": "名".repeat(80), "k": ["x"]}), 20);
        assert!(rows.len() > 3);
        drawn(&json!({"a": {"b": {"c": {"d": 1}}}, "e": []}), 10);
    }

    #[test]
    fn empty_arrays_scalars_and_wrapped_lines_have_rows() {
        assert_eq!(json_rows(&json!("plain"))[0].value, "plain");
        assert_eq!(json_rows(&json!(null))[0].value, "null");
        let rows = drawn(&json!({"list": [], "line": "one\n\ntwo"}), 60);
        assert!(rows[0].contains("list  0 items"));
        assert_eq!(rows.len(), 4, "{rows:?}");
    }
}

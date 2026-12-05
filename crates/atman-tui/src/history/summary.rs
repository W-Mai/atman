//! Small result cards built from a tool's JSON result, off the draw path.
//!
//! Every value comes from a tool or an MCP server, so text is stripped of control characters and
//! only fields that are really present are shown.

use crate::app::{FsDetail, OutputItem, SummarySegment, SummaryTone};
use serde_json::Value;

type Row = Vec<SummarySegment>;

/// Keeps newlines and tabs, drops every other control character and terminal escape sequence
/// (`ESC [ ... final byte`, and `ESC` plus one character).
pub(crate) fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
        } else if !c.is_control() || matches!(c, '\n' | '\t') {
            out.push(c);
        }
    }
    out
}

/// True for a field name that carries a credential: `spawn_token`, `api_key`, `private_key`,
/// `Authorization`, `password`. Separators and case are ignored. `max_tokens` is a count, not a
/// secret, so a name matches `token` only when it ends with it; `auth` and `pwd` match only as the
/// whole name. A plain `key` is a memory or map key, not a credential, so it stays visible. The
/// cards show such a value as hidden.
pub(crate) fn is_secret_key(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    key.ends_with("token")
        || matches!(key.as_str(), "auth" | "pwd")
        || [
            "secret",
            "password",
            "passwd",
            "passphrase",
            "authorization",
            "apikey",
            "privatekey",
            "accesskey",
            "credential",
            "cookie",
            "bearer",
            "sessionid",
            "jwt",
        ]
        .iter()
        .any(|word| key.contains(word))
}

fn segment(text: impl Into<String>, tone: SummaryTone) -> SummarySegment {
    SummarySegment::new(text, tone)
}

fn size_label(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Decoded size of a base64 payload, without decoding it.
fn base64_len(data: &str) -> usize {
    let padding = data.bytes().rev().take_while(|b| *b == b'=').count();
    (data.len() / 4 * 3).saturating_sub(padding)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn value_label(value: &Value) -> String {
    const MAX_CHARS: usize = 200;
    match value {
        Value::String(text) => {
            let text = clean_text(text).replace('\n', " ");
            if text.chars().count() > MAX_CHARS {
                format!("{}…", text.chars().take(MAX_CHARS).collect::<String>())
            } else {
                text
            }
        }
        Value::Array(items) => format!("[{}]", plural(items.len(), "item", "items")),
        Value::Object(fields) => format!("{{{}}}", plural(fields.len(), "field", "fields")),
        other => other.to_string(),
    }
}

/// Text of the `text` blocks of an MCP result, for the error card.
pub(super) fn mcp_text(parsed: &Value) -> String {
    if let Some(text) = parsed
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        return text.to_owned();
    }
    let root = parsed
        .get("raw")
        .filter(|raw| raw.is_object())
        .unwrap_or(parsed);
    root.get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// One card for a successful MCP result: text lines, one-line labels for image, audio and
/// resource blocks, and the first level of `structuredContent`. `None` when the JSON is not an
/// MCP result (`mcp.status`, `mcp.tools` and `mcp.await` return lists or flags).
pub(super) fn mcp_card(tool: &str, parsed: &Value) -> Option<OutputItem> {
    // A wrapped result keeps the server's answer under `raw`; a raw one is the answer itself.
    let root = parsed
        .get("raw")
        .filter(|raw| raw.is_object())
        .unwrap_or(parsed);
    let blocks = root.get("content").and_then(Value::as_array);
    let structured = root.get("structuredContent");
    if blocks.is_none() && structured.is_none() {
        return None;
    }
    let meta = |text: String| segment(text, SummaryTone::Meta);
    let mut rows: Vec<Row> = Vec::new();
    for block in blocks.into_iter().flatten() {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        let text_of = |key: &str| block.get(key).and_then(Value::as_str);
        match kind {
            "text" => {
                for line in clean_text(text_of("text").unwrap_or("")).lines() {
                    rows.push(vec![segment(line, SummaryTone::Value)]);
                }
            }
            "image" | "audio" => {
                let size = text_of("data").map(base64_len).map(size_label);
                let label = text_of("mimeType").unwrap_or(kind);
                rows.push(vec![
                    meta("▣  ".into()),
                    meta(match size {
                        Some(size) => format!("{} · {size}", clean_text(label)),
                        None => clean_text(label),
                    }),
                ]);
            }
            "resource" => {
                let uri = block
                    .pointer("/resource/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                rows.push(vec![
                    meta("▤  ".into()),
                    meta(format!("resource · {}", clean_text(uri))),
                ]);
            }
            "resource_link" => {
                let name = text_of("name").or(text_of("uri")).unwrap_or("");
                rows.push(vec![
                    meta("▤  ".into()),
                    meta(format!("link · {}", clean_text(name))),
                ]);
            }
            other => rows.push(vec![meta(format!("?  {}", clean_text(other)))]),
        }
    }
    match structured {
        Some(Value::Object(fields)) => {
            rows.push(vec![
                meta("▤  ".into()),
                meta(format!(
                    "structured · {}",
                    plural(fields.len(), "field", "fields")
                )),
            ]);
            let key_width = fields
                .keys()
                .map(|key| crate::width::width(key))
                .max()
                .unwrap_or(0)
                .min(16);
            for (key, value) in fields {
                rows.push(vec![
                    meta(format!(
                        "   {}  ",
                        crate::width::pad_right(&clean_text(key), key_width)
                    )),
                    segment(value_label(value), SummaryTone::Value),
                ]);
            }
        }
        Some(other) => rows.push(vec![
            meta("▤  ".into()),
            meta(format!("structured · {}", value_label(other))),
        ]),
        None => {}
    }
    Some(OutputItem::FsDetail {
        view: FsDetail::Summary {
            glyph: "◇",
            heading: "result".into(),
            subject: String::new(),
            tone: SummaryTone::Accent,
            right: vec![meta(tool.to_owned())],
            rows,
        },
        expanded: false,
    })
}

/// Rows shown for one object or list in the generic card.
const GENERIC_ROWS: usize = 24;
/// Fields tried, in order, to name an item of a list of objects.
const ITEM_NAME_FIELDS: [&str; 9] = [
    "name", "title", "id", "handle", "path", "file", "query", "url", "message",
];
/// Fields of the generic card whose object value opens one more level, so an error such as
/// `{"code": 3, "message": "denied"}` is readable.
const OPEN_FIELDS: [&str; 4] = ["error", "message", "reason", "status"];
/// Rows one opened field adds.
const OPEN_ROWS: usize = 6;

/// A value on one line. A list of at most five plain values is written out; anything nested shows
/// only its size, so the card never grows with the tool's data.
fn inline_label(value: &Value) -> String {
    const INLINE_ITEMS: usize = 5;
    let Value::Array(items) = value else {
        return value_label(value);
    };
    let plain = |item: &Value| !matches!(item, Value::Array(_) | Value::Object(_));
    if items.is_empty() || !items.iter().all(plain) {
        return value_label(value);
    }
    let mut label = items
        .iter()
        .take(INLINE_ITEMS)
        .map(value_label)
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > INLINE_ITEMS {
        label.push_str(&format!(", … +{}", items.len() - INLINE_ITEMS));
    }
    label
}

/// The line for one item of a list: a plain value, the first name-like field of an object, or
/// the first plain field as `key: value`. A credential field never names an item.
fn item_label(item: &Value) -> String {
    let Value::Object(fields) = item else {
        return inline_label(item);
    };
    let plain = |value: &Value| !matches!(value, Value::Array(_) | Value::Object(_) | Value::Null);
    ITEM_NAME_FIELDS
        .iter()
        .find_map(|key| fields.get(*key).filter(|value| plain(value)))
        .map(value_label)
        .or_else(|| {
            fields
                .iter()
                .find(|(key, value)| plain(value) && !is_secret_key(key))
                .map(|(key, value)| format!("{}: {}", clean_text(key), value_label(value)))
        })
        .unwrap_or_else(|| value_label(item))
}

/// A key/value card for a successful result no other card claims: every tool without a card of
/// its own gets its answer in plain rows. Fields that carry a credential are shown as hidden.
/// Lists show their first items, an object shows one row per field, anything else one value.
pub(super) fn generic_card(tool: &str, parsed: &Value) -> Option<OutputItem> {
    let meta = |text: String| segment(text, SummaryTone::Meta);
    let mut rows: Vec<Row> = Vec::new();
    match parsed {
        Value::Null => return None,
        Value::Object(fields) => {
            let labels: Vec<String> = fields
                .keys()
                .map(|key| clean_text(key).replace('\n', " "))
                .collect();
            let key_width = labels
                .iter()
                .map(|label| crate::width::width(label))
                .max()
                .unwrap_or(0)
                .min(16);
            for ((key, value), label) in fields.iter().zip(labels).take(GENERIC_ROWS) {
                let mut row = vec![meta(format!(
                    "{}  ",
                    crate::width::pad_right(&label, key_width)
                ))];
                if is_secret_key(key) {
                    row.push(segment("••••••••", SummaryTone::Value));
                    row.push(meta("  hidden".into()));
                } else {
                    row.push(segment(inline_label(value), SummaryTone::Value));
                }
                rows.push(row);
                if let Value::Object(inner) = value
                    && OPEN_FIELDS.contains(&key.as_str())
                {
                    for (name, inner_value) in inner.iter().take(OPEN_ROWS) {
                        let shown = if is_secret_key(name) {
                            "••••••••".to_owned()
                        } else {
                            inline_label(inner_value)
                        };
                        rows.push(vec![
                            meta(format!("   {}  ", clean_text(name).replace('\n', " "))),
                            segment(shown, SummaryTone::Value),
                        ]);
                    }
                    if inner.len() > OPEN_ROWS {
                        rows.push(vec![meta(format!(
                            "   … {} more",
                            plural(inner.len() - OPEN_ROWS, "field", "fields")
                        ))]);
                    }
                }
            }
            if fields.len() > GENERIC_ROWS {
                rows.push(vec![meta(format!(
                    "… {} more",
                    plural(fields.len() - GENERIC_ROWS, "field", "fields")
                ))]);
            }
        }
        Value::Array(items) => {
            rows.push(vec![meta(plural(items.len(), "item", "items"))]);
            for item in items.iter().take(GENERIC_ROWS) {
                rows.push(vec![
                    meta("·  ".into()),
                    segment(item_label(item), SummaryTone::Value),
                ]);
            }
            if items.len() > GENERIC_ROWS {
                rows.push(vec![meta(format!(
                    "   … {} more",
                    items.len() - GENERIC_ROWS
                ))]);
            }
        }
        scalar => rows.push(vec![segment(value_label(scalar), SummaryTone::Value)]),
    }
    Some(OutputItem::FsDetail {
        view: FsDetail::Summary {
            glyph: "◇",
            heading: "result".into(),
            subject: String::new(),
            tone: SummaryTone::Accent,
            right: vec![meta(clean_text(tool))],
            rows,
        },
        expanded: false,
    })
}

fn duration_label(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

/// Counts from the one `test result:` line libtest prints, e.g.
/// `test result: ok. 41 passed; 3 failed; 0 ignored; ...`. A workspace run prints one line per
/// test binary and the tail may have lost earlier ones, so more than one line gives no counts.
fn cargo_counts(stdout: &str) -> Option<(u64, u64, Option<u64>)> {
    let mut lines = stdout
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("test result: "));
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let count = |label: &str| {
        line.split(';').find_map(|part| {
            let mut words = part.split_whitespace().rev();
            let name = words.next()?;
            let number = words.next()?;
            (name == label).then(|| number.parse::<u64>().ok())?
        })
    };
    Some((count("passed")?, count("failed")?, count("ignored")))
}

/// Names from `test NAME ... FAILED` lines, in order, without repeats.
fn cargo_failed_names(stdout: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in stdout.lines() {
        if let Some(name) = line
            .trim()
            .strip_prefix("test ")
            .and_then(|rest| rest.strip_suffix(" ... FAILED"))
        {
            let name = clean_text(name);
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// A card for `test.run`: exit code and duration always; counts and failed names only when the
/// cargo output tail really contains them; the command last.
pub(super) fn test_run_card(parsed: &Value) -> Option<OutputItem> {
    const MAX_NAMES: usize = 8;
    let exit = parsed.get("exit").and_then(Value::as_i64)?;
    let timed_out = parsed.get("timed_out").and_then(Value::as_bool) == Some(true);
    let failed = exit != 0 || timed_out;
    let text = |key: &str| parsed.get(key).and_then(Value::as_str).unwrap_or("");
    let tone = if failed {
        SummaryTone::Error
    } else {
        SummaryTone::Success
    };
    let meta = |text: String| segment(text, SummaryTone::Meta);
    let mut right = vec![if timed_out {
        segment("timed out", SummaryTone::Error).bold()
    } else if failed {
        segment(format!("exit {exit}"), SummaryTone::Error).bold()
    } else {
        meta(format!("exit {exit}"))
    }];
    if let Some(ms) = parsed.get("duration_ms").and_then(Value::as_i64) {
        right.push(meta(format!(" · {}", duration_label(ms))));
    }
    let mut rows: Vec<Row> = Vec::new();
    if text("framework") == "cargo" {
        let stdout = text("stdout_tail");
        if let Some((passed, failed_count, ignored)) = cargo_counts(stdout) {
            let separator = || meta("  ·  ".into());
            let mut row = vec![
                segment(format!("{passed} passed"), SummaryTone::Success),
                separator(),
                if failed_count > 0 {
                    segment(format!("{failed_count} failed"), SummaryTone::Error).bold()
                } else {
                    meta(format!("{failed_count} failed"))
                },
            ];
            if let Some(ignored) = ignored {
                row.push(separator());
                row.push(meta(format!("{ignored} ignored")));
            }
            rows.push(row);
        }
        let names = cargo_failed_names(stdout);
        for name in names.iter().take(MAX_NAMES) {
            rows.push(vec![
                segment("✗  ", SummaryTone::Error),
                segment(name.clone(), SummaryTone::Error),
            ]);
        }
        if names.len() > MAX_NAMES {
            rows.push(vec![meta(format!("   … {} more", names.len() - MAX_NAMES))]);
        }
    }
    let command = clean_text(text("cmd"));
    if !command.is_empty() {
        rows.push(vec![
            meta("$  ".into()),
            segment(command, SummaryTone::Value),
        ]);
    }
    Some(OutputItem::FsDetail {
        view: FsDetail::Summary {
            glyph: if failed { "✗" } else { "✓" },
            heading: match (failed, timed_out) {
                (_, true) => "tests timed out",
                (true, false) => "tests failed",
                (false, false) => "tests passed",
            }
            .into(),
            subject: clean_text(text("framework")),
            tone,
            right,
            rows,
        },
        expanded: false,
    })
}

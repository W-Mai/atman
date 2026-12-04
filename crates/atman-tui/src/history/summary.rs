//! Small result cards built from a tool's JSON result, off the draw path.
//!
//! Every value comes from a tool or an MCP server, so text is stripped of control characters and
//! only fields that are really present are shown.

use crate::app::{FsDetail, OutputItem, SummarySegment, SummaryTone};
use serde_json::Value;

type Row = Vec<SummarySegment>;

/// Keeps newlines and tabs, drops every other control character and terminal escape sequence
/// (`ESC [ ... final byte`, and `ESC` plus one character).
pub(super) fn clean_text(text: &str) -> String {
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

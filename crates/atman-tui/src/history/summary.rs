//! Small result cards built from a tool's JSON result, off the draw path.
//!
//! Every value comes from a tool or an MCP server, so text is stripped of control characters and
//! only fields that are really present are shown.

use crate::app::{FsDetail, OutputItem, SummarySegment, SummaryTone};
use serde_json::Value;

type Row = Vec<SummarySegment>;

mod text;
pub(super) use text::{json_text_card, text_card};

pub(crate) use atman_runtime::presentation::{clean_text, is_secret_key, url_safe_text};

fn segment(text: impl Into<String>, tone: SummaryTone) -> SummarySegment {
    SummarySegment::new(text, tone)
}

pub(crate) fn size_label(bytes: usize) -> String {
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

/// Lines kept of a long text body (push output, fetched page).
const BODY_LINES: usize = 200;

fn summary_item(
    glyph: &'static str,
    heading: impl Into<String>,
    subject: String,
    tone: SummaryTone,
    right: Vec<SummarySegment>,
    rows: Vec<Row>,
) -> OutputItem {
    OutputItem::FsDetail {
        view: FsDetail::Summary {
            glyph,
            heading: heading.into(),
            subject,
            tone,
            right,
            rows,
        },
        expanded: false,
    }
}

/// A card for results that report a failure, a warning or an answer inside a successful call:
/// `git.push`, `flow.check`, a failing `web.fetch`, `hunk.apply` and `form.ask`. `None` for any
/// other tool, or a result of another shape. Which results count as failed for the call row is
/// decided by `atman_runtime::tools::result_shape::tool_result_failed`, not here.
pub(super) fn result_card(tool: &str, input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    match tool {
        "git.push" => git_push_card(parsed),
        "flow.check" => flow_check_card(parsed),
        "web.fetch" => web_fetch_failed_card(input, parsed),
        "hunk.apply" => hunk_apply_card(parsed),
        "form.ask" => form_ask_card(input, parsed),
        "preview.push" => preview_push_card(input, parsed),
        "flow.crystallize" => flow_crystallize_card(input, parsed),
        "workspace.offload" => workspace_offload_card(input, parsed),
        "watch" => watch_card(input, parsed),
        "watcher.list" => watcher_list_card(parsed),
        _ => None,
    }
}

fn preview_push_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    if parsed.get("status").and_then(Value::as_str) != Some("ok") {
        return None;
    }
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .map(clean_text)
            .unwrap_or_default()
    };
    let topic_id = text("topic_id");
    let block_id = text("block_id");
    let kind = text("kind");
    let title = {
        let from_res = text("title");
        if !from_res.is_empty() {
            from_res
        } else {
            input
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .map(clean_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| topic_id.clone())
        }
    };
    let actions: Vec<String> = parsed
        .get("actions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(clean_text)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let interactive =
        parsed.get("interactive").and_then(Value::as_bool) == Some(true) || !actions.is_empty();
    let web_ui_url = {
        let direct = text("web_ui_url");
        if !direct.is_empty() {
            direct
        } else {
            let fallback = text("url");
            if fallback.starts_with("http://") || fallback.starts_with("https://") {
                fallback
            } else {
                String::new()
            }
        }
    };

    let mut right = Vec::new();
    if !kind.is_empty() {
        right.push(segment(kind, SummaryTone::Meta));
    }
    if interactive {
        if !right.is_empty() {
            right.push(segment(" · ", SummaryTone::Meta));
        }
        right.push(segment("interactive", SummaryTone::Accent).bold());
    }

    let mut rows: Vec<Row> = Vec::new();
    if !topic_id.is_empty() || !block_id.is_empty() {
        let mut row = vec![segment("topic    ", SummaryTone::Meta)];
        let ref_text = match (topic_id.is_empty(), block_id.is_empty()) {
            (false, false) => format!("{topic_id} · {block_id}"),
            (false, true) => topic_id,
            (true, false) => block_id,
            (true, true) => String::new(),
        };
        row.push(segment(ref_text, SummaryTone::Value));
        rows.push(row);
    }
    if interactive {
        let mut row = vec![segment("actions  ", SummaryTone::Meta)];
        if !actions.is_empty() {
            let mut joined = actions
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            if actions.len() > 5 {
                joined.push_str(&format!(", … +{}", actions.len() - 5));
            }
            row.push(segment(joined, SummaryTone::Value));
            row.push(segment("  ·  ", SummaryTone::Meta));
        }
        row.push(segment("run :interact", SummaryTone::Accent).bold());
        rows.push(row);
    }
    if !web_ui_url.is_empty() {
        rows.push(vec![
            segment("web ui   ", SummaryTone::Meta),
            segment(url_safe_text(&web_ui_url), SummaryTone::Value),
        ]);
    }
    if let Some(warnings) = parsed.get("warnings").and_then(Value::as_array) {
        for warning in warnings.iter().filter_map(Value::as_str).take(3) {
            rows.push(vec![
                segment("⚠  ", SummaryTone::Warn),
                segment(clean_text(warning).replace('\n', " "), SummaryTone::Warn),
            ]);
        }
    }

    Some(summary_item(
        "▣",
        "preview",
        title,
        SummaryTone::Accent,
        right,
        rows,
    ))
}

fn flow_crystallize_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let status = parsed.get("status").and_then(Value::as_str)?;
    if !matches!(status, "dry_run" | "installed") {
        return None;
    }
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
            .unwrap_or_default()
    };
    let name = {
        let from_res = text("name");
        if !from_res.is_empty() {
            from_res
        } else {
            input
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
                .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
                .unwrap_or_default()
        }
    };
    let subject = if name.is_empty() {
        String::new()
    } else {
        format!("/{}", name.trim_start_matches('/'))
    };
    let scope = text("scope");
    let path = text("path");
    let already_exists = parsed.get("already_exists").and_then(Value::as_bool) == Some(true);
    let effective_steps = parsed
        .get("effective_steps")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let dead_ends = parsed
        .get("avoided_dead_ends")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let confessions = parsed
        .get("confessions_guarded")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let redacted = parsed
        .get("redacted_hits")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;

    let installed = status == "installed";
    let custom_source_only =
        effective_steps == 0 && dead_ends == 0 && confessions == 0 && redacted == 0;
    let mut right = vec![
        segment(
            if installed { "installed" } else { "dry_run" },
            if installed {
                SummaryTone::Success
            } else {
                SummaryTone::Accent
            },
        )
        .bold(),
    ];
    if !scope.is_empty() {
        right.push(segment(" · ", SummaryTone::Meta));
        right.push(segment(scope, SummaryTone::Meta));
    }
    if custom_source_only {
        right.push(segment(" · ", SummaryTone::Meta));
        right.push(segment("custom source", SummaryTone::Meta));
    }
    if !installed && already_exists {
        right.push(segment(" · ", SummaryTone::Meta));
        right.push(segment("exists", SummaryTone::Warn));
    }

    let mut rows: Vec<Row> = Vec::new();
    if !path.is_empty() {
        rows.push(vec![
            segment("path     ", SummaryTone::Meta),
            segment(path, SummaryTone::Value),
        ]);
    }
    if !custom_source_only {
        let mut stats_row = vec![
            segment("summary  ", SummaryTone::Meta),
            segment(
                plural(effective_steps, "step", "steps"),
                if effective_steps > 0 {
                    SummaryTone::Success
                } else {
                    SummaryTone::Meta
                },
            ),
            segment(" · ", SummaryTone::Meta),
            segment(format!("{dead_ends} pruned"), SummaryTone::Meta),
            segment(" · ", SummaryTone::Meta),
            segment(
                plural(confessions, "confession", "confessions"),
                if confessions > 0 {
                    SummaryTone::Accent
                } else {
                    SummaryTone::Meta
                },
            ),
        ];
        if redacted > 0 {
            stats_row.push(segment(" · ", SummaryTone::Meta));
            stats_row.push(segment(format!("{redacted} redacted"), SummaryTone::Warn));
        }
        rows.push(stats_row);
    }

    if let Some(warnings) = parsed.get("warnings").and_then(Value::as_array) {
        let valid_warnings: Vec<String> = warnings
            .iter()
            .filter_map(Value::as_str)
            .map(|w| clean_text(w).replace('\n', " "))
            .filter(|w| !w.is_empty())
            .collect();
        for warning in valid_warnings.iter().take(4) {
            rows.push(vec![
                segment("⚠  ", SummaryTone::Warn),
                segment(warning.clone(), SummaryTone::Warn),
            ]);
        }
        if valid_warnings.len() > 4 {
            rows.push(vec![segment(
                format!("… +{} more warnings", valid_warnings.len() - 4),
                SummaryTone::Meta,
            )]);
        }
    }

    let source = clean_text(parsed.get("source").and_then(Value::as_str).unwrap_or(""));
    if !source.is_empty() {
        const EXCERPT_LINES: usize = 16;
        const MAX_CODE_LINE_CHARS: usize = 200;
        let all_lines: Vec<&str> = source.lines().collect();
        rows.push(vec![
            segment("source   ", SummaryTone::Meta),
            segment(".at", SummaryTone::Accent),
        ]);
        for line in all_lines.iter().take(EXCERPT_LINES) {
            let trimmed = line.trim_end().replace('\t', "  ");
            let bounded_line = if trimmed.chars().count() > MAX_CODE_LINE_CHARS {
                format!(
                    "{}…",
                    trimmed
                        .chars()
                        .take(MAX_CODE_LINE_CHARS)
                        .collect::<String>()
                )
            } else {
                trimmed
            };
            let tone = if bounded_line.trim_start().starts_with("//") {
                SummaryTone::Meta
            } else {
                SummaryTone::Value
            };
            rows.push(vec![segment(format!("  {bounded_line}"), tone)]);
        }
        if all_lines.len() > EXCERPT_LINES {
            let left = all_lines.len() - EXCERPT_LINES;
            rows.push(vec![segment(
                format!(
                    "  … {left} more {}",
                    if left == 1 { "line" } else { "lines" }
                ),
                SummaryTone::Meta,
            )]);
        }
    }

    Some(if installed {
        summary_item(
            "✓",
            "crystallized",
            subject,
            SummaryTone::Success,
            right,
            rows,
        )
    } else {
        summary_item(
            "◇",
            "crystallize draft",
            subject,
            SummaryTone::Accent,
            right,
            rows,
        )
    })
}

fn append_bounded_stream_rows(
    rows: &mut Vec<Row>,
    label: &str,
    label_tone: SummaryTone,
    line_tone: SummaryTone,
    raw: &str,
) {
    const MAX_STREAM_LINES: usize = 12;
    const HEAD_LINES: usize = 4;
    const TAIL_LINES: usize = MAX_STREAM_LINES - HEAD_LINES;
    const MAX_LINE_CHARS: usize = 200;

    let cleaned = clean_text(raw);
    let trimmed = cleaned.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return;
    }
    let all_lines: Vec<&str> = trimmed.lines().collect();
    rows.push(vec![segment(label, label_tone)]);
    let format_line = |line: &str| {
        let normalized = line.trim_end().replace('\t', "  ");
        if normalized.chars().count() > MAX_LINE_CHARS {
            format!(
                "  {}…",
                normalized.chars().take(MAX_LINE_CHARS).collect::<String>()
            )
        } else {
            format!("  {normalized}")
        }
    };
    if all_lines.len() <= MAX_STREAM_LINES {
        for line in all_lines {
            rows.push(vec![segment(format_line(line), line_tone)]);
        }
    } else {
        for line in all_lines.iter().take(HEAD_LINES) {
            rows.push(vec![segment(format_line(line), line_tone)]);
        }
        let omitted = all_lines.len() - HEAD_LINES - TAIL_LINES;
        rows.push(vec![segment(
            format!(
                "  … {omitted} {} omitted …",
                if omitted == 1 { "line" } else { "lines" }
            ),
            SummaryTone::Meta,
        )]);
        for line in all_lines.iter().skip(all_lines.len() - TAIL_LINES) {
            rows.push(vec![segment(format_line(line), line_tone)]);
        }
    }
}

pub(super) fn workspace_offload_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let host = parsed
        .get("host")
        .and_then(Value::as_str)
        .or_else(|| input.and_then(|v| v.get("host")).and_then(Value::as_str))
        .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
        .filter(|s| !s.is_empty())?;
    if parsed.get("exit_code").is_none()
        && parsed.get("timed_out").is_none()
        && parsed.get("duration_ms").is_none()
    {
        return None;
    }

    let timed_out = parsed.get("timed_out").and_then(Value::as_bool) == Some(true);
    let exit_code = parsed.get("exit_code").and_then(Value::as_i64);
    let failed = timed_out || exit_code.is_some_and(|code| code != 0);
    let reused_receipt = parsed.get("reused_receipt").and_then(Value::as_bool) == Some(true);
    let tone = if failed {
        SummaryTone::Error
    } else {
        SummaryTone::Success
    };

    let mut right = vec![if timed_out {
        segment("timed out", SummaryTone::Error).bold()
    } else if let Some(0) = exit_code {
        segment("ok", SummaryTone::Success).bold()
    } else if let Some(code) = exit_code {
        segment(format!("exit {code}"), SummaryTone::Error).bold()
    } else {
        segment("exit ?", SummaryTone::Warn).bold()
    }];
    if let Some(ms) = parsed.get("duration_ms").and_then(Value::as_i64) {
        right.push(segment(
            format!(" · {}", duration_label(ms)),
            SummaryTone::Meta,
        ));
    }
    if reused_receipt {
        right.push(segment(" · cached receipt", SummaryTone::Meta));
    }

    let mut rows: Vec<Row> = Vec::new();
    let command = input
        .and_then(|v| v.get("command"))
        .and_then(Value::as_str)
        .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
        .unwrap_or_default();
    let cwd_rel = input
        .and_then(|v| v.get("cwd_rel"))
        .and_then(Value::as_str)
        .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
        .unwrap_or_default();
    if !command.is_empty() {
        let mut cmd_row = vec![
            segment("$  ", SummaryTone::Meta),
            segment(command, SummaryTone::Value),
        ];
        if !cwd_rel.is_empty() {
            cmd_row.push(segment(format!("  (in {cwd_rel})"), SummaryTone::Meta));
        }
        rows.push(cmd_row);
    }

    if let Some(total) = parsed.get("synced_files_total").and_then(Value::as_u64) {
        let uploaded = parsed
            .get("uploaded_delta_blobs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cached = total.saturating_sub(uploaded);
        let excluded_count = parsed
            .get("excluded_sensitive_paths")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let mut sync_row = vec![
            segment("sync     ", SummaryTone::Meta),
            segment(plural(total as usize, "file", "files"), SummaryTone::Value),
            segment(" · ", SummaryTone::Meta),
            segment(format!("{uploaded} uploaded"), SummaryTone::Accent),
            segment(" · ", SummaryTone::Meta),
            segment(format!("{cached} cached"), SummaryTone::Meta),
        ];
        if excluded_count > 0 {
            sync_row.push(segment(" · ", SummaryTone::Meta));
            sync_row.push(segment(
                format!("{excluded_count} sensitive excluded"),
                SummaryTone::Warn,
            ));
        }
        rows.push(sync_row);
    }

    if let Some(artifacts) = parsed.get("pulled_artifacts").and_then(Value::as_array)
        && !artifacts.is_empty()
    {
        const MAX_ARTIFACTS: usize = 5;
        for (idx, artifact) in artifacts.iter().take(MAX_ARTIFACTS).enumerate() {
            let rel = artifact
                .get("rel_path")
                .and_then(Value::as_str)
                .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
                .unwrap_or_default();
            let local_path = artifact
                .get("local_path")
                .and_then(Value::as_str)
                .map(|s| clean_text(s).replace(['\n', '\r', '\t'], " "))
                .unwrap_or_default();
            let size = artifact
                .get("size")
                .and_then(Value::as_u64)
                .map(|n| size_label(n as usize));
            let prefix = if idx == 0 { "artifacts " } else { "          " };
            let mut row = vec![segment(prefix, SummaryTone::Meta)];
            if !rel.is_empty() {
                row.push(segment(rel, SummaryTone::Value));
            }
            if let Some(sz) = size {
                row.push(segment(format!(" ({sz})"), SummaryTone::Meta));
            }
            if !local_path.is_empty() {
                row.push(segment(format!(" → {local_path}"), SummaryTone::Meta));
            }
            rows.push(row);
        }
        if artifacts.len() > MAX_ARTIFACTS {
            rows.push(vec![segment(
                format!(
                    "          … +{} more artifacts",
                    artifacts.len() - MAX_ARTIFACTS
                ),
                SummaryTone::Meta,
            )]);
        }
    }

    if let Some(warnings) = parsed.get("artifact_warnings").and_then(Value::as_array) {
        let clean_warnings: Vec<String> = warnings
            .iter()
            .filter_map(Value::as_str)
            .map(|w| clean_text(w).replace(['\n', '\r', '\t'], " "))
            .filter(|w| !w.is_empty())
            .collect();
        for warning in clean_warnings.iter().take(4) {
            rows.push(vec![
                segment("⚠  ", SummaryTone::Warn),
                segment(warning.clone(), SummaryTone::Warn),
            ]);
        }
        if clean_warnings.len() > 4 {
            rows.push(vec![segment(
                format!("… +{} more warnings", clean_warnings.len() - 4),
                SummaryTone::Meta,
            )]);
        }
    }

    if let Some(stdout) = parsed.get("stdout").and_then(Value::as_str) {
        append_bounded_stream_rows(
            &mut rows,
            "stdout",
            SummaryTone::Meta,
            SummaryTone::Value,
            stdout,
        );
    }
    if let Some(stderr) = parsed.get("stderr").and_then(Value::as_str) {
        append_bounded_stream_rows(
            &mut rows,
            "stderr",
            if failed {
                SummaryTone::Error
            } else {
                SummaryTone::Warn
            },
            if failed {
                SummaryTone::Error
            } else {
                SummaryTone::Meta
            },
            stderr,
        );
    }

    Some(summary_item(
        if failed { "✗" } else { "✓" },
        "offload",
        format!("@{host}"),
        tone,
        right,
        rows,
    ))
}

/// The line tone of git's push output: `error:`/`fatal:`/rejected refs are errors, `hint:` is dim.
fn push_line_tone(line: &str) -> SummaryTone {
    let line = line.trim_start();
    if line.starts_with("error:") || line.starts_with("fatal:") || line.contains("[rejected]") {
        SummaryTone::Error
    } else if line.starts_with("hint:") || line.starts_with("remote:") {
        SummaryTone::Meta
    } else {
        SummaryTone::Value
    }
}

fn git_push_card(parsed: &Value) -> Option<OutputItem> {
    let ok = parsed.get("ok").and_then(Value::as_bool)?;
    let text = |key: &str| clean_text(parsed.get(key).and_then(Value::as_str).unwrap_or(""));
    let (remote, branch) = (text("remote"), text("branch"));
    let subject = match (remote.is_empty(), branch.is_empty()) {
        (false, false) => format!("{remote}/{branch}"),
        (false, true) => remote,
        (true, _) => branch,
    };
    let output = text("output");
    let mut rows: Vec<Row> = output
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .take(BODY_LINES)
        .map(|line| {
            let tone = if ok {
                SummaryTone::Meta
            } else {
                push_line_tone(line)
            };
            vec![segment(line, tone)]
        })
        .collect();
    if rows.is_empty() {
        rows.push(vec![segment("(no output)", SummaryTone::Meta)]);
    }
    let right = if parsed.get("force_with_lease").and_then(Value::as_bool) == Some(true) {
        vec![segment("force-with-lease", SummaryTone::Warn)]
    } else {
        Vec::new()
    };
    Some(if ok {
        summary_item("✓", "pushed", subject, SummaryTone::Success, right, rows)
    } else {
        summary_item("✗", "push failed", subject, SummaryTone::Error, right, rows)
    })
}

fn flow_check_card(parsed: &Value) -> Option<OutputItem> {
    let valid = parsed.get("valid").and_then(Value::as_bool)?;
    let list = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let (errors, warnings) = (list("errors"), list("warnings"));
    let mut rows: Vec<Row> = Vec::new();
    for (items, mark, tone) in [
        (errors, "✗  ", SummaryTone::Error),
        (warnings, "⚠  ", SummaryTone::Warn),
    ] {
        for item in items.iter().take(BODY_LINES / 2) {
            let field = |key: &str| clean_text(item.get(key).and_then(Value::as_str).unwrap_or(""));
            rows.push(vec![
                segment(mark, tone),
                segment(field("message").replace('\n', " "), tone),
            ]);
            let (kind, flow) = (field("kind"), field("flow"));
            let place = [kind, flow]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            if !place.is_empty() {
                rows.push(vec![segment(format!("   {place}"), SummaryTone::Meta)]);
            }
        }
    }
    if rows.is_empty() {
        rows.push(vec![segment("no errors or warnings", SummaryTone::Meta)]);
    }
    let count = |n: usize, one: &str, many: &str, tone: SummaryTone| {
        if n == 0 {
            segment(plural(n, one, many), SummaryTone::Meta)
        } else {
            segment(plural(n, one, many), tone)
        }
    };
    let right = vec![
        count(errors.len(), "error", "errors", SummaryTone::Error),
        segment(" · ", SummaryTone::Meta),
        count(warnings.len(), "warning", "warnings", SummaryTone::Warn),
    ];
    Some(if valid {
        summary_item(
            "✓",
            "flow valid",
            String::new(),
            SummaryTone::Success,
            right,
            rows,
        )
    } else {
        summary_item(
            "✗",
            "flow invalid",
            String::new(),
            SummaryTone::Error,
            right,
            rows,
        )
    })
}

/// A card for a fetch that came back with an HTTP error status; the body usually says why.
/// Successful fetches keep the generic card.
fn web_fetch_failed_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let status = parsed.get("status").and_then(Value::as_i64)?;
    if status < 400 {
        return None;
    }
    let url = input
        .and_then(|input| input.get("url"))
        .and_then(Value::as_str)
        .map(|url| url_safe_text(&clean_text(url)))
        .unwrap_or_default();
    let mut right = Vec::new();
    if let Some(kind) = parsed.get("content_type").and_then(Value::as_str) {
        right.push(segment(clean_text(kind), SummaryTone::Meta));
    }
    if parsed.get("truncated").and_then(Value::as_bool) == Some(true) {
        right.push(segment(" · truncated", SummaryTone::Meta));
    }
    let body = clean_text(parsed.get("body").and_then(Value::as_str).unwrap_or(""));
    let mut rows: Vec<Row> = body
        .lines()
        .map(str::trim_end)
        .take(BODY_LINES)
        .map(|line| vec![segment(line, SummaryTone::Value)])
        .collect();
    if rows.iter().all(|row| row[0].text.is_empty()) {
        rows = vec![vec![segment("(empty body)", SummaryTone::Meta)]];
    }
    Some(summary_item(
        "✗",
        format!("fetch {status}"),
        url,
        SummaryTone::Error,
        right,
        rows,
    ))
}

/// Hunk ids as `1, 2, 3`, cut after a few.
fn hunk_ids(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|ids| ids.iter().map(|id| id.to_string()).collect())
        .unwrap_or_default()
}

fn hunk_apply_card(parsed: &Value) -> Option<OutputItem> {
    parsed.get("applied_hunks")?.as_array()?;
    let applied = hunk_ids(parsed.get("applied_hunks"));
    let skipped = hunk_ids(parsed.get("skipped_hunks"));
    let total = parsed
        .get("total_hunks")
        .and_then(Value::as_u64)
        .map_or(applied.len() + skipped.len(), |total| total as usize);
    let path = parsed
        .get("path")
        .and_then(Value::as_str)
        .map(clean_text)
        .unwrap_or_default();
    let list = |ids: &[String]| {
        let mut text = ids.iter().take(12).cloned().collect::<Vec<_>>().join(", ");
        if ids.len() > 12 {
            text.push_str(&format!(", … +{}", ids.len() - 12));
        }
        text
    };
    let mut rows: Vec<Row> = Vec::new();
    if !applied.is_empty() {
        rows.push(vec![
            segment("applied  ", SummaryTone::Meta),
            segment(list(&applied), SummaryTone::Success),
        ]);
    }
    if !skipped.is_empty() {
        rows.push(vec![
            segment("skipped  ", SummaryTone::Meta),
            segment(list(&skipped), SummaryTone::Warn),
        ]);
    }
    let right = vec![segment(
        format!("{} of {}", applied.len(), plural(total, "hunk", "hunks")),
        SummaryTone::Meta,
    )];
    Some(if applied.is_empty() {
        summary_item("⚠", "nothing applied", path, SummaryTone::Warn, right, rows)
    } else if skipped.is_empty() {
        summary_item("✓", "applied", path, SummaryTone::Success, right, rows)
    } else {
        summary_item("⚠", "applied", path, SummaryTone::Warn, right, rows)
    })
}

/// True when a form prompt asks for a credential.
fn asks_for_secret(prompt: &str) -> bool {
    let prompt: String = prompt.to_lowercase();
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "api key",
        "api-key",
        "apikey",
    ]
    .iter()
    .any(|word| prompt.contains(word))
}

/// The text of one `form.ask` answer, and whether the user cancelled it.
fn form_answer(answer: &Value) -> (String, bool) {
    let text = |key: &str| clean_text(answer.get(key).and_then(Value::as_str).unwrap_or(""));
    match answer.get("kind").and_then(Value::as_str) {
        Some("confirmed") => (
            if answer.get("value").and_then(Value::as_bool) == Some(true) {
                "yes".into()
            } else {
                "no".into()
            },
            false,
        ),
        Some("selected") => (text("label"), false),
        Some("multi_selected") => (
            answer
                .get("labels")
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(clean_text)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default(),
            false,
        ),
        Some("text_entered") => (text("text"), false),
        _ => ("cancelled".into(), true),
    }
}

/// The answer to `form.ask`. Prompts come from the call input by position (`questions`, or the
/// single `prompt`); an answer without a known prompt is shown alone.
fn form_ask_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let kind = parsed.get("kind").and_then(Value::as_str)?;
    let answers: Vec<&Value> = if kind == "submitted" {
        parsed.get("answers")?.as_array()?.iter().collect()
    } else {
        vec![parsed]
    };
    let prompts: Vec<String> = match input.and_then(|input| input.get("questions")) {
        Some(Value::Array(questions)) => questions
            .iter()
            .map(|q| clean_text(q.get("prompt").and_then(Value::as_str).unwrap_or("")))
            .collect(),
        _ => vec![clean_text(
            input
                .and_then(|input| input.get("prompt"))
                .and_then(Value::as_str)
                .unwrap_or(""),
        )],
    };
    let mut rows: Vec<Row> = Vec::new();
    let mut cancelled = 0;
    for (index, answer) in answers.iter().enumerate().take(BODY_LINES / 2) {
        let (text, was_cancelled) = form_answer(answer);
        // The form has no secret kind: a typed answer to a credential prompt is not drawn.
        let asks_secret = prompts
            .get(index)
            .is_some_and(|prompt| asks_for_secret(prompt));
        let hide =
            asks_secret && answer.get("kind").and_then(Value::as_str) == Some("text_entered");
        cancelled += usize::from(was_cancelled);
        if let Some(prompt) = prompts.get(index).filter(|prompt| !prompt.is_empty()) {
            rows.push(vec![segment(prompt.replace('\n', " "), SummaryTone::Meta)]);
        }
        let tone = if was_cancelled {
            SummaryTone::Warn
        } else {
            SummaryTone::Value
        };
        let mut row = vec![segment("→  ", SummaryTone::Meta)];
        if hide {
            row.push(segment("••••••••", tone));
            row.push(segment("  hidden", SummaryTone::Meta));
        } else {
            row.push(segment(text.replace('\n', " "), tone));
        }
        rows.push(row);
    }
    Some(if !answers.is_empty() && cancelled == answers.len() {
        summary_item(
            "⊘",
            "cancelled",
            String::new(),
            SummaryTone::Warn,
            Vec::new(),
            rows,
        )
    } else {
        summary_item(
            "◇",
            "answered",
            String::new(),
            SummaryTone::Accent,
            Vec::new(),
            rows,
        )
    })
}

fn duration_label(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

fn human_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{}s", ms / 1_000)
    } else if ms < 3_600_000 {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1_000;
        if secs == 0 || mins >= 10 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    } else {
        let hours = ms / 3_600_000;
        let mins = (ms % 3_600_000) / 60_000;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

fn short_watch_id(raw: &str) -> String {
    let cleaned = clean_text(raw).replace(['\n', '\r', '\t'], " ");
    let trimmed = cleaned.trim();
    let count = trimmed.chars().count();
    if count <= 14 {
        trimmed.to_owned()
    } else {
        let head: String = trimmed.chars().take(6).collect();
        let tail: String = trimmed.chars().skip(count.saturating_sub(4)).collect();
        format!("{head}…{tail}")
    }
}

fn one_line_clean(raw: &str) -> String {
    clean_text(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_watch_target_handle(host: &str, handle: &str) -> String {
    let host = one_line_clean(host).trim_start_matches('@').to_owned();
    let handle = one_line_clean(handle);
    if host.is_empty() {
        return handle;
    }
    let stripped = handle.trim_start_matches('@');
    if stripped.is_empty() {
        format!("@{host}")
    } else if stripped.contains(':') {
        format!("@{stripped}")
    } else {
        format!("@{host}:{stripped}")
    }
}

fn format_filter_event(filter: Option<&Value>) -> Option<String> {
    match filter? {
        Value::String(s) => {
            let clean = one_line_clean(s);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Object(map) => {
            if let Some(kind) = map.get("kind").and_then(Value::as_str) {
                return Some(match kind {
                    "final_answers" => "final_answer".to_owned(),
                    "answer_contains" => map
                        .get("value")
                        .or_else(|| map.get("text"))
                        .and_then(Value::as_str)
                        .map(|t| format!("/{}/", one_line_clean(t)))
                        .unwrap_or_else(|| "answer_contains".to_owned()),
                    other => one_line_clean(other),
                });
            }
            if map.contains_key("FinalAnswers") {
                return Some("final_answer".to_owned());
            }
            if let Some(text) = map.get("AnswerContains").and_then(Value::as_str) {
                return Some(format!("/{}/", one_line_clean(text)));
            }
            if map.contains_key("TurnCompleted") {
                return Some("turn_completed".to_owned());
            }
            if map.contains_key("InstanceClosed") {
                return Some("instance_closed".to_owned());
            }
            None
        }
        _ => None,
    }
}

fn watch_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let raw_id = parsed
        .get("watcher_id")
        .or_else(|| parsed.get("watch_id"))
        .and_then(Value::as_str)
        .map(one_line_clean)
        .filter(|s| !s.is_empty())?;

    let input_str = |key: &str| {
        input
            .and_then(|v| v.get(key))
            .and_then(Value::as_str)
            .map(one_line_clean)
            .filter(|s| !s.is_empty())
    };
    let parsed_str = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .map(one_line_clean)
            .filter(|s| !s.is_empty())
    };

    let raw_handle = parsed_str("handle")
        .or_else(|| input_str("handle"))
        .unwrap_or_default();
    let host = parsed_str("host")
        .or_else(|| input_str("host"))
        .filter(|h| !h.eq_ignore_ascii_case("local"))
        .or_else(|| {
            raw_handle
                .trim_start_matches('@')
                .split_once(':')
                .map(|(prefix, _)| one_line_clean(prefix))
                .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("local"))
        })
        .unwrap_or_default();
    let target = format_watch_target_handle(&host, &raw_handle);
    let source = input_str("source").or_else(|| {
        if raw_handle.contains("/term") {
            Some("terminal".to_owned())
        } else if !host.is_empty() {
            Some("flow".to_owned())
        } else {
            None
        }
    });
    let event = input_str("event");
    let pattern = input_str("pattern");
    let mode = input_str("mode").unwrap_or_else(|| "once".to_owned());
    let cooldown_ms = input
        .and_then(|v| v.get("cooldown_ms"))
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0);
    let max_fires = input
        .and_then(|v| v.get("max_fires"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0);
    let timeout_ms = input
        .and_then(|v| v.get("timeout_ms"))
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0);

    let short_id = short_watch_id(&raw_id);
    let subject = if !host.is_empty() {
        format!("@{host}")
    } else if !raw_handle.is_empty() {
        raw_handle.clone()
    } else {
        short_id.clone()
    };

    let right = vec![
        segment("active", SummaryTone::Success).bold(),
        segment(" · ", SummaryTone::Meta),
        segment(mode, SummaryTone::Accent),
        segment(" · ", SummaryTone::Meta),
        segment(short_id, SummaryTone::Meta),
    ];

    let mut rows: Vec<Row> = Vec::new();
    if !target.is_empty() {
        let mut row = vec![
            segment("target   ", SummaryTone::Meta),
            segment(target, SummaryTone::Value),
        ];
        if let Some(src) = &source {
            row.push(segment(format!("  ({src})"), SummaryTone::Meta));
        }
        rows.push(row);
    }
    if let Some(evt) = event {
        rows.push(vec![
            segment("event    ", SummaryTone::Meta),
            segment(evt, SummaryTone::Value),
        ]);
    }
    if let Some(pat) = pattern {
        rows.push(vec![
            segment("pattern  ", SummaryTone::Meta),
            segment(format!("/{pat}/"), SummaryTone::Value),
        ]);
    }
    let mut limits = Vec::new();
    if let Some(cd) = cooldown_ms {
        limits.push(format!("cooldown {}", human_duration_ms(cd)));
    }
    if let Some(max) = max_fires {
        limits.push(format!("max {}", plural(max as usize, "fire", "fires")));
    }
    if let Some(timeout) = timeout_ms {
        limits.push(format!("timeout {}", human_duration_ms(timeout)));
    }
    if !limits.is_empty() {
        rows.push(vec![
            segment("limits   ", SummaryTone::Meta),
            segment(limits.join(" · "), SummaryTone::Meta),
        ]);
    }

    Some(summary_item(
        "◎",
        "watch",
        subject,
        SummaryTone::Accent,
        right,
        rows,
    ))
}

fn watcher_list_card(parsed: &Value) -> Option<OutputItem> {
    let items = parsed
        .as_array()
        .or_else(|| parsed.get("watchers").and_then(Value::as_array))?;
    if !items.is_empty()
        && !items.iter().all(|item| {
            item.is_object()
                && (item.get("watcher_id").is_some()
                    || item.get("watch_id").is_some()
                    || item.get("source").is_some())
        })
    {
        return None;
    }

    let total = items.len();
    let active = items
        .iter()
        .filter(|item| {
            item.get("status")
                .and_then(Value::as_str)
                .is_none_or(|status| status.eq_ignore_ascii_case("active"))
        })
        .count();

    let mut right = vec![segment(
        format!("{active} active"),
        if active > 0 {
            SummaryTone::Success
        } else {
            SummaryTone::Meta
        },
    )];
    if total != active {
        right.push(segment(format!(" · {total} total"), SummaryTone::Meta));
    }

    let mut rows: Vec<Row> = Vec::new();
    if items.is_empty() {
        rows.push(vec![segment("no active watchers", SummaryTone::Meta)]);
    } else {
        for item in items.iter().take(GENERIC_ROWS) {
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("active");
            let (dot, dot_tone) = match status.to_ascii_lowercase().as_str() {
                "active" => ("● ", SummaryTone::Success),
                "matched" => ("✓ ", SummaryTone::Accent),
                "source_closed" | "source_lost" | "history_gap" => ("⚠ ", SummaryTone::Warn),
                _ => ("○ ", SummaryTone::Meta),
            };
            let source_obj = item.get("source").and_then(Value::as_object);
            let source_kind = source_obj
                .and_then(|s| s.get("kind"))
                .and_then(Value::as_str)
                .map(one_line_clean)
                .unwrap_or_default();
            let source_host = source_obj
                .and_then(|s| s.get("host"))
                .and_then(Value::as_str)
                .map(one_line_clean)
                .filter(|s| !s.is_empty())
                .unwrap_or_default();
            let source_handle = source_obj
                .and_then(|s| s.get("handle"))
                .and_then(Value::as_str)
                .map(one_line_clean)
                .unwrap_or_default();
            let is_remote = !source_host.is_empty()
                || source_kind.starts_with("remote_")
                || source_handle.contains(':');
            let kind_label = match source_kind.as_str() {
                "remote_terminal" => "remote terminal".to_owned(),
                "remote_flow" => "remote flow".to_owned(),
                other => other.replace('_', " "),
            };
            let display_handle = if is_remote {
                format_watch_target_handle(&source_host, &source_handle)
            } else {
                source_handle
            };

            let mut row: Row = vec![segment(dot, dot_tone)];
            if !kind_label.is_empty() {
                row.push(segment(
                    format!("{kind_label} "),
                    if is_remote {
                        SummaryTone::Accent
                    } else {
                        SummaryTone::Meta
                    },
                ));
            }
            if !display_handle.is_empty() {
                row.push(segment(display_handle, SummaryTone::Value));
            } else if let Some(id) = item
                .get("watcher_id")
                .or_else(|| item.get("watch_id"))
                .and_then(Value::as_str)
            {
                row.push(segment(short_watch_id(id), SummaryTone::Value));
            }

            if let Some(pat) = item
                .get("pattern")
                .and_then(Value::as_str)
                .map(one_line_clean)
                .filter(|s| !s.is_empty())
            {
                row.push(segment(" · ", SummaryTone::Meta));
                row.push(segment(format!("/{pat}/"), SummaryTone::Value));
            } else if let Some(evt) = format_filter_event(item.get("filter")) {
                row.push(segment(format!(" · {evt}"), SummaryTone::Meta));
            }

            let mode = item
                .get("mode")
                .and_then(Value::as_str)
                .map(one_line_clean)
                .or_else(|| {
                    item.get("once")
                        .and_then(Value::as_bool)
                        .map(|once| if once { "once" } else { "persist" }.to_owned())
                });
            if let Some(mode) = mode.filter(|m| !m.is_empty()) {
                row.push(segment(format!(" · {mode}"), SummaryTone::Meta));
            }

            let fires = item.get("fires_count").and_then(Value::as_u64);
            let max_fires = item.get("max_fires").and_then(Value::as_u64);
            match (fires, max_fires) {
                (Some(count), Some(max)) => {
                    row.push(segment(
                        format!(" · {count}/{max} fires"),
                        SummaryTone::Meta,
                    ));
                }
                (Some(count), None) if count > 0 => {
                    row.push(segment(
                        format!(" · {}", plural(count as usize, "fire", "fires")),
                        SummaryTone::Meta,
                    ));
                }
                (None, Some(max)) => {
                    row.push(segment(format!(" · max {max}"), SummaryTone::Meta));
                }
                _ => {}
            }

            if let Some(cd) = item
                .get("cooldown_ms")
                .and_then(Value::as_u64)
                .filter(|ms| *ms > 0)
            {
                row.push(segment(
                    format!(" · cd {}", human_duration_ms(cd)),
                    SummaryTone::Meta,
                ));
            }

            if let Some(age_ms) = item.get("age_ms").and_then(Value::as_u64) {
                row.push(segment(
                    format!(" · {}", human_duration_ms(age_ms)),
                    SummaryTone::Meta,
                ));
            }

            rows.push(row);
        }
        if items.len() > GENERIC_ROWS {
            rows.push(vec![segment(
                format!(
                    "… +{} more",
                    plural(items.len() - GENERIC_ROWS, "watcher", "watchers")
                ),
                SummaryTone::Meta,
            )]);
        }
    }

    Some(summary_item(
        "◎",
        "watchers",
        String::new(),
        SummaryTone::Accent,
        right,
        rows,
    ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{FsDetail, OutputItem, SummaryTone};
    use serde_json::json;

    #[test]
    fn flow_crystallize_card_renders_dry_run_and_installed_summaries_with_multiline_code() {
        let source = (1..=20)
            .map(|i| format!("// line {i}\nstep_{i} = git.status()"))
            .collect::<Vec<_>>()
            .join("\n");

        let dry_payload = json!({
            "status": "dry_run",
            "name": "deploy_check",
            "scope": "project",
            "path": "/repo/.atman/commands/deploy_check.at",
            "already_exists": true,
            "valid": true,
            "effective_steps": 3,
            "avoided_dead_ends": 2,
            "confessions_guarded": 1,
            "redacted_hits": 1,
            "warnings": ["step 2 (fs.edit): stale edit warning"],
            "source": source,
        });
        let item = result_card(
            "flow.crystallize",
            Some(&json!({ "name": "deploy_check", "dry_run": true })),
            &dry_payload,
        )
        .expect("flow.crystallize dry_run must produce dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    glyph,
                    heading,
                    subject,
                    tone,
                    right,
                    rows,
                },
            ..
        } = item
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(glyph, "◇");
        assert_eq!(heading, "crystallize draft");
        assert_eq!(subject, "/deploy_check");
        assert_eq!(tone, SummaryTone::Accent);
        let right_text: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(right_text.contains("dry_run"));
        assert!(right_text.contains("project"));
        assert!(right_text.contains("exists"));
        let body_lines: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(
            body_lines
                .iter()
                .any(|l| l.contains("/repo/.atman/commands/deploy_check.at"))
        );
        assert!(body_lines.iter().any(|l| {
            l.contains("3 steps")
                && l.contains("2 pruned")
                && l.contains("1 confession")
                && l.contains("1 redacted")
        }));
        assert!(body_lines.iter().any(|l| l.contains("stale edit warning")));
        assert!(
            body_lines
                .iter()
                .any(|l| l.contains("step_1 = git.status()"))
        );
        assert!(body_lines.iter().any(|l| l.contains("more lines")));

        let installed_payload = json!({
            "status": "installed",
            "name": "deploy_check",
            "scope": "user",
            "path": "/home/me/.config/atman/commands/deploy_check.at",
            "already_exists": false,
            "valid": true,
            "effective_steps": 2,
            "avoided_dead_ends": 0,
            "confessions_guarded": 0,
            "redacted_hits": 0,
            "warnings": [],
            "source": "flow deploy_check() -> string {\n    return \"ok\"\n}",
        });
        let installed_item = result_card("flow.crystallize", None, &installed_payload)
            .expect("flow.crystallize installed must produce dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    glyph,
                    heading,
                    subject,
                    tone,
                    right,
                    ..
                },
            ..
        } = installed_item
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(glyph, "✓");
        assert_eq!(heading, "crystallized");
        assert_eq!(subject, "/deploy_check");
        assert_eq!(tone, SummaryTone::Success);
        let right_text: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(right_text.contains("installed"));
        assert!(right_text.contains("user"));
        assert!(!right_text.contains("exists"));

        // Verify custom_source install (zero extracted counts) omits misleading `0 steps` row and shows `custom source` badge.
        let custom_installed = json!({
            "status": "installed",
            "name": "custom\tskill",
            "scope": "project\n",
            "path": "/repo/.atman/commands/custom_skill.at",
            "already_exists": false,
            "valid": true,
            "effective_steps": 0,
            "avoided_dead_ends": 0,
            "confessions_guarded": 0,
            "redacted_hits": 0,
            "warnings": [],
            "source": "flow custom_skill() -> string { return \"ok\" }",
        });
        let custom_item = result_card("flow.crystallize", None, &custom_installed)
            .expect("custom_source install card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    subject: custom_subject,
                    right: custom_right,
                    rows: custom_rows,
                    ..
                },
            ..
        } = custom_item
        else {
            panic!("expected FsDetail::Summary");
        };
        assert!(!custom_subject.contains('\t'));
        let custom_right_text: String = custom_right.iter().map(|s| s.text.as_str()).collect();
        assert!(custom_right_text.contains("custom source"));
        assert!(!custom_right_text.contains('\n'));
        let custom_body: Vec<String> = custom_rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(
            !custom_body.iter().any(|l| l.contains("0 steps")),
            "must omit misleading 0 steps row on custom_source install: {custom_body:?}"
        );

        // Verify ToolDisplayMeta retains input and action label is human-readable.
        let meta = crate::history::ToolDisplayMeta::from_tool_use(
            "flow.crystallize",
            &json!({ "name": "deploy_check", "scope": "project" }),
            None,
        );
        assert_eq!(meta.name, "flow.crystallize");
        assert!(meta.input.is_some());
        assert_eq!(
            atman_runtime::message::tool_action_label("flow.crystallize"),
            "crystallize skill"
        );
    }

    #[test]
    fn workspace_offload_card_renders_success_failure_timeout_and_metadata() {
        let many_stdout = (1..=20)
            .map(|i| format!("stdout line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let input = json!({
            "host": "gpu-box",
            "command": "cargo test -p atman-runtime",
            "cwd_rel": "crates/atman-runtime",
            "env": { "RUST_BACKTRACE": "1" },
        });

        let ok_payload = json!({
            "host": "gpu-box",
            "exit_code": 0,
            "timed_out": false,
            "duration_ms": 1450,
            "synced_files_total": 12,
            "uploaded_delta_blobs": 2,
            "excluded_sensitive_paths": [".env", "keys/id_ed25519"],
            "pulled_artifacts": [
                {
                    "rel_path": "dist/report.json",
                    "local_path": "/repo/.atman/teleport-artifacts/abc/dist/report.json",
                    "size": 2048
                }
            ],
            "artifact_warnings": [],
            "stdout": many_stdout,
            "stderr": "warning: unused var",
            "reused_receipt": false,
        });
        let ok_card = result_card("workspace.offload", Some(&input), &ok_payload)
            .expect("workspace.offload must render dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    glyph,
                    heading,
                    subject,
                    tone,
                    right,
                    rows,
                },
            ..
        } = ok_card
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(glyph, "✓");
        assert_eq!(heading, "offload");
        assert_eq!(subject, "@gpu-box");
        assert_eq!(tone, SummaryTone::Success);
        let right_text: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(right_text.contains("ok"));
        assert!(right_text.contains("1.4s") || right_text.contains("1.5s"));
        let body: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(body.iter().any(|l| {
            l.contains("cargo test -p atman-runtime") && l.contains("crates/atman-runtime")
        }));
        assert!(body.iter().any(|l| {
            l.contains("12 files")
                && l.contains("2 uploaded")
                && l.contains("10 cached")
                && l.contains("2 sensitive excluded")
        }));
        assert!(
            body.iter()
                .any(|l| l.contains("dist/report.json") && l.contains("2 KB"))
        );
        assert!(body.iter().any(|l| l.contains("stdout line 1")));
        assert!(body.iter().any(|l| l.contains("lines omitted")));
        assert!(body.iter().any(|l| l.contains("stdout line 20")));
        assert!(body.iter().any(|l| l.contains("warning: unused var")));

        // Timeout with artifact warnings and reused receipt.
        let timeout_payload = json!({
            "host": "gpu-box",
            "exit_code": null,
            "timed_out": true,
            "duration_ms": 5000,
            "synced_files_total": 4,
            "uploaded_delta_blobs": 0,
            "excluded_sensitive_paths": [],
            "pulled_artifacts": [],
            "artifact_warnings": ["artifact `dist/huge.bin` skipped: exceeds 16 MiB"],
            "stdout": "partial stdout",
            "stderr": "Command timed out after 5000 ms",
            "reused_receipt": true,
        });
        let timeout_card = result_card("workspace.offload", Some(&input), &timeout_payload)
            .expect("timeout must render dedicated card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    glyph: tg,
                    tone: tt,
                    right: tr,
                    rows: trows,
                    ..
                },
            ..
        } = timeout_card
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(tg, "✗");
        assert_eq!(tt, SummaryTone::Error);
        let tr_text: String = tr.iter().map(|s| s.text.as_str()).collect();
        assert!(tr_text.contains("timed out"));
        assert!(tr_text.contains("cached receipt"));
        let tbody: Vec<String> = trows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(tbody.iter().any(|l| l.contains("exceeds 16 MiB")));
        assert!(tbody.iter().any(|l| l.contains("partial stdout")));

        // Verify ToolDisplayMeta retains only host/command/cwd_rel and action label is `offload`.
        let meta =
            crate::history::ToolDisplayMeta::from_tool_use("workspace.offload", &input, None);
        assert_eq!(meta.name, "workspace.offload");
        assert_eq!(meta.command.as_deref(), Some("cargo test -p atman-runtime"));
        let retained = meta.input.expect("retained input");
        assert_eq!(retained["host"], "gpu-box");
        assert_eq!(retained["command"], "cargo test -p atman-runtime");
        assert_eq!(retained["cwd_rel"], "crates/atman-runtime");
        assert!(retained.get("env").is_none());
        assert_eq!(
            atman_runtime::message::tool_action_label("workspace.offload"),
            "offload"
        );
    }

    #[test]
    fn watch_and_watcher_list_render_dedicated_summary_cards_without_age_ms_title() {
        // 1. Remote mesh `watch` card with mode, pattern, cooldown_ms, max_fires, timeout_ms.
        let remote_input = json!({
            "handle": "gpu-box:11111111-1111-7111-8111-111111111111/22222222-2222-7222-8222-222222222222/term/33333333-3333-7333-8333-333333333333",
            "source": "terminal",
            "pattern": "PANIC|OOM",
            "mode": "persist",
            "cooldown_ms": 10_000,
            "max_fires": 5,
            "timeout_ms": 300_000,
        });
        let remote_output = json!({
            "watcher_id": "w_0194f2c100007000800000000000abcd",
            "host": "gpu-box",
            "handle": "gpu-box:11111111-1111-7111-8111-111111111111/22222222-2222-7222-8222-222222222222/term/33333333-3333-7333-8333-333333333333",
        });
        let card = result_card("watch", Some(&remote_input), &remote_output)
            .expect("remote watch must produce dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    heading,
                    subject,
                    right,
                    rows,
                    ..
                },
            ..
        } = card
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(heading, "watch");
        assert_eq!(subject, "@gpu-box");
        let right_text: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(right_text.contains("active"));
        assert!(right_text.contains("persist"));
        assert!(right_text.contains("w_0194…abcd"));
        let lines: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("@gpu-box:") && l.contains("(terminal)"))
        );
        assert!(lines.iter().any(|l| l.contains("/PANIC|OOM/")));
        assert!(lines.iter().any(|l| l.contains("cooldown 10s")
            && l.contains("max 5 fires")
            && l.contains("timeout 5m")));

        // 2. Local `watch` card.
        let local_input = json!({
            "handle": "b3",
            "pattern": "READY",
            "mode": "once",
        });
        let local_output = json!({
            "watcher_id": "w_1234",
        });
        let local_card = result_card("watch", Some(&local_input), &local_output)
            .expect("local watch must produce dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    subject,
                    right,
                    rows,
                    ..
                },
            ..
        } = local_card
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(subject, "b3");
        let local_right: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(local_right.contains("once") && local_right.contains("w_1234"));
        let local_lines: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert!(local_lines.iter().any(|l| l.contains("b3")));
        assert!(local_lines.iter().any(|l| l.contains("/READY/")));

        // 3. `watcher.list` card: verifies `age_ms:` NEVER appears and both remote & local watchers render crisply.
        let list_payload = json!([
            {
                "watcher_id": "w_0194f2c1000070008000000000000001",
                "source": {
                    "kind": "remote_terminal",
                    "host": "gpu-box",
                    "handle": "gpu-box:1111/2222/term/3333"
                },
                "pattern": "CUDA OOM",
                "mode": "persist",
                "cooldown_ms": 10_000,
                "max_fires": 5,
                "fires_count": 2,
                "age_ms": 240_000
            },
            {
                "watcher_id": "w_0194f2c1000070008000000000000002",
                "source": {
                    "kind": "bash",
                    "handle": "b3",
                    "incarnation": "0194f2c1-0000-7000-8000-000000000009"
                },
                "pattern": "DONE",
                "mode": "once",
                "age_ms": 12_345
            },
            {
                "watcher_id": "w_0194f2c1000070008000000000000003",
                "source": {
                    "kind": "flow",
                    "handle": "1111/2222"
                },
                "pattern": null,
                "filter": { "kind": "answer_contains", "value": "DEPLOYED" },
                "mode": "once",
                "age_ms": 5_000
            }
        ]);
        let list_card = result_card("watcher.list", None, &list_payload)
            .expect("watcher.list must produce dedicated summary card");
        let OutputItem::FsDetail {
            view:
                FsDetail::Summary {
                    heading,
                    right,
                    rows,
                    ..
                },
            ..
        } = list_card
        else {
            panic!("expected FsDetail::Summary");
        };
        assert_eq!(heading, "watchers");
        let list_right: String = right.iter().map(|s| s.text.as_str()).collect();
        assert!(list_right.contains("3 active"));
        let list_lines: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect();
        assert_eq!(list_lines.len(), 3);
        assert!(
            list_lines.iter().all(|l| !l.contains("age_ms:")),
            "must never render raw age_ms key: {list_lines:?}"
        );
        assert!(list_lines[0].contains("remote terminal"));
        assert!(list_lines[0].contains("@gpu-box:1111/2222/term/3333"));
        assert!(list_lines[0].contains("/CUDA OOM/"));
        assert!(list_lines[0].contains("2/5 fires"));
        assert!(list_lines[0].contains("cd 10s"));
        assert!(list_lines[0].contains("4m"));
        assert!(list_lines[1].contains("bash b3"));
        assert!(list_lines[1].contains("/DONE/"));
        assert!(list_lines[1].contains("once"));
        assert!(list_lines[1].contains("12s"));
        assert!(list_lines[2].contains("flow 1111/2222"));
        assert!(list_lines[2].contains("/DEPLOYED/"));

        // Verify ToolDisplayMeta retains `watch` input and action labels are human-readable.
        let meta = crate::history::ToolDisplayMeta::from_tool_use("watch", &remote_input, None);
        assert!(meta.input.is_some());
        assert_eq!(atman_runtime::message::tool_action_label("watch"), "watch");
        assert_eq!(
            atman_runtime::message::tool_action_label("watcher.list"),
            "list watchers"
        );
        assert_eq!(
            atman_runtime::message::tool_action_label("watcher.unwatch"),
            "cancel watcher"
        );
    }
}

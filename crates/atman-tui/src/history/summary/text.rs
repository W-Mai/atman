//! Result cards for tools whose answer is text: plan checklists, command output, fetched pages,
//! rules, specs, help and a child flow's answer.
//!
//! Everything runs where the result is restored, never while drawing. Input is cut before it is
//! read (`MAX_BYTES`, `BODY_LINES`, `MAX_LINE_CHARS`), so a huge result costs a bounded amount of
//! work, and the card carries at most `BODY_LINES` rows.

use super::{
    BODY_LINES, Row, clean_text, is_secret_key, plural, segment, size_label, summary_item,
    url_safe_text, value_label,
};
use crate::app::{OutputItem, SummaryTone};
use serde_json::Value;

/// Bytes of a result read for one card.
const MAX_BYTES: usize = 256 * 1024;
/// Characters kept of one line.
const MAX_LINE_CHARS: usize = 1000;
/// Cells of the plan progress bar.
const BAR_CELLS: usize = 6;

/// The text cut at `MAX_BYTES` on a character boundary.
fn bounded(text: &str) -> &str {
    let mut end = text.len().min(MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn line_text(line: &str) -> String {
    let line: String = clean_text(line.trim_end())
        .replace('\t', "  ")
        .chars()
        .take(MAX_LINE_CHARS)
        .collect();
    line
}

/// `… N more lines` after the rows that were kept.
fn more_row(total: usize, kept: usize) -> Option<Row> {
    (total > kept).then(|| {
        let left = total - kept;
        vec![segment(
            format!("… {left} more {}", if left == 1 { "line" } else { "lines" }),
            SummaryTone::Meta,
        )]
    })
}

/// Text lines as rows in one tone, at most `BODY_LINES`.
fn plain_rows(text: &str, tone: SummaryTone) -> Vec<Row> {
    let text = bounded(text);
    let mut rows: Vec<Row> = text
        .lines()
        .take(BODY_LINES)
        .map(|line| vec![segment(line_text(line), tone)])
        .collect();
    rows.extend(more_row(text.lines().count(), BODY_LINES));
    rows
}

/// Markdown as rows of tones: headings in the accent colour, bullets and checkboxes, quotes dim,
/// code lines indented, and a tool's own `[atman: …]` notices as warnings. Blank lines are kept
/// once between blocks. Wrapping is the card's job.
fn markdown_rows(text: &str) -> Vec<Row> {
    let text = bounded(text);
    let mut rows: Vec<Row> = Vec::new();
    let mut in_code = false;
    let total = text.lines().count();
    let mut consumed = total;
    for (index, line) in text.lines().enumerate() {
        if rows.len() >= BODY_LINES {
            consumed = index;
            break;
        }
        let line = line_text(line);
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if line.is_empty() {
            if rows.last().is_some_and(|row| !row.is_empty()) {
                rows.push(Vec::new());
            }
            continue;
        }
        if in_code {
            rows.push(vec![segment(format!("  {line}"), SummaryTone::Value)]);
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            rows.push(vec![
                segment(trimmed[hashes..].trim_start(), SummaryTone::Accent).bold(),
            ]);
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let indent = &line[..line.len() - trimmed.len()];
            let mut row = vec![segment(format!("{indent}• "), SummaryTone::Meta)];
            let (check, rest) = match item {
                _ if item.starts_with("[ ] ") => (Some("[ ] "), &item[4..]),
                _ if item.starts_with("[x] ") || item.starts_with("[X] ") => {
                    (Some("[x] "), &item[4..])
                }
                _ => (None, item),
            };
            if let Some(check) = check {
                row.push(segment(check, SummaryTone::Accent));
            }
            row.push(segment(rest, SummaryTone::Value));
            rows.push(row);
        } else if let Some(quote) = trimmed.strip_prefix("> ") {
            rows.push(vec![segment(format!("▎ {quote}"), SummaryTone::Meta)]);
        } else if trimmed.starts_with("[atman: ") || trimmed.starts_with("[Output truncated") {
            rows.push(vec![segment(line, SummaryTone::Warn)]);
        } else {
            rows.push(vec![segment(line, SummaryTone::Value)]);
        }
    }
    while rows.last().is_some_and(|row| row.is_empty()) {
        rows.pop();
    }
    rows.extend(more_row(total, consumed));
    rows
}

fn meta(text: impl Into<String>) -> super::SummarySegment {
    segment(text, SummaryTone::Meta)
}

fn input_text(input: Option<&Value>, key: &str) -> String {
    input
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
        .map(|text| url_safe_text(&clean_text(text)).replace('\n', " "))
        .unwrap_or_default()
}

/// The card for a tool whose result is plain text, not JSON. `None` for any other tool.
pub(in crate::history) fn text_card(
    tool: &str,
    input: Option<&Value>,
    content: &str,
) -> Option<OutputItem> {
    match tool {
        "plan.read" | "plan.tick" => plan_card(content),
        "plan.write" => plan_saved_card(input, content),
        "rule.fetch" if !content.trim_start().starts_with('[') => rule_card(input, content),
        "help.show" => {
            let topic = input_text(input, "topic");
            Some(summary_item(
                "◇",
                "help",
                if topic.is_empty() {
                    "index".into()
                } else {
                    topic
                },
                SummaryTone::Accent,
                vec![meta(size_label(content.len()))],
                markdown_rows(content),
            ))
        }
        "anchor.read" => {
            let lines = bounded(content).lines().count();
            Some(summary_item(
                "◇",
                "read",
                input_text(input, "path"),
                SummaryTone::Accent,
                vec![meta(plural(lines, "line", "lines"))],
                plain_rows(content, SummaryTone::Value),
            ))
        }
        _ => None,
    }
}

/// The step list of a rendered plan: `- [x] text` and `- [ ] text` lines, and the title.
fn plan_steps(content: &str) -> PlanText {
    let mut title = String::new();
    let mut id = String::new();
    let mut notices = Vec::new();
    let mut steps = Vec::new();
    for line in bounded(content).lines() {
        if let Some(rest) = line.strip_prefix("# Plan:") {
            title = line_text(rest).trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("_id: ") {
            // `_id: add-cards · 3/6 done_`: `plan.tick` needs the id.
            id = line_text(rest.split(" · ").next().unwrap_or(rest))
                .trim_end_matches('_')
                .to_owned();
        } else if line.starts_with("[Output truncated") || line.starts_with("[atman: ") {
            notices.push(line_text(line));
        } else if let Some(text) = line.strip_prefix("- [x] ") {
            steps.push((true, line_text(text)));
        } else if let Some(text) = line.strip_prefix("- [ ] ") {
            steps.push((false, line_text(text)));
        }
    }
    PlanText {
        title,
        id,
        notices,
        steps,
    }
}

/// What a rendered plan holds.
struct PlanText {
    title: String,
    id: String,
    /// The tool's own truncation notices. A plan cut off here has more steps than shown.
    notices: Vec<String>,
    steps: Vec<(bool, String)>,
}

/// `▰▰▰▱▱▱`: full only when every step is done, never empty once one is.
fn plan_bar(done: usize, total: usize) -> (String, String) {
    let filled = if total > 0 && done == total {
        BAR_CELLS
    } else if done == 0 || total == 0 {
        0
    } else {
        (done * BAR_CELLS / total).clamp(1, BAR_CELLS - 1)
    };
    ("▰".repeat(filled), "▱".repeat(BAR_CELLS - filled))
}

fn plan_card(content: &str) -> Option<OutputItem> {
    let PlanText {
        title,
        id,
        notices,
        steps,
    } = plan_steps(content);
    if title.is_empty() && steps.is_empty() {
        // No plan yet is an empty string; any other text is not a plan.
        return content.trim().is_empty().then(|| {
            summary_item(
                "◇",
                "no plan",
                String::new(),
                SummaryTone::Accent,
                Vec::new(),
                vec![vec![meta("(no plan written yet)")]],
            )
        });
    }
    let total = steps.len();
    let done = steps.iter().filter(|(done, _)| *done).count();
    let complete = total > 0 && done == total;
    let (filled, empty) = plan_bar(done, total);
    let right = vec![
        segment(
            filled,
            if complete {
                SummaryTone::Success
            } else {
                SummaryTone::Accent
            },
        ),
        meta(empty),
        meta(format!(" {done}/{total}")),
    ];
    let mut rows: Vec<Row> = Vec::new();
    if !id.is_empty() {
        rows.push(vec![meta("id  "), segment(id, SummaryTone::Value)]);
    }
    let step_rows = steps
        .iter()
        .take(BODY_LINES)
        .map(|(done, text)| {
            vec![
                segment(if *done { "[x] " } else { "[ ] " }, SummaryTone::Accent),
                segment(
                    text.clone(),
                    if *done {
                        SummaryTone::Meta
                    } else {
                        SummaryTone::Value
                    },
                ),
            ]
        })
        .collect::<Vec<Row>>();
    if step_rows.is_empty() && notices.is_empty() {
        rows.push(vec![meta("(no steps)")]);
    }
    rows.extend(step_rows);
    rows.extend(more_row(total, BODY_LINES));
    rows.extend(
        notices
            .into_iter()
            .map(|notice| vec![segment(notice, SummaryTone::Warn)]),
    );
    Some(summary_item(
        if complete { "✓" } else { "◇" },
        "plan",
        title,
        if complete {
            SummaryTone::Success
        } else {
            SummaryTone::Accent
        },
        right,
        rows,
    ))
}

fn plan_saved_card(input: Option<&Value>, content: &str) -> Option<OutputItem> {
    let id = line_text(content.trim());
    if id.is_empty() {
        return None;
    }
    let steps = input
        .and_then(|input| input.get("steps"))
        .and_then(Value::as_array)
        .map(Vec::len);
    Some(summary_item(
        "◇",
        "plan saved",
        input_text(input, "title"),
        SummaryTone::Accent,
        steps
            .map(|n| vec![meta(plural(n, "step", "steps"))])
            .unwrap_or_default(),
        vec![vec![meta("id  "), segment(id, SummaryTone::Value)]],
    ))
}

fn rule_card(input: Option<&Value>, content: &str) -> Option<OutputItem> {
    let name = input_text(input, "name");
    if content.trim().is_empty() {
        // An unknown name returns an empty string.
        return Some(summary_item(
            "⚠",
            "rule empty or missing",
            name,
            SummaryTone::Warn,
            Vec::new(),
            vec![vec![meta("(nothing was found under this name)")]],
        ));
    }
    Some(summary_item(
        "◇",
        "rule",
        name,
        SummaryTone::Accent,
        vec![meta(size_label(content.len()))],
        markdown_rows(content),
    ))
}

/// The card for a JSON result that carries text. `None` for any other tool or shape.
pub(in crate::history) fn json_text_card(
    tool: &str,
    input: Option<&Value>,
    parsed: &Value,
) -> Option<OutputItem> {
    match tool {
        "bash.output" => bash_output_card(parsed),
        "web.fetch" => web_fetch_card(input, parsed),
        "memory.spec.read" => spec_card(input, parsed),
        "output.read" => output_read_card(input, parsed),
        "flow.output" => flow_output_card(parsed),
        "flow.result" => flow_result_card(parsed),
        "flow.spawn" => spawn_answer_card(parsed).or_else(|| spawned_card(input, parsed)),
        _ => None,
    }
}

/// The chunk of a background process: the `[out]` and `[err]` frames of the log are removed and
/// error lines get the error tone.
fn bash_output_card(parsed: &Value) -> Option<OutputItem> {
    let chunk = parsed.get("chunk")?.as_str()?;
    let text = |key: &str| parsed.get(key).and_then(Value::as_str).unwrap_or("");
    let number = |key: &str| parsed.get(key).and_then(Value::as_u64);
    let flag = |key: &str| parsed.get(key).and_then(Value::as_bool);
    let chunk = bounded(chunk);
    let mut rows: Vec<Row> = chunk
        .lines()
        .take(BODY_LINES)
        .map(|line| {
            let (rest, tone) = if let Some(rest) = line.strip_prefix("[err] ") {
                (rest, SummaryTone::Error)
            } else if let Some(rest) = line.strip_prefix("[out] ") {
                (rest, SummaryTone::Value)
            } else {
                (line, SummaryTone::Value)
            };
            vec![segment(line_text(rest), tone)]
        })
        .collect();
    rows.extend(more_row(chunk.lines().count(), BODY_LINES));
    // First, so a collapsed card still shows that the start of the output is missing.
    if flag("truncated") == Some(true) {
        rows.insert(
            0,
            vec![segment(
                "⚠  earlier output was dropped from the buffer",
                SummaryTone::Warn,
            )],
        );
    }
    if rows.is_empty() {
        rows.push(vec![meta("(no new output)")]);
    }
    let status = clean_text(text("status"));
    let status_tone = match status.as_str() {
        "running" => SummaryTone::Accent,
        "failed" | "timed_out" => SummaryTone::Error,
        _ => SummaryTone::Meta,
    };
    let mut right = Vec::new();
    if !status.is_empty() {
        right.push(segment(status, status_tone));
    }
    if let (Some(from), Some(to)) = (number("cursor"), number("next_cursor")) {
        right.push(meta(format!(" · bytes {from}–{to}")));
    }
    match flag("eof") {
        Some(true) => right.push(meta(" · end")),
        Some(false) => right.push(segment(" · more", SummaryTone::Warn)),
        None => {}
    }
    Some(summary_item(
        "◇",
        "output",
        clean_text(text("handle")),
        SummaryTone::Accent,
        right,
        rows,
    ))
}

/// A fetched page. Markdown and HTML (already turned into markdown by the tool) are drawn as
/// markdown. JSON and plain text keep the generic card, and an HTTP error status keeps its error
/// card.
fn web_fetch_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let status = parsed.get("status").and_then(Value::as_i64)?;
    if status >= 400 {
        return None;
    }
    let kind = parsed
        .get("content_type")
        .and_then(Value::as_str)?
        .to_ascii_lowercase();
    if !["html", "markdown"].iter().any(|word| kind.contains(word)) {
        return None;
    }
    let body = parsed.get("body")?.as_str()?;
    let mut right = vec![meta(format!(
        "{} · {}",
        clean_text(kind.split(';').next().unwrap_or("")),
        size_label(body.len())
    ))];
    if parsed.get("truncated").and_then(Value::as_bool) == Some(true) {
        right.push(segment(" · truncated", SummaryTone::Warn));
    }
    let mut rows = markdown_rows(body);
    if rows.is_empty() {
        rows.push(vec![meta("(empty body)")]);
    }
    Some(summary_item(
        "◇",
        format!("fetch {status}"),
        input_text(input, "url"),
        SummaryTone::Accent,
        right,
        rows,
    ))
}

fn spec_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let entries = parsed.get("entries")?.as_array()?;
    let feature = input_text(input, "feature");
    let phase = input_text(input, "phase");
    let subject = [feature, phase]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut right = vec![meta(plural(entries.len(), "entry", "entries"))];
    if let Some(revision) = parsed.get("file_revision").and_then(Value::as_str) {
        right.push(meta(format!(
            " · rev {}",
            clean_text(revision).chars().take(8).collect::<String>()
        )));
    }
    let rows = match parsed.get("markdown").and_then(Value::as_str) {
        Some(markdown) => markdown_rows(markdown),
        None => {
            let field = |entry: &Value, key: &str| {
                clean_text(entry.get(key).and_then(Value::as_str).unwrap_or(""))
            };
            let mut rows: Vec<Row> = entries
                .iter()
                .take(BODY_LINES)
                .map(|entry| {
                    let first = field(entry, "content");
                    vec![
                        meta(format!("{}  ", field(entry, "phase"))),
                        segment(
                            first.lines().next().unwrap_or("").to_owned(),
                            SummaryTone::Value,
                        ),
                    ]
                })
                .collect();
            rows.extend(more_row(entries.len(), BODY_LINES));
            rows
        }
    };
    Some(summary_item(
        "◇",
        "spec",
        subject,
        SummaryTone::Accent,
        right,
        if rows.is_empty() {
            vec![vec![meta("(no entries)")]]
        } else {
            rows
        },
    ))
}

/// A page of a stored output, or the hits of a search in it.
fn output_read_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let subject = input_text(input, "output_id");
    if let Some(content) = parsed.get("content").and_then(Value::as_str) {
        let mode = parsed.get("mode").and_then(Value::as_str)?;
        let number = |key: &str| parsed.get(key).and_then(Value::as_u64);
        let total = if mode == "lines" {
            number("total_lines")
        } else {
            number("total_bytes")
        };
        let mut right = vec![meta(
            match (number("offset"), number("next_offset"), total) {
                (Some(from), Some(to), Some(total)) => format!("{mode} {from}–{to} of {total}"),
                _ => clean_text(mode),
            },
        )];
        match parsed.get("has_more").and_then(Value::as_bool) {
            Some(true) => right.push(segment(" · more", SummaryTone::Warn)),
            Some(false) => right.push(meta(" · end")),
            None => {}
        }
        return Some(summary_item(
            "◇",
            "output",
            subject,
            SummaryTone::Accent,
            right,
            plain_rows(content, SummaryTone::Value),
        ));
    }
    let hits = parsed.get("hits")?.as_array()?;
    let total = parsed.get("total_matches").and_then(Value::as_u64)?;
    let mut rows: Vec<Row> = hits
        .iter()
        .take(BODY_LINES)
        .map(|hit| {
            let line = hit.get("line").and_then(Value::as_u64).unwrap_or(0);
            let snippet = hit.get("snippet").and_then(Value::as_str).unwrap_or("");
            vec![
                meta(format!("{line}  ")),
                segment(line_text(snippet), SummaryTone::Value),
            ]
        })
        .collect();
    if rows.is_empty() {
        rows.push(vec![meta("(no matches)")]);
    }
    Some(summary_item(
        "◇",
        "search",
        clean_text(parsed.get("query").and_then(Value::as_str).unwrap_or("")),
        SummaryTone::Accent,
        vec![meta(format!("{} of {total}", hits.len()))],
        rows,
    ))
}

/// A short form of a flow handle for the header.
fn short_handle(handle: &str) -> String {
    format!(
        "flow {}",
        clean_text(handle).chars().take(8).collect::<String>()
    )
}

/// The committed answer of a child flow, as markdown.
fn flow_output_card(parsed: &Value) -> Option<OutputItem> {
    let chunk = parsed.get("chunk")?.as_str()?;
    let number = |key: &str| parsed.get(key).and_then(Value::as_u64);
    let mut right = Vec::new();
    if let (Some(from), Some(to)) = (number("cursor"), number("next_cursor")) {
        right.push(meta(format!("chars {from}–{to}")));
    }
    match parsed.get("eof").and_then(Value::as_bool) {
        Some(true) => right.push(meta(" · end")),
        Some(false) => right.push(segment(" · more", SummaryTone::Warn)),
        None => {}
    }
    let mut rows = markdown_rows(chunk);
    if rows.is_empty() {
        rows.push(vec![meta("(no output yet)")]);
    }
    Some(summary_item(
        "◇",
        "answer",
        short_handle(parsed.get("handle").and_then(Value::as_str).unwrap_or("")),
        SummaryTone::Accent,
        right,
        rows,
    ))
}

/// A synchronous spawn of a managed child returns `{handle, goal_state, output}`: the answer.
/// An asynchronous spawn has no `output` and keeps its own agent card.
fn spawn_answer_card(parsed: &Value) -> Option<OutputItem> {
    let output = parsed.get("output")?.as_str()?;
    let handle = parsed.get("handle")?.as_str()?;
    let mut rows = markdown_rows(output);
    if rows.is_empty() {
        rows.push(vec![meta("(the child returned no answer)")]);
    }
    Some(summary_item(
        "◇",
        "answer",
        short_handle(handle),
        SummaryTone::Accent,
        vec![meta(size_label(output.len()))],
        rows,
    ))
}

/// A value of the spawn arguments on one row. A credential is hidden, a nested value is counted,
/// and a URL loses its credentials.
fn spawn_value(key: &str, value: &Value) -> String {
    match value {
        _ if is_secret_key(key) => "••••••••".to_owned(),
        // A task names URLs inside a sentence, so each word is checked on its own.
        Value::String(text) => value_label(&Value::String(
            text.split_whitespace()
                .map(url_safe_text)
                .collect::<Vec<_>>()
                .join(" "),
        )),
        other => value_label(other),
    }
}

/// An asynchronous spawn returns `{handle, address, request_id, acceptance, first_turn,
/// first_run}`: the child runs on, so the card says what was started, from the call's input. The
/// single-use `spawn_token`, the address and the receipts are never drawn.
fn spawned_card(input: Option<&Value>, parsed: &Value) -> Option<OutputItem> {
    let handle = parsed.get("handle")?.as_str()?;
    parsed.get("request_id")?;
    let field = |key: &str| input.and_then(|input| input.get(key));
    let mut pairs: Vec<(String, String)> = Vec::new();
    let flow = input_text(input, "flow");
    if !flow.is_empty() {
        pairs.push(("flow".into(), flow.clone()));
    }
    if let Some(arguments) = field("arguments").and_then(Value::as_object) {
        for (key, value) in arguments.iter().take(8) {
            pairs.push((clean_text(key).replace('\n', " "), spawn_value(key, value)));
        }
        if arguments.len() > 8 {
            pairs.push((String::new(), format!("… {} more", arguments.len() - 8)));
        }
    }
    if let Some(scope) = field("scope")
        .and_then(|scope| scope.get("id"))
        .and_then(Value::as_str)
    {
        pairs.push((
            "task scope".into(),
            clean_text(scope).chars().take(8).collect::<String>(),
        ));
    }
    let mut mode = vec!["async".to_owned()];
    match field("workspace").and_then(Value::as_str) {
        Some(policy) if policy != "none" => mode.push(format!("workspace {}", clean_text(policy))),
        _ => {}
    }
    if field("inherit_context").and_then(Value::as_bool) == Some(true) {
        mode.push("inherits context".to_owned());
    }
    pairs.push(("mode".into(), mode.join(" · ")));
    let width = pairs
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(4, 14);
    let rows = pairs
        .into_iter()
        .map(|(key, value)| {
            let key: String = key.chars().take(width).collect();
            vec![
                meta(format!("{key:<width$}  ")),
                segment(value, SummaryTone::Value),
            ]
        })
        .collect();
    let name = input_text(input, "name");
    Some(summary_item(
        "◇",
        "spawned",
        if name.is_empty() { flow } else { name },
        SummaryTone::Accent,
        vec![meta(short_handle(handle))],
        rows,
    ))
}

/// The stored result of a child flow's turn: `{completion: null}` or a record with `outcome`
/// and `result: {kind, value}`; a returned string is shown as markdown.
fn flow_result_card(parsed: &Value) -> Option<OutputItem> {
    let completion = parsed.get("completion")?;
    if completion.is_null() {
        return Some(summary_item(
            "◐",
            "no result yet",
            String::new(),
            SummaryTone::Accent,
            Vec::new(),
            vec![vec![meta("(the turn has not finished)")]],
        ));
    }
    let outcome = match completion.get("outcome") {
        Some(Value::String(word)) => clean_text(word),
        Some(Value::Object(fields)) => fields
            .iter()
            .map(|(key, value)| format!("{key} · {}", value_label(value)))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    let finished = completion
        .get("finished_at")
        .and_then(Value::as_str)
        .and_then(|time| time.split_once('T'))
        .map(|(_, time)| clean_text(&time.chars().take(8).collect::<String>()))
        .map(meta);
    let result = completion.get("result")?;
    let kind = result.get("kind").and_then(Value::as_str).unwrap_or("");
    let value = result.get("value");
    let (glyph, heading, tone, rows) = match kind {
        "returned" => {
            let rows = match value {
                Some(stored) if stored.get("type").and_then(Value::as_str) == Some("string") => {
                    markdown_rows(stored.get("value").and_then(Value::as_str).unwrap_or(""))
                }
                Some(stored) => vec![vec![segment(
                    value_label(stored.get("value").unwrap_or(stored)),
                    SummaryTone::Value,
                )]],
                None => Vec::new(),
            };
            ("✓", "result", SummaryTone::Success, rows)
        }
        "failed" => {
            let message = match value {
                Some(Value::String(text)) => clean_text(text),
                Some(Value::Object(fields)) if fields.len() == 1 => {
                    fields.values().next().map(value_label).unwrap_or_default()
                }
                Some(other) => value_label(other),
                None => String::new(),
            };
            (
                "✗",
                "failed",
                SummaryTone::Error,
                vec![vec![segment(message, SummaryTone::Error)]],
            )
        }
        _ => ("⚠", "no returned value", SummaryTone::Warn, Vec::new()),
    };
    let handle = parsed
        .pointer("/completion/lease/flow")
        .and_then(Value::as_str)
        .map(short_handle)
        .unwrap_or_default();
    let subject = [handle, outcome]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    Some(summary_item(
        glyph,
        heading,
        subject,
        tone,
        finished.into_iter().collect(),
        if rows.is_empty() {
            vec![vec![meta("(empty)")]]
        } else {
            rows
        },
    ))
}

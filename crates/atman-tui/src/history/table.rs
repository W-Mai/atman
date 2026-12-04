//! Table data for `flow.instances`, `flow.status`, `flow.sessions`, `flow.list` and `git.log`.
//!
//! Each function reads a tool's JSON result and builds a width-free [`TableData`]; it runs when the
//! result is installed (live) or in the artifact worker (restored history), never while drawing.
//! A result that does not have the expected shape gives `None`, and the caller keeps the plain
//! output card. Every string comes from a tool or from model-written names, so it is stripped of
//! control characters and kept on one line. Single-use capabilities such as `spawn_token` are never
//! read.

use super::summary::clean_text;
use crate::app::{FsDetail, OutputItem};
use crate::output::{Align, Cell, Column, Field, Row, Seg, Sizing, TableData, Tone};
use chrono::{DateTime, Local, Utc};
use serde_json::Value;

/// The table for `tool`, or `None` when the tool has no table or the JSON has another shape.
pub(super) fn parse(tool: &str, input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    match tool {
        "flow.instances" => instances(parsed),
        "flow.status" => status(parsed),
        "flow.sessions" => sessions(parsed),
        "flow.list" => flow_files(parsed),
        "git.log" => git_log(input, parsed),
        _ => None,
    }
}

/// The detail card for a parsed table.
pub(super) fn item(table: TableData) -> OutputItem {
    OutputItem::FsDetail {
        view: FsDetail::Table {
            table: std::sync::Arc::new(table),
            diff: None,
        },
        expanded: false,
    }
}

fn one_line(text: &str) -> String {
    clean_text(text).replace(['\n', '\t'], " ")
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn seg(text: impl Into<String>, tone: Tone) -> Seg {
    Seg::new(text, tone)
}

fn meta(text: &str) -> Cell {
    vec![seg(one_line(text), Tone::Meta)]
}

fn dash() -> Cell {
    vec![seg("—", Tone::Meta)]
}

/// The last six hex digits of a UUID handle (`session/instance` handles use the instance part).
/// Neighbouring UUIDv7 ids share their time prefix, so the end is the part that differs. Other
/// handles are shown as they are.
fn short_id(handle: &str) -> String {
    let id = handle.rsplit('/').next().unwrap_or(handle);
    match uuid::Uuid::parse_str(id) {
        Ok(uuid) => {
            let hex = uuid.simple().to_string();
            hex[hex.len() - 6..].to_owned()
        }
        Err(_) => one_line(id),
    }
}

fn local(at: DateTime<Utc>, seconds: bool) -> String {
    let format = if seconds { "%H:%M:%S" } else { "%m-%d %H:%M" };
    at.with_timezone(&Local).format(format).to_string()
}

fn rfc3339(value: Option<&Value>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn time_cell(at: Option<DateTime<Utc>>) -> Cell {
    at.map_or_else(dash, |at| meta(&local(at, false)))
}

/// `shown`, `of total`, `older available`, in the three header lengths (long, short, bare number).
fn counts(shown: usize, total: Option<u64>, older: bool, one: &str, many: &str) -> [String; 3] {
    let total = total.unwrap_or(shown as u64);
    if total == shown as u64 {
        let noun = if shown == 1 { one } else { many };
        let text = format!("{shown} {noun}");
        return [text.clone(), text, shown.to_string()];
    }
    [
        format!(
            "{shown} of {total}{}",
            if older { " · older available" } else { "" }
        ),
        format!("{shown} of {total}{}", if older { " · older" } else { "" }),
        shown.to_string(),
    ]
}

fn receipt(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let sequence = value.get("sequence")?.as_u64()?;
    let digest: String = text(value, "digest")?.chars().take(8).collect();
    Some(format!("{sequence} · {}…", one_line(&digest)))
}

/// Status word to glyph and tone. The words are the three vocabularies of the runtime; an unknown
/// word from a newer runtime keeps its text with a `?`.
fn status_cell(status: &str, paused: bool) -> Cell {
    let (glyph, tone) = match status {
        "running" | "finishing" => ("◐", Tone::Accent),
        "waiting" | "cancelling" => ("◐", Tone::Warn),
        "closing" => ("◐", Tone::Meta),
        "idle" | "prepared" => ("○", Tone::Meta),
        "interrupted" => ("⚠", Tone::Warn),
        "closed" => ("⊘", Tone::Meta),
        "detached" => ("◌", Tone::Meta),
        "unavailable" => ("✗", Tone::Error),
        "ok" => ("✓", Tone::Success),
        "err" => ("✗", Tone::Error),
        "killed" => ("⊘", Tone::Meta),
        _ => ("?", Tone::Meta),
    };
    vec![
        // A paused flow keeps its status word; only the glyph changes.
        if paused {
            seg("Ⅱ", Tone::Warn)
        } else {
            seg(glyph, tone)
        },
        seg(" ", Tone::Meta),
        seg(one_line(status), tone),
    ]
}

fn column(label: &'static str, sizing: Sizing, align: Align, drop: u8) -> Column {
    Column {
        label,
        sizing,
        align,
        drop,
    }
}

fn flex(label: &'static str, weight: usize, min: usize) -> Column {
    column(label, Sizing::Flex { weight, min }, Align::Left, 0)
}

fn status_column() -> Column {
    column("status", Sizing::Fixed(13), Align::Left, 0)
}

fn instance_columns(at_label: &'static str) -> Vec<Column> {
    vec![
        flex("name", 1, 16),
        status_column(),
        column("rev", Sizing::Fixed(5), Align::Right, 2),
        column("loaded", Sizing::Fixed(6), Align::Left, 3),
        column(at_label, Sizing::Fixed(11), Align::Right, 1),
    ]
}

/// One persistent instance, as listed by `flow.instances` or observed by `flow.status`.
fn persistent_row(item: &Value, from_event: bool) -> Option<Row> {
    let handle = text(item, "handle")?;
    let status = text(item, "status")?;
    let event = item.pointer("/observation/last_execution_event");
    let entry = text(item, "entry").filter(|entry| !entry.is_empty());
    let name = match text(item, "name").filter(|name| !name.is_empty()) {
        Some(name) => vec![seg(one_line(name), Tone::Value)],
        // An unnamed flow shows its entry and the end of its id; the entry is cut first.
        None => vec![
            seg(one_line(entry.unwrap_or("flow")), Tone::Meta).shrink(),
            seg(format!("  #{}", short_id(handle)), Tone::Meta),
        ],
    };
    let at = if from_event {
        rfc3339(event.and_then(|event| event.get("at")))
    } else {
        rfc3339(item.pointer("/activity/at"))
    };
    let mut details = vec![Field::new("id", one_line(handle))];
    if let Some(entry) = entry {
        details.push(Field::new("flow", one_line(entry)));
    }
    if let Some(recorded) = text(item, "recorded_status") {
        details.push(Field::new("was", one_line(recorded)));
    }
    if let Some(receipt) = receipt(item.pointer("/activity/receipt")) {
        details.push(Field::new("seq", receipt));
    }
    if let Some(event) = event
        && let Some(kind) = text(event, "kind")
        && let Some(at) = rfc3339(event.get("at"))
    {
        details.push(Field::new(
            "last",
            format!("{} · {}", one_line(kind), local(at, true)),
        ));
    }
    if let Some(bytes) = item.get("trailing_bytes").and_then(Value::as_u64)
        && bytes > 0
    {
        details.push(Field::new("tail", format!("{bytes} B unread")));
    }
    if let Some(error) = text(item, "error") {
        details.push(Field::new("error", one_line(error)).tone(Tone::Error));
    }
    let paused = item.get("paused").and_then(Value::as_bool) == Some(true);
    Some(Row {
        cells: vec![
            name,
            status_cell(status, paused),
            item.get("revision")
                .and_then(Value::as_u64)
                .map_or_else(Vec::new, |revision| {
                    vec![seg(revision.to_string(), Tone::Meta)]
                }),
            match item.get("loaded").and_then(Value::as_bool) {
                Some(true) => vec![seg("●", Tone::Value)],
                Some(false) => vec![seg("·", Tone::Meta)],
                None => Vec::new(),
            },
            time_cell(at),
        ],
        details,
    })
}

fn instances(parsed: &Value) -> Option<TableData> {
    let list = parsed.get("instances")?.as_array()?;
    let total = parsed.get("total").and_then(Value::as_u64);
    let cursor = text(parsed, "next_cursor").map(one_line);
    if parsed.get("catalog_revision").is_some() {
        let rows = list
            .iter()
            .map(|item| persistent_row(item, false))
            .collect::<Option<Vec<_>>>()?;
        let [long, short, bare] =
            counts(rows.len(), total, cursor.is_some(), "instance", "instances");
        let subject = text(parsed, "session_id").map(|id| format!("session …{}", short_id(id)));
        return Some(TableData {
            heading: "instances",
            headers: vec![
                (subject, long.clone()),
                (None, long),
                (None, short),
                (None, bare),
            ],
            columns: instance_columns("activity"),
            rows,
            facts: Vec::new(),
            cursor,
            empty: "(no instances)",
        });
    }
    // In-process form: `truncated` counts the older instances left out of this page.
    let older = parsed.get("truncated")?.as_u64()? > 0;
    let rows = list
        .iter()
        .map(|item| {
            let handle = text(item, "handle")?;
            let goal = text(item, "goal")
                .filter(|goal| !goal.is_empty())
                .unwrap_or(handle);
            let mut details = vec![Field::new("id", one_line(handle))];
            if let Some(run) = text(item, "run_id") {
                details.push(Field::new("run", one_line(run)));
            }
            Some(Row {
                cells: vec![
                    vec![seg(one_line(goal), Tone::Value)],
                    meta(text(item, "model").unwrap_or("")),
                    status_cell(text(item, "status")?, false),
                    time_cell(rfc3339(item.get("started_at"))),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let [long, short, bare] = counts(rows.len(), total, older, "instance", "instances");
    Some(TableData {
        heading: "instances",
        headers: vec![(None, long), (None, short), (None, bare)],
        columns: vec![
            flex("goal", 1, 16),
            column("model", Sizing::Fixed(22), Align::Left, 2),
            status_column(),
            column("started", Sizing::Fixed(11), Align::Right, 1),
        ],
        rows,
        facts: Vec::new(),
        cursor,
        empty: "(no instances)",
    })
}

fn status(parsed: &Value) -> Option<TableData> {
    let handle = text(parsed, "handle")?;
    let short = short_id(handle);
    if parsed.get("address").is_some() {
        let mut row = persistent_row(parsed, true)?;
        // `loaded` is not part of an observation.
        row.cells[3].clear();
        let mut facts = Vec::new();
        let pending = parsed
            .pointer("/control/pending_input_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if pending > 0 {
            let noun = if pending == 1 { "input" } else { "inputs" };
            facts.push(Field::new("pending", format!("{pending} {noun}")));
        }
        return Some(TableData {
            heading: "status",
            headers: vec![
                (Some(format!("#{short}")), String::new()),
                (None, String::new()),
            ],
            columns: instance_columns("last event"),
            rows: vec![row],
            facts,
            cursor: None,
            empty: "",
        });
    }
    let goal = text(parsed, "goal")
        .filter(|goal| !goal.is_empty())
        .unwrap_or(handle);
    let mut facts = Vec::new();
    if let Some(error) = text(parsed, "error") {
        facts.push(Field::new("error", one_line(error)).tone(Tone::Error));
    }
    Some(TableData {
        heading: "status",
        headers: vec![
            (Some(format!("#{short} · in-process")), String::new()),
            (Some(format!("#{short}")), String::new()),
            (None, String::new()),
        ],
        columns: vec![flex("goal", 1, 16), status_column()],
        rows: vec![Row {
            cells: vec![
                vec![seg(one_line(goal), Tone::Value)],
                status_cell(text(parsed, "status")?, false),
            ],
            details: vec![Field::new("id", one_line(handle))],
        }],
        facts,
        cursor: None,
        empty: "",
    })
}

/// The last two path components, with `…/` in front when there are more.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let tail = parts[parts.len().saturating_sub(2)..].join("/");
    if parts.len() > 2 {
        format!("…/{tail}")
    } else {
        format!("/{tail}")
    }
}

/// Creation time of a session: Sessions are created with UUIDv7 ids, which carry it. Another
/// version carries none, and the cell shows a dash.
fn uuid_v7_time(id: &str) -> Option<DateTime<Utc>> {
    let uuid = uuid::Uuid::parse_str(id).ok()?;
    if uuid.get_version_num() != 7 {
        return None;
    }
    let (seconds, nanos) = uuid.get_timestamp()?.to_unix();
    DateTime::from_timestamp(i64::try_from(seconds).ok()?, nanos)
}

fn sessions(parsed: &Value) -> Option<TableData> {
    let list = parsed.get("sessions")?.as_array()?;
    let cursor = text(parsed, "next_cursor").map(one_line);
    let number = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_u64)
            .map_or_else(dash, |count| vec![seg(count.to_string(), Tone::Value)])
    };
    let rows = list
        .iter()
        .map(|item| {
            let id = text(item, "session_id")?;
            let title = match text(item, "title").filter(|title| !title.is_empty()) {
                Some(title) => vec![seg(one_line(title), Tone::Value)],
                None => vec![
                    seg("(untitled)", Tone::Meta).shrink(),
                    seg(format!("  #{}", short_id(id)), Tone::Meta),
                ],
            };
            let root = text(item, "project_root");
            let mut details = vec![Field::new("id", one_line(id))];
            if let Some(root) = root {
                details.push(Field::new("root", one_line(root)));
            }
            if let Some(flow) = text(item, "default_flow") {
                details.push(Field::new("flow", one_line(flow)));
            }
            if let Some(receipt) = receipt(item.get("catalog")) {
                details.push(Field::new("seq", receipt));
            }
            if let Some(bytes) = item.get("trailing_bytes").and_then(Value::as_u64)
                && bytes > 0
            {
                details.push(Field::new("tail", format!("{bytes} B unread")));
            }
            if let Some(error) = text(item, "unavailable") {
                details.push(Field::new("error", one_line(error)).tone(Tone::Error));
            }
            Some(Row {
                cells: vec![
                    title,
                    status_cell(text(item, "status")?, false),
                    number(item, "flow_count"),
                    number(item, "loaded_flows"),
                    time_cell(uuid_v7_time(id)),
                    root.map_or_else(dash, |root| meta(&short_path(root))),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let [long, short, bare] = counts(
        rows.len(),
        parsed.get("total").and_then(Value::as_u64),
        cursor.is_some(),
        "session",
        "sessions",
    );
    Some(TableData {
        heading: "sessions",
        headers: vec![(None, long), (None, short), (None, bare)],
        columns: vec![
            flex("title", 3, 14),
            status_column(),
            column("flows", Sizing::Fixed(5), Align::Right, 1),
            column("loaded", Sizing::Fixed(6), Align::Right, 4),
            column("created", Sizing::Fixed(11), Align::Right, 3),
            Column {
                drop: 2,
                ..flex("project", 2, 12)
            },
        ],
        rows,
        facts: Vec::new(),
        cursor,
        empty: "(no sessions)",
    })
}

/// `name (param: type = default, ...)` for one flow of a file.
fn flow_signature(flow: &Value) -> Option<String> {
    let params = flow
        .get("params")?
        .as_array()?
        .iter()
        .map(|param| {
            let mut out = format!("{}: {}", text(param, "name")?, text(param, "ty")?);
            if let Some(default) = param.get("default").filter(|value| !value.is_null()) {
                out.push_str(&format!(" = {default}"));
            }
            Some(out)
        })
        .collect::<Option<Vec<_>>>()?;
    let name = text(flow, "name")?;
    Some(if params.is_empty() {
        one_line(name)
    } else {
        one_line(&format!("{name}  ({})", params.join(", ")))
    })
}

fn flow_files(parsed: &Value) -> Option<TableData> {
    let files = parsed.as_array()?;
    let mut flow_count = 0;
    let rows = files
        .iter()
        .map(|file| {
            let flows = file.get("flows")?.as_array()?;
            flow_count += flows.len();
            let mut details = flows
                .iter()
                .map(|flow| flow_signature(flow).map(|line| Field::new("flow", line)))
                .collect::<Option<Vec<_>>>()?;
            if let Some(path) = text(file, "source_path") {
                details.push(Field::new("path", one_line(path)));
            }
            Some(Row {
                cells: vec![
                    vec![seg(one_line(text(file, "file")?), Tone::Value)],
                    meta(text(file, "scope").unwrap_or("")),
                    vec![seg(flows.len().to_string(), Tone::Meta)],
                    meta(text(file, "description").unwrap_or("")),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = rows.len();
    let files_label = format!("{count} {}", if count == 1 { "file" } else { "files" });
    let flows_label = format!(
        "{flow_count} {}",
        if flow_count == 1 { "flow" } else { "flows" }
    );
    Some(TableData {
        heading: "flows",
        headers: vec![
            (None, format!("{files_label} · {flows_label}")),
            (None, files_label),
            (None, count.to_string()),
        ],
        columns: vec![
            flex("file", 1, 12),
            column("scope", Sizing::Fixed(7), Align::Left, 2),
            column("flows", Sizing::Fixed(5), Align::Right, 1),
            Column {
                drop: 3,
                ..flex("description", 2, 20)
            },
        ],
        rows,
        facts: Vec::new(),
        cursor: None,
        empty: "(no flow files)",
    })
}

/// `git.log`: the commits as rows. The result also carries the HEAD patch; it is not part of the
/// table and stays with the live diff card.
fn git_log(input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    let commits = parsed.get("commits")?.as_array()?;
    let rows = commits
        .iter()
        .map(|commit| {
            let sha = text(commit, "sha")?;
            let author = text(commit, "author").unwrap_or("");
            let name = author.split(" <").next().unwrap_or(author);
            let stats = commit.get("stats");
            let count = |key: &str| {
                stats
                    .and_then(|stats| stats.get(key))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let (added, removed) = (count("insertions"), count("deletions"));
            let when = text(commit, "date")
                .and_then(|seconds| seconds.parse::<i64>().ok())
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
            Some(Row {
                cells: vec![
                    vec![seg(
                        one_line(&sha.chars().take(7).collect::<String>()),
                        Tone::Accent,
                    )],
                    vec![seg(
                        one_line(text(commit, "message").unwrap_or("")),
                        Tone::Value,
                    )],
                    meta(name),
                    time_cell(when),
                    if added > 0 || removed > 0 {
                        vec![
                            seg(format!("+{added}"), Tone::Success),
                            seg(" ", Tone::Meta),
                            seg(format!("−{removed}"), Tone::Error),
                        ]
                    } else {
                        dash()
                    },
                ],
                details: vec![
                    Field::new("sha", one_line(sha)),
                    Field::new("author", one_line(author)),
                    Field::new("files", count("files").to_string()),
                ],
            })
        })
        .collect::<Option<Vec<_>>>()?;
    // git.log has no total: a full page means there may be more.
    let limit = input
        .and_then(|input| input.get("limit"))
        .and_then(Value::as_u64)
        .unwrap_or(20);
    let count = rows.len();
    let noun = if count == 1 { "commit" } else { "commits" };
    let label = if count as u64 == limit {
        format!("{count} {noun} · limit")
    } else {
        format!("{count} {noun}")
    };
    Some(TableData {
        heading: "commits",
        headers: vec![(None, label), (None, count.to_string())],
        columns: vec![
            column("sha", Sizing::Fixed(7), Align::Left, 0),
            flex("message", 1, 16),
            column("author", Sizing::Fixed(12), Align::Left, 3),
            column("date", Sizing::Fixed(11), Align::Right, 1),
            column("change", Sizing::Fixed(10), Align::Right, 2),
        ],
        rows,
        facts: Vec::new(),
        cursor: None,
        empty: "(no commits)",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cell_text(cell: &Cell) -> String {
        cell.iter().map(|seg| seg.text.as_str()).collect()
    }

    fn column_of(data: &TableData, label: &str) -> usize {
        data.columns.iter().position(|c| c.label == label).unwrap()
    }

    fn persistent(status: &str, name: Option<&str>, loaded: bool) -> Value {
        let id = "01a24c00-1111-7222-8333-444455556666";
        let mut item = json!({
            "handle": id,
            "address": {"session_id": "01a23f91-9593-74b3-a805-7fce6020de67", "instance_id": id},
            "status": if loaded { status } else { "detached" },
            "state": "closed",
            "revision": 31,
            "paused": true,
            "entry": "subagent.at",
            "name": name,
            "loaded": loaded,
            "archived": false,
            "trailing_bytes": 12,
            "activity": {"at": "2026-12-04T14:58:41.7Z", "receipt": {"journal_id": "j", "sequence": 630, "digest": "abcdef0123456789"}},
            "observation": {"observed_at": "2026-12-04T15:01:12Z", "last_execution_event": {"at": "2026-12-04T14:58:41Z", "kind": "tool"}},
        });
        if !loaded {
            item["recorded_status"] = json!(status);
        }
        item
    }

    #[test]
    fn persistent_instances_become_rows_with_status_badges_and_details() {
        let unavailable = json!({
            "handle": "01a24c00-1111-7222-8333-444455556667", "address": {}, "status": "unavailable",
            "entry": "agent.at", "name": null, "loaded": false, "trailing_bytes": null,
            "activity": null, "observation": null, "error": "journal unreadable\nat byte 4096"
        });
        let page = json!({
            "session_id": "01a23f91-9593-74b3-a805-7fce6020de67",
            "instances": [
                persistent("running", Some("Review parse.rs"), true),
                persistent("idle", None, false),
                unavailable,
            ],
            "spawn_token": "spawn_secret",
            "next_cursor": "01a24c00-0000-7000-8000-000000000001",
            "total": 132,
            "catalog_revision": {"sequence": 1},
        });
        let data = parse("flow.instances", None, &page).expect("table");
        assert_eq!(data.rows.len(), 3);
        assert_eq!(data.headers[0].1, "3 of 132 · older available");
        assert!(
            data.headers[0]
                .0
                .as_deref()
                .unwrap()
                .starts_with("session …")
        );
        let (name, status) = (column_of(&data, "name"), column_of(&data, "status"));
        assert_eq!(cell_text(&data.rows[0].cells[name]), "Review parse.rs");
        // Paused swaps the glyph and keeps the word.
        assert_eq!(cell_text(&data.rows[0].cells[status]), "Ⅱ running");
        // A detached row shows the real word `detached`; the recorded one is in the details.
        assert_eq!(cell_text(&data.rows[1].cells[status]), "Ⅱ detached");
        assert!(
            data.rows[1]
                .details
                .iter()
                .any(|f| f.label == "was" && f.value == "idle")
        );
        // Unnamed: entry and the end of the id; the entry is the part that shrinks.
        assert_eq!(cell_text(&data.rows[1].cells[name]), "subagent.at  #556666");
        assert!(data.rows[1].cells[name][0].shrink);
        assert_eq!(cell_text(&data.rows[2].cells[status]), "✗ unavailable");
        let error = data.rows[2]
            .details
            .iter()
            .find(|f| f.label == "error")
            .unwrap();
        assert_eq!(error.value, "journal unreadable at byte 4096");
        assert!(data.cursor.is_some());
        // The single-use spawn token is never shown.
        assert!(!format!("{data:?}").contains("spawn_secret"));
        let seq = data.rows[0]
            .details
            .iter()
            .find(|f| f.label == "seq")
            .unwrap();
        assert_eq!(seq.value, "630 · abcdef01…");
    }

    #[test]
    fn in_process_instances_status_and_empty_results() {
        let page = json!({"instances": [
            {"handle": "tests-1", "goal": "Run tests", "model": "vendor/m", "status": "err",
             "run_id": "r", "started_at": "2026-12-04T12:02:09Z"},
            {"handle": "docs-2", "goal": "Docs", "model": "vendor/m", "status": "ok",
             "run_id": "r2", "started_at": "2026-12-04T13:02:09Z"}],
            "truncated": 5, "total": 7, "next_cursor": "docs-2", "spawn_token": "t"});
        let data = parse("flow.instances", None, &page).unwrap();
        assert_eq!(data.headers[0].1, "2 of 7 · older available");
        let status = column_of(&data, "status");
        assert_eq!(cell_text(&data.rows[0].cells[status]), "✗ err");
        assert_eq!(data.rows[1].cells[status][0].tone, Tone::Success);

        let none = json!({"session_id": "x", "instances": [], "next_cursor": null, "total": 0, "catalog_revision": null});
        let empty = parse("flow.instances", None, &none).unwrap();
        assert!(empty.rows.is_empty() && empty.cursor.is_none());
        assert_eq!(empty.headers[0].1, "0 instances");
        // A shape from another tool or a future runtime keeps the plain card.
        assert!(parse("flow.instances", None, &json!({"instances": "x"})).is_none());
        assert!(
            parse(
                "flow.instances",
                None,
                &json!({"instances": [{"handle": 1}]})
            )
            .is_none()
        );
        assert!(parse("fs.read", None, &json!({})).is_none());
    }

    #[test]
    fn flow_status_has_both_forms() {
        let mut observed = persistent("running", Some("Review"), true);
        observed["control"] = json!({"pending_input_count": 2});
        let data = parse("flow.status", None, &observed).unwrap();
        assert_eq!(data.rows.len(), 1);
        // `loaded` is not part of an observation, so the column is empty and drops out.
        assert!(data.rows[0].cells[column_of(&data, "loaded")].is_empty());
        assert!(data.columns.iter().any(|c| c.label == "last event"));
        assert_eq!(data.facts[0].value, "2 inputs");

        let child = json!({"handle": "tests-1", "status": "err", "goal": "Run tests",
                           "error": "tool `test.run` failed"});
        let data = parse("flow.status", None, &child).unwrap();
        assert_eq!(data.facts[0].tone, Tone::Error);
        assert_eq!(cell_text(&data.rows[0].cells[1]), "✗ err");
    }

    #[test]
    fn sessions_flow_files_and_git_log_rows() {
        let id = uuid::Uuid::now_v7().to_string();
        let page = json!({"sessions": [
            {"session_id": id, "title": "整理发布说明", "project_root": "/Users/a/Projects/atman/crates/x",
             "status": "running", "flow_count": 5, "default_flow": null, "loaded_flows": 2,
             "catalog": null, "trailing_bytes": 0, "unavailable": null},
            {"session_id": uuid::Uuid::new_v4().to_string(), "title": null, "project_root": null,
             "status": "unavailable", "flow_count": null, "loaded_flows": null,
             "unavailable": "index unreadable"}],
            "next_cursor": null, "total": 2});
        let data = parse("flow.sessions", None, &page).unwrap();
        let col = |label| column_of(&data, label);
        assert_eq!(cell_text(&data.rows[0].cells[col("project")]), "…/crates/x");
        assert_eq!(cell_text(&data.rows[0].cells[col("flows")]), "5");
        assert_ne!(cell_text(&data.rows[0].cells[col("created")]), "—");
        // UUIDv4 carries no time.
        assert_eq!(cell_text(&data.rows[1].cells[col("created")]), "—");
        assert_eq!(data.headers[0].1, "2 sessions");

        let files = json!([{"file": "subagent.at", "description": "Roles", "scope": "user",
            "source_path": "/h/subagent.at", "flows": [
              {"name": "research", "ref": "subagent.at@research", "params": [
                {"name": "task", "ty": "str", "default": null},
                {"name": "depth", "ty": "int", "default": 2}]}]}]);
        let data = parse("flow.list", None, &files).unwrap();
        assert_eq!(data.headers[0].1, "1 file · 1 flow");
        assert_eq!(
            data.rows[0].details[0].value,
            "research  (task: str, depth: int = 2)"
        );

        let log = json!({"commits": [
            {"sha": "ffcbb356aaaa", "author": "benignx <dev@example.com>", "date": "1796395980",
             "message": "♻️(runtime): share the spawn permit", "stats": {"files": 3, "insertions": 142, "deletions": 8}},
            {"sha": "0e7f55b3bbbb", "author": "Dana", "date": "bad", "message": "docs",
             "stats": {"files": 0, "insertions": 0, "deletions": 0}}],
            "diff": "diff --git", "files": []});
        let data = parse("git.log", Some(&json!({"limit": 2})), &log).unwrap();
        assert_eq!(data.headers[0].1, "2 commits · limit");
        assert_eq!(cell_text(&data.rows[0].cells[0]), "ffcbb35");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "benignx");
        assert_eq!(cell_text(&data.rows[0].cells[4]), "+142 −8");
        assert_eq!(cell_text(&data.rows[1].cells[3]), "—");
        assert_eq!(cell_text(&data.rows[1].cells[4]), "—");
        let default_limit = parse("git.log", None, &log).unwrap();
        assert_eq!(default_limit.headers[0].1, "2 commits");
    }
    /// The five real tables, each with every column filled.
    fn real_tables() -> Vec<(&'static str, TableData)> {
        // (tool, table) in the order of `expected_columns`.
        let id = "01a24c00-1111-7222-8333-444455556666";
        let mut observed = persistent("running", Some("Review parse.rs"), true);
        observed["control"] = json!({"pending_input_count": 2});
        // The widest status word and a five digit revision, so the columns need their full caps.
        let mut wide = persistent("interrupted", Some("Review parse.rs"), true);
        wide["revision"] = json!(12345);
        let page = json!({
            "session_id": "01a23f91-9593-74b3-a805-7fce6020de67",
            "instances": [wide], "next_cursor": null, "total": 1, "catalog_revision": null});
        let in_process = json!({"instances": [{"handle": "tests-1", "goal": "Run the tests",
            "model": "vendor/reasoning-model-large", "status": "interrupted",
            "started_at": "2026-12-04T14:58:41Z"}], "truncated": 0});
        let sessions = json!({"sessions": [
            {"session_id": id, "title": "整理发布说明", "project_root": "/Users/a/Projects/atman/crates/x",
             "status": "running", "flow_count": 5, "default_flow": null, "loaded_flows": 2,
             "catalog": null, "trailing_bytes": 0, "unavailable": null}],
            "next_cursor": null, "total": 1});
        let files = json!([{"file": "subagent.at", "description": "Roles for sub agents", "scope": "user",
            "source_path": "/h/subagent.at", "flows": [
              {"name": "research", "ref": "subagent.at@research", "params": []}]}]);
        let log = json!({"commits": [
            {"sha": "ffcbb356aaaa", "author": "benignx <dev@example.com>", "date": "1796395980",
             "message": "♻(runtime): share the spawn permit", "stats": {"files": 3, "insertions": 1234, "deletions": 567}}],
            "diff": "", "files": []});
        [
            ("flow.instances", json!({}), page),
            ("flow.instances", json!({}), in_process),
            ("flow.status", json!({}), observed),
            ("flow.sessions", json!({}), sessions),
            ("flow.list", json!({}), files),
            ("git.log", json!({"limit": 1}), log),
        ]
        .into_iter()
        .map(|(tool, input, result)| (tool, parse(tool, Some(&input), &result).expect(tool)))
        .collect()
    }

    /// Column labels in the header row of the collapsed card at `target` columns.
    fn kept_columns(data: &TableData, target: usize) -> Vec<String> {
        let line = data
            .body(target, ratatui::style::Color::Reset, false)
            .remove(0);
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        text.split("  ")
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn real_tables_keep_every_row_at_the_target_width_and_drop_columns_in_priority_order() {
        for (tool, data) in real_tables() {
            for target in [40, 60, 100] {
                for expanded in [false, true] {
                    for line in data.body(target, ratatui::style::Color::Reset, expanded) {
                        assert_eq!(
                            crate::width::spans_width(line.spans.iter()),
                            target,
                            "{tool} at {target}"
                        );
                    }
                }
                // Whatever is dropped has a higher drop number than anything kept with a number.
                let kept = kept_columns(&data, target);
                let drop_of = |label: &str| {
                    data.columns
                        .iter()
                        .find(|c| c.label == label)
                        .map(|c| c.drop)
                };
                let kept_drop = kept
                    .iter()
                    .filter_map(|l| drop_of(l))
                    .filter(|d| *d > 0)
                    .max();
                let dropped_drop = data
                    .columns
                    .iter()
                    .filter(|c| !kept.iter().any(|l| l == c.label) && c.drop > 0)
                    .map(|c| c.drop)
                    .min();
                if let (Some(kept), Some(dropped)) = (kept_drop, dropped_drop) {
                    assert!(dropped > kept, "{tool} at {target}: {kept:?}");
                }
            }
        }
        // Worked from the caps and drop numbers: the body is 96 wide at 100 columns, 52 at 60 and
        // 36 at 40. flow.instances needs 59 at 60, so only `loaded` goes (51 fits); the flow
        // review that expected `rev` to go too counted 53.
        let expected = [
            (
                "name|status|rev|loaded|activity",
                "name|status|rev|activity",
                "name|status",
            ),
            (
                "goal|model|status|started",
                "goal|status|started",
                "goal|status",
            ),
            (
                "name|status|rev|last event",
                "name|status|rev|last event",
                "name|status",
            ),
            (
                "title|status|flows|loaded|created|project",
                "title|status|flows|project",
                "title|status|flows",
            ),
            (
                "file|scope|flows|description",
                "file|scope|flows|description",
                "file|scope|flows",
            ),
            (
                "sha|message|author|date|change",
                "sha|message|date|change",
                "sha|message",
            ),
        ];
        let tables = real_tables();
        assert_eq!(tables.len(), expected.len());
        for ((tool, data), (wide, medium, narrow)) in tables.iter().zip(expected) {
            for (target, want) in [(100, wide), (60, medium), (40, narrow)] {
                assert_eq!(
                    kept_columns(data, target).join("|"),
                    want,
                    "{tool} at {target}"
                );
            }
        }
    }
}

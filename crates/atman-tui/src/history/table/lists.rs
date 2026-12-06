//! Table data for tools whose result is a list of records: the `git` lists, `web.search`, `mcp`
//! status and tools, timers, todos and the other listings.
//!
//! These build the same width-free [`TableData`] as the parsers in the parent module and share its
//! rules: they run when the result is installed, a result of another shape gives `None`, and every
//! string is one clean line. Values that can hold a credential (URLs with a login, error text,
//! command lines, timer content) go through [`redact`] or [`safe_url`] first.

use super::*;
use crate::history::summary::{is_secret_key, size_label};
use atman_runtime::presentation::{HIDDEN, redact_line as redact, safe_url};

pub(super) fn parse(tool: &str, input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    match tool {
        "web.search" => web_search(input, parsed),
        "flow.search" => flow_search(input, parsed),
        "mcp.status" => mcp_status(parsed),
        "mcp.tools" => mcp_tools(parsed),
        "timer.list" => timer_list(parsed),
        "memory.todo.list" => todo_list(parsed),
        "permission.list" => permission_list(parsed),
        "bash.list" => bash_list(parsed),
        "term.list" => term_list(parsed),
        "task.list" => task_list(parsed),
        "image.generate" | "audio.generate" | "video.generate" => media(parsed),
        "memory.history.search" => history_search(input, parsed),
        "memory.fetch_confessions" => confessions(parsed),
        "git.status" => git_status(parsed),
        "git.branch.list" => git_branches(parsed),
        "git.tag.list" => git_tags(parsed),
        "git.remote.list" => git_remotes(parsed),
        "rule.fetch" => rule_index(input, parsed),
        "git.worktree.list" => git_worktrees(parsed),
        _ => None,
    }
}

/// One clean segment; no text gives an empty cell, so a column with no text anywhere is left out.
fn plain(cell: &str, tone: Tone) -> Cell {
    let cell = one_line(cell);
    if cell.is_empty() {
        Vec::new()
    } else {
        vec![seg(cell, tone)]
    }
}

/// A glyph and a word in one colour.
fn badge(glyph: &str, tone: Tone, word: &str) -> Cell {
    vec![
        seg(glyph, tone),
        seg(" ", Tone::Meta),
        seg(one_line(word), tone),
    ]
}

fn headers(
    subject: Option<String>,
    long: &str,
    short: &str,
    count: usize,
) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    if subject.is_some() {
        out.push((subject, long.to_owned()));
    }
    out.push((None, long.to_owned()));
    if short != long {
        out.push((None, short.to_owned()));
    }
    out.push((None, count.to_string()));
    out
}

fn table(
    heading: &'static str,
    headers: Vec<(Option<String>, String)>,
    columns: Vec<Column>,
    rows: Vec<Row>,
    empty: &'static str,
    hint: &'static str,
) -> TableData {
    TableData {
        heading,
        headers,
        columns,
        rows,
        facts: Vec::new(),
        cursor: None,
        empty,
        hint,
    }
}

fn change_row(area: &str, area_tone: Tone, path: &str, change: &str) -> Row {
    let tone = match change {
        "modified" => Tone::Value,
        "new" => Tone::Success,
        "deleted" => Tone::Error,
        "renamed" => Tone::Accent,
        _ => Tone::Meta,
    };
    Row {
        cells: vec![
            plain(area, area_tone),
            plain(change, tone),
            plain(path, Tone::Value),
        ],
        details: vec![Field::new("path", one_line(path))],
    }
}

/// `git.status`: staged, unstaged and new files in the tool's order. A file edited after staging
/// is in both lists and gets a row in each. The result has no branch name or ahead/behind count.
fn git_status(parsed: &Value) -> Option<TableData> {
    let staged = parsed.get("staged")?.as_array()?;
    let unstaged = parsed.get("unstaged")?.as_array()?;
    let untracked = parsed.get("untracked")?.as_array()?;
    let mut rows = Vec::new();
    for (area, tone, entries) in [
        ("staged", Tone::Success, staged),
        ("unstaged", Tone::Warn, unstaged),
    ] {
        for entry in entries {
            rows.push(change_row(
                area,
                tone,
                text(entry, "path")?,
                text(entry, "status")?,
            ));
        }
    }
    for path in untracked {
        rows.push(change_row("new", Tone::Meta, path.as_str()?, "new"));
    }
    let changes = plural(rows.len(), "change", "changes");
    let long = format!(
        "{changes} · {} staged · {} unstaged · {} new",
        staged.len(),
        unstaged.len(),
        untracked.len()
    );
    let mut data = table(
        "status",
        headers(None, &long, &changes, rows.len()),
        vec![
            column("area", Sizing::Fixed(8), Align::Left, 0),
            column("change", Sizing::Fixed(8), Align::Left, 2),
            flex("path", 1, 16),
        ],
        rows,
        "clean — nothing to commit",
        "full paths",
    );
    if data.rows.is_empty() {
        data.headers = vec![(None, "clean".into())];
    }
    Some(data)
}

/// `git.branch.list`: local branches, the current one marked. The full sha and the tracking name
/// are under the row.
fn git_branches(parsed: &Value) -> Option<TableData> {
    let list = parsed.as_array()?;
    let mut current = None;
    let rows = list
        .iter()
        .map(|branch| {
            let name = text(branch, "name")?;
            let is_current = branch.get("current")?.as_bool()?;
            if is_current {
                current = Some(one_line(name));
            }
            let sha = text(branch, "sha");
            let upstream = text(branch, "upstream");
            let mut shown = seg(one_line(name), Tone::Value);
            shown.bold = is_current;
            let mut details = Vec::new();
            if let Some(sha) = sha {
                details.push(Field::new("sha", one_line(sha)));
            }
            details.push(Field::new(
                "track",
                upstream.map_or_else(|| "no upstream".to_owned(), one_line),
            ));
            Some(Row {
                cells: vec![
                    if is_current {
                        vec![seg("●", Tone::Accent)]
                    } else {
                        Vec::new()
                    },
                    vec![shown],
                    sha.map_or_else(dash, |sha| {
                        plain(&sha.chars().take(7).collect::<String>(), Tone::Meta)
                    }),
                    upstream.map_or_else(dash, |upstream| plain(upstream, Tone::Meta)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let local = format!("{} local", rows.len());
    Some(table(
        "branches",
        headers(
            current.map(|name| format!("on {name}")),
            &local,
            &local,
            rows.len(),
        ),
        vec![
            column("", Sizing::Fixed(1), Align::Left, 0),
            flex("branch", 2, 10),
            column("sha", Sizing::Fixed(7), Align::Left, 1),
            Column {
                drop: 2,
                ..flex("upstream", 1, 12)
            },
        ],
        rows,
        "(no local branches)",
        "full shas",
    ))
}

/// `git.tag.list`: bare tag names. The tool returns no sha or date.
fn git_tags(parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .as_array()?
        .iter()
        .map(|tag| {
            Some(Row {
                cells: vec![plain(tag.as_str()?, Tone::Value)],
                details: Vec::new(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = plural(rows.len(), "tag", "tags");
    Some(table(
        "tags",
        headers(None, &count, &count, rows.len()),
        vec![flex("tag", 1, 8)],
        rows,
        "(no tags)",
        "names",
    ))
}

/// `git.remote.list`: name and fetch URL; a different push URL is under the row. URLs lose their
/// login and secret query values.
fn git_remotes(parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .as_array()?
        .iter()
        .map(|remote| {
            let name = text(remote, "name")?;
            let fetch = text(remote, "url").map(safe_url);
            let push = text(remote, "push_url").map(safe_url);
            let mut details = Vec::new();
            if let Some(fetch) = &fetch {
                details.push(Field::new("fetch", fetch.clone()));
            }
            if let Some(push) = push.filter(|push| Some(push) != fetch.as_ref()) {
                details.push(Field::new("push", push));
            }
            Some(Row {
                cells: vec![
                    plain(name, Tone::Value),
                    fetch.map_or_else(dash, |url| plain(&url, Tone::Meta)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = plural(rows.len(), "remote", "remotes");
    Some(table(
        "remotes",
        headers(None, &count, &count, rows.len()),
        vec![
            column("remote", Sizing::Fixed(12), Align::Left, 0),
            flex("url", 1, 16),
        ],
        rows,
        "(no remotes)",
        "full urls",
    ))
}

/// `rule.fetch` by query or with no argument: `[{name, description, scope, source, source_path}]`.
/// The source path is under the row; the rule text is never part of the index.
fn rule_index(input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .as_array()?
        .iter()
        .map(|rule| {
            let name = text(rule, "name")?;
            let mut details = Vec::new();
            if let Some(path) = text(rule, "source_path") {
                details.push(Field::new("path", path));
            }
            Some(Row {
                cells: vec![
                    plain(name, Tone::Value),
                    text(rule, "scope").map_or_else(dash, |scope| plain(scope, Tone::Meta)),
                    text(rule, "source").map_or_else(dash, |source| plain(source, Tone::Accent)),
                    text(rule, "description").map_or_else(dash, |text| plain(text, Tone::Meta)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = plural(rows.len(), "match", "matches");
    let query = input
        .and_then(|input| input.get("query"))
        .and_then(Value::as_str)
        .map(|query| format!("\"{}\"", one_line(query)));
    Some(table(
        "rules",
        headers(query, &count, &count, rows.len()),
        vec![
            column("name", Sizing::Fixed(24), Align::Left, 0),
            column("scope", Sizing::Fixed(7), Align::Left, 1),
            column("source", Sizing::Fixed(7), Align::Left, 2),
            flex("description", 1, 14),
        ],
        rows,
        "(no rules match)",
        "source paths",
    ))
}

/// `git.worktree.list`: the first entry is the main working tree. Lock and prune reasons are under
/// the row.
fn git_worktrees(parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .as_array()?
        .iter()
        .map(|entry| {
            let path = text(entry, "path")?;
            let branch = text(entry, "branch").map(|branch| {
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_owned()
            });
            let head = text(entry, "head");
            let flag = |key: &str| entry.get(key).and_then(Value::as_bool) == Some(true);
            let locked = entry.get("locked").filter(|value| !value.is_null());
            let prunable = entry.get("prunable").filter(|value| !value.is_null());
            let mut state: Vec<(&str, Tone)> = Vec::new();
            if flag("bare") {
                state.push(("bare", Tone::Meta));
            }
            if flag("detached") {
                state.push(("detached", Tone::Meta));
            }
            if locked.is_some() {
                state.push(("locked", Tone::Warn));
            }
            if prunable.is_some() {
                state.push(("prunable", Tone::Warn));
            }
            let mut state_cell: Cell = Vec::new();
            for (word, tone) in state {
                if !state_cell.is_empty() {
                    state_cell.push(seg(" · ", Tone::Meta));
                }
                state_cell.push(seg(word, tone));
            }
            let mut details = vec![Field::new("path", one_line(path))];
            if let Some(head) = head {
                details.push(Field::new("head", one_line(head)));
            }
            for (label, reason) in [("locked", locked), ("prune", prunable)] {
                if let Some(reason) = reason.and_then(Value::as_str).filter(|r| !r.is_empty()) {
                    details.push(Field::new(label, redact(reason)).tone(Tone::Warn));
                }
            }
            Some(Row {
                cells: vec![
                    plain(&short_path(path), Tone::Value),
                    branch.map_or_else(dash, |branch| plain(&branch, Tone::Accent)),
                    head.map_or_else(dash, |head| {
                        plain(&head.chars().take(7).collect::<String>(), Tone::Meta)
                    }),
                    state_cell,
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = plural(rows.len(), "worktree", "worktrees");
    Some(table(
        "worktrees",
        headers(None, &count, &count, rows.len()),
        vec![
            flex("path", 2, 16),
            column("branch", Sizing::Fixed(22), Align::Left, 1),
            column("head", Sizing::Fixed(7), Align::Left, 2),
            column("state", Sizing::Fixed(18), Align::Left, 3),
        ],
        rows,
        "(no worktrees)",
        "full paths",
    ))
}

/// Milliseconds since the epoch as a local clock time, or a dash.
fn millis_cell(millis: Option<i64>, tone: Tone) -> Cell {
    millis
        .and_then(DateTime::from_timestamp_millis)
        .map_or_else(dash, |at| plain(&local(at, false), tone))
}

/// The end of a process that exited: a zero exit code is a success, a missing one (a log file left
/// by an earlier run) is neutral.
fn exit_badge(code: Option<i64>) -> Cell {
    match code {
        Some(0) => badge("✓", Tone::Success, "exited"),
        Some(code) => badge("✗", Tone::Error, &format!("exit {code}")),
        None => badge("○", Tone::Meta, "exited"),
    }
}

/// `bash.list`: background processes, in the order the runtime lists them. Only `all=true` adds
/// the logs of earlier runs, which have no exit code and show the log's file time.
fn bash_list(parsed: &Value) -> Option<TableData> {
    let mut running = 0;
    let rows = parsed
        .as_array()?
        .iter()
        .map(|process| {
            let handle = text(process, "handle")?;
            let status = text(process, "status")?;
            let code = process.get("exit_code").and_then(Value::as_i64);
            let state = match status {
                "running" => {
                    running += 1;
                    badge("◐", Tone::Accent, "running")
                }
                "exited" => exit_badge(code),
                "timed_out" => badge("⏱", Tone::Warn, "timed out"),
                "killed" => badge("⊘", Tone::Subtle, "killed"),
                "failed" => badge("✗", Tone::Error, "failed"),
                other => badge("?", Tone::Meta, other),
            };
            let live = process.get("live").and_then(Value::as_bool);
            let bytes = process.get("bytes_total").and_then(Value::as_u64);
            let mut details = vec![Field::new("handle", one_line(handle))];
            if let Some(live) = live {
                details.push(Field::new(
                    "live",
                    if live { "yes" } else { "no, log only" },
                ));
            }
            Some(Row {
                cells: vec![
                    plain(handle, Tone::Value),
                    state,
                    millis_cell(
                        process.get("started_at").and_then(Value::as_i64),
                        Tone::Meta,
                    ),
                    bytes.map_or_else(dash, |bytes| plain(&size_label(bytes as usize), Tone::Meta)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let all = plural(rows.len(), "process", "processes");
    let long = if running > 0 {
        format!("{all} · {running} running")
    } else {
        all.clone()
    };
    Some(table(
        "processes",
        headers(None, &long, &all, rows.len()),
        vec![
            flex("handle", 1, 12),
            column("status", Sizing::Fixed(12), Align::Left, 0),
            column("started", Sizing::Fixed(11), Align::Right, 1),
            column("output", Sizing::Fixed(8), Align::Right, 2),
        ],
        rows,
        "(no background processes)",
        "full handles",
    ))
}

/// `term.list`: terminals of the session with the state the runtime reports.
fn term_list(parsed: &Value) -> Option<TableData> {
    let mut running = 0;
    let rows = parsed
        .get("terminals")?
        .as_array()?
        .iter()
        .map(|terminal| {
            let handle = text(terminal, "handle")?;
            let state = terminal.get("state")?;
            let (badge_cell, at) = match text(state, "kind")? {
                "running" => {
                    running += 1;
                    (badge("◐", Tone::Accent, "running"), state.get("started_at"))
                }
                "exited" => (
                    exit_badge(state.get("exit_code").and_then(Value::as_i64)),
                    state.get("ended_at"),
                ),
                "failed" => (badge("✗", Tone::Error, "failed"), state.get("ended_at")),
                "killed" => (badge("⊘", Tone::Subtle, "killed"), state.get("ended_at")),
                other => (badge("?", Tone::Meta, other), None),
            };
            let mut details = vec![Field::new("handle", one_line(handle))];
            if let Some(error) = text(state, "error") {
                details.push(Field::new("error", redact(error)).tone(Tone::Error));
            }
            Some(Row {
                cells: vec![
                    plain(handle, Tone::Value),
                    badge_cell,
                    state
                        .get("pid")
                        .and_then(Value::as_u64)
                        .map_or_else(Vec::new, |pid| plain(&pid.to_string(), Tone::Meta)),
                    millis_cell(at.and_then(Value::as_i64), Tone::Meta),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let all = plural(rows.len(), "terminal", "terminals");
    let long = if running > 0 {
        format!("{all} · {running} running")
    } else {
        all.clone()
    };
    Some(table(
        "terminals",
        headers(None, &long, &all, rows.len()),
        vec![
            flex("handle", 1, 12),
            column("status", Sizing::Fixed(12), Align::Left, 0),
            column("pid", Sizing::Fixed(7), Align::Right, 2),
            column("since", Sizing::Fixed(11), Align::Right, 1),
        ],
        rows,
        "(no terminals)",
        "full handles",
    ))
}

/// `1:05`, or `2h05m` from one hour on.
fn elapsed_text(millis: u64) -> String {
    let seconds = millis / 1000;
    if seconds < 3600 {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60)
    }
}

/// `task.list`: background tasks of the session. The label is a command line or a flow goal and can
/// hold a credential, so it is cleaned.
fn task_list(parsed: &Value) -> Option<TableData> {
    let mut running = 0;
    let rows = parsed
        .as_array()?
        .iter()
        .map(|task| {
            let id = text(task, "id")?;
            let status = text(task, "status")?;
            let label = redact(text(task, "label").unwrap_or(""));
            let state = match status {
                "running" => {
                    running += 1;
                    badge("◐", Tone::Accent, status)
                }
                "killing" => badge("◐", Tone::Warn, status),
                "ok" => badge("✓", Tone::Success, status),
                "err" => badge("✗", Tone::Error, status),
                "killed" => badge("⊘", Tone::Subtle, status),
                other => badge("?", Tone::Meta, other),
            };
            let mut details = vec![Field::new("id", one_line(id))];
            if let Some(source) = text(task, "source_handle") {
                details.push(Field::new("source", one_line(source)));
            }
            if let Some(how) = text(task, "termination") {
                details.push(Field::new("ended", one_line(how)));
            }
            if crate::width::width(&label) > 30 {
                details.push(Field::new("label", label.clone()));
            }
            Some(Row {
                cells: vec![
                    plain(text(task, "kind").unwrap_or(""), Tone::Meta),
                    plain(&label, Tone::Value),
                    state,
                    task.get("elapsed_ms")
                        .and_then(Value::as_u64)
                        .map_or_else(dash, |ms| plain(&elapsed_text(ms), Tone::Meta)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let all = plural(rows.len(), "task", "tasks");
    let long = if running > 0 {
        format!("{all} · {running} running")
    } else {
        all.clone()
    };
    Some(table(
        "tasks",
        headers(None, &long, &all, rows.len()),
        vec![
            column("kind", Sizing::Fixed(8), Align::Left, 2),
            flex("label", 1, 16),
            column("status", Sizing::Fixed(10), Align::Left, 0),
            column("elapsed", Sizing::Fixed(8), Align::Right, 1),
        ],
        rows,
        "(no background tasks)",
        "ids and sources",
    ))
}

/// `image.generate`, `audio.generate` and `video.generate`: the files that were saved, or the video
/// job that was started. The terminal shows no media, so the card names the file: the folder is
/// cut first and the file name stays whole. `bytes` is a number of bytes the tool counted.
fn media(parsed: &Value) -> Option<TableData> {
    let kind = text(parsed, "kind")?;
    let model = text(parsed, "model");
    let mut rows = Vec::new();
    if let Some(files) = parsed.get("files").and_then(Value::as_array) {
        for file in files {
            let path = text(file, "path")?;
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
            let mut details = vec![Field::new("path", one_line(path))];
            if let Some(model) = model {
                details.push(Field::new("model", one_line(model)));
            }
            if let Some(characters) = parsed.get("characters").and_then(Value::as_u64) {
                details.push(Field::new("text", format!("{characters} characters")));
            }
            rows.push(Row {
                cells: vec![
                    plain(text(file, "mime").unwrap_or(kind), Tone::Meta),
                    vec![
                        seg(format!("{}/", one_line(&short_path(folder))), Tone::Meta).shrink(),
                        seg(one_line(name), Tone::Value),
                    ],
                    file.get("bytes")
                        .and_then(Value::as_u64)
                        .map_or_else(dash, |bytes| {
                            plain(
                                &crate::history::summary::size_label(bytes as usize),
                                Tone::Meta,
                            )
                        }),
                ],
                details,
            });
        }
    } else if text(parsed, "status") == Some("running") {
        let handle = text(parsed, "handle")?;
        let mut details = vec![Field::new("task", one_line(text(parsed, "task_id")?))];
        if let Some(model) = model {
            details.push(Field::new("model", one_line(model)));
        }
        rows.push(Row {
            cells: vec![
                plain(kind, Tone::Meta),
                badge("◐", Tone::Accent, &format!("running · {handle}")),
                parsed
                    .get("seconds")
                    .and_then(Value::as_u64)
                    .map_or_else(dash, |seconds| plain(&format!("{seconds} s"), Tone::Meta)),
            ],
            details,
        });
    } else {
        return None;
    }
    let running = parsed.get("files").is_none();
    let long = if running {
        "started · result follows".to_owned()
    } else {
        plural(rows.len(), "file saved", "files saved")
    };
    Some(table(
        match kind {
            "image" => "image",
            "audio" => "audio",
            _ => "video",
        },
        headers(
            None,
            &long,
            if running { "started" } else { "saved" },
            rows.len(),
        ),
        vec![
            column("type", Sizing::Fixed(12), Align::Left, 1),
            flex("file", 1, 16),
            column("size", Sizing::Fixed(8), Align::Right, 0),
        ],
        rows,
        "(nothing saved)",
        "path and model",
    ))
}

/// `memory.history.search`: hits in the chat history, with the query words marked. Snippets are
/// chat text and can hold a pasted credential, so they are cleaned first.
fn history_search(input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    let query = query_of(input);
    let terms = query_terms(&query);
    let rows = parsed
        .get("hits")?
        .as_array()?
        .iter()
        .map(|hit| {
            let snippet = redact(text(hit, "snippet").unwrap_or(""));
            let ts = text(hit, "ts");
            let mut details = Vec::new();
            if let Some(session) = text(hit, "session_id") {
                details.push(Field::new("session", one_line(session)));
            }
            if let Some(seq) = hit.get("seq").and_then(Value::as_u64) {
                details.push(Field::new("seq", seq.to_string()));
            }
            if !snippet.is_empty() {
                details.push(Field::new("text", snippet.clone()));
            }
            Some(Row {
                cells: vec![
                    plain(text(hit, "kind")?, Tone::Accent),
                    marked(&snippet, &terms, Tone::Meta),
                    match rfc3339(hit.get("ts")) {
                        Some(at) => plain(&local(at, false), Tone::Meta),
                        None => ts.map_or_else(dash, |ts| plain(ts, Tone::Meta)),
                    },
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let total = parsed.get("total").and_then(Value::as_u64);
    let (long, short) = paged(rows.len(), total, false, "hit", "hits");
    let mut data = table(
        "history search",
        query_headers(&query, &long, &short, rows.len()),
        vec![
            column("kind", Sizing::Fixed(10), Align::Left, 2),
            flex("snippet", 1, 20),
            column("when", Sizing::Fixed(11), Align::Right, 1),
        ],
        rows,
        "(no matches)",
        "full text",
    );
    if let Some(total) = total.filter(|total| *total > data.rows.len() as u64) {
        let left = total - data.rows.len() as u64;
        data.facts
            .push(Field::new("more", format!("{left} more hits")).tone(Tone::Warn));
    }
    Some(data)
}

/// `memory.fetch_confessions`: recorded rule violations. What was done, why and the fix are under
/// the row.
fn confessions(parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .as_array()?
        .iter()
        .map(|record| {
            let trigger = text(record, "trigger")?;
            let rule = text(record, "rule_violated")?;
            let mut details = Vec::new();
            for (label, key) in [
                ("rule", "rule_violated"),
                ("did", "what_i_did"),
                ("why", "why"),
                ("fix", "mitigation"),
                ("id", "id"),
            ] {
                if let Some(value) = text(record, key).map(squash).filter(|v| !v.is_empty()) {
                    details.push(Field::new(label, value));
                }
            }
            Some(Row {
                cells: vec![plain(trigger, Tone::Value), plain(rule, Tone::Meta)],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let all = plural(rows.len(), "confession", "confessions");
    Some(table(
        "confessions",
        headers(None, &all, &all, rows.len()),
        vec![
            flex("trigger", 2, 16),
            Column {
                drop: 1,
                ..flex("rule", 2, 16)
            },
        ],
        rows,
        "(no confessions)",
        "full text",
    ))
}

/// Local date and time with seconds, for the lines under a row.
fn stamp(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%m-%d %H:%M:%S")
        .to_string()
}

/// The value of every secret key hidden, at any depth.
fn mask_secrets(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, inner)| {
                    let inner = if is_secret_key(key) {
                        Value::String(HIDDEN.into())
                    } else {
                        mask_secrets(inner)
                    };
                    (key.clone(), inner)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(mask_secrets).collect()),
        other => other.clone(),
    }
}

/// Timer content as the Timers window shows it: a string as written, any other JSON as compact
/// JSON, with credentials hidden.
fn timer_content(content: &Value) -> String {
    match content {
        Value::String(text) => redact(text),
        other => redact(&mask_secrets(other).to_string()),
    }
}

/// `timer.list`: scheduled timers by due time, then fired and cancelled ones, newest end first, as
/// the Timers window orders them. Times are clock times; the symbols are the window's.
fn timer_list(parsed: &Value) -> Option<TableData> {
    struct Timer {
        row: Row,
        scheduled: bool,
        key: (DateTime<Utc>, String),
    }
    let mut timers = parsed
        .as_array()?
        .iter()
        .map(|record| {
            let timer = record.get("timer")?;
            let id = text(timer, "id")?;
            let due = rfc3339(timer.get("due_at"))?;
            let set = rfc3339(record.get("scheduled_at"))?;
            let ended = rfc3339(record.get("ended_at"));
            let status = text(record, "status")?;
            let content = timer_content(timer.get("content")?);
            let (glyph, tone) = match status {
                "scheduled" => ("◔", Tone::Accent),
                "fired" => ("[x]", Tone::Success),
                "cancelled" => ("⊘", Tone::Subtle),
                _ => ("?", Tone::Meta),
            };
            let scheduled = status == "scheduled";
            let mut details = vec![
                Field::new("id", one_line(id)),
                Field::new("set", stamp(set)),
                Field::new("due", stamp(due)),
            ];
            if let Some(ended) = ended {
                details.push(Field::new("ended", stamp(ended)));
            }
            if crate::width::width(&content) > 30 {
                details.push(Field::new("content", content.clone()));
            }
            let when = if scheduled { Some(due) } else { ended };
            let row = Row {
                cells: vec![
                    vec![seg(glyph, tone)],
                    plain(&content, if scheduled { Tone::Value } else { Tone::Meta }),
                    when.map_or_else(dash, |at| {
                        plain(
                            &local(at, false),
                            if scheduled { Tone::Value } else { Tone::Meta },
                        )
                    }),
                    plain(&short_id(id), Tone::Subtle),
                ],
                details,
            };
            let key = if scheduled {
                (due, id.to_owned())
            } else {
                (ended.unwrap_or(set), id.to_owned())
            };
            Some(Timer {
                row,
                scheduled,
                key,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = |status: &str| {
        parsed.as_array().map_or(0, |list| {
            list.iter()
                .filter(|r| text(r, "status") == Some(status))
                .count()
        })
    };
    timers.sort_by(|a, b| {
        // Scheduled first, by due time; the rest by end time, newest first.
        b.scheduled
            .cmp(&a.scheduled)
            .then_with(|| match a.scheduled {
                true => a.key.cmp(&b.key),
                false => b.key.cmp(&a.key),
            })
    });
    let parts: Vec<String> = [
        (count("scheduled"), "scheduled"),
        (count("fired"), "fired"),
        (count("cancelled"), "cancelled"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, word)| format!("{n} {word}"))
    .collect();
    let all = plural(timers.len(), "timer", "timers");
    let long = if parts.is_empty() {
        all.clone()
    } else {
        parts.join(" · ")
    };
    let rows: Vec<Row> = timers.into_iter().map(|timer| timer.row).collect();
    Some(table(
        "timers",
        headers(None, &long, &all, rows.len()),
        vec![
            column("", Sizing::Fixed(3), Align::Left, 0),
            flex("content", 1, 14),
            column("when", Sizing::Fixed(11), Align::Right, 1),
            column("id", Sizing::Fixed(8), Align::Left, 2),
        ],
        rows,
        "(no timers)",
        "ids and times",
    ))
}

/// `memory.todo.list`: a todo has no title, so `where` is the first column and `why` the second.
/// The status word is the runtime's Debug name in lower case (`inprogress`).
fn todo_list(parsed: &Value) -> Option<TableData> {
    let (mut done, mut active) = (0, 0);
    let rows = parsed
        .as_array()?
        .iter()
        .map(|todo| {
            let place = text(todo, "where")?;
            let status = text(todo, "status")?;
            let (mark, tone) = match status {
                "pending" => ("[ ]", Tone::Value),
                "inprogress" => ("◐", Tone::Accent),
                "done" => ("[x]", Tone::Success),
                "cancelled" => ("⊘", Tone::Subtle),
                _ => ("?", Tone::Meta),
            };
            match status {
                "done" => done += 1,
                "inprogress" => active += 1,
                _ => {}
            }
            let finished = matches!(status, "done" | "cancelled");
            let mut shown = seg(
                one_line(place),
                if finished { Tone::Meta } else { Tone::Value },
            );
            shown.bold = status == "inprogress";
            let mut details = Vec::new();
            for (label, key) in [
                ("why", "why"),
                ("how", "how"),
                ("expect", "expected_result"),
            ] {
                if let Some(value) = text(todo, key).map(squash).filter(|v| !v.is_empty()) {
                    details.push(Field::new(label, value));
                }
            }
            details.push(Field::new("state", one_line(status)));
            if let Some(id) = text(todo, "id") {
                details.push(Field::new("id", one_line(id)));
            }
            Some(Row {
                cells: vec![
                    vec![seg(mark, tone)],
                    vec![shown],
                    plain(&squash(text(todo, "why").unwrap_or("")), Tone::Meta),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let todos = plural(rows.len(), "todo", "todos");
    let long = format!("{todos} · {done} done · {active} active");
    Some(table(
        "todos",
        headers(None, &long, &todos, rows.len()),
        vec![
            column("", Sizing::Fixed(3), Align::Left, 0),
            flex("where", 2, 14),
            Column {
                drop: 1,
                ..flex("why", 1, 14)
            },
        ],
        rows,
        "(no todos)",
        "full details",
    ))
}

/// `permission.list`: the requests this flow can see. Owned groups are facts under the table.
/// shortcut: a result with groups but no requests shows only the empty line; upgrade if that shows
/// up in real sessions.
fn permission_list(parsed: &Value) -> Option<TableData> {
    let mut pending = 0;
    let rows = parsed
        .get("requests")?
        .as_array()?
        .iter()
        .map(|request| {
            let id = text(request, "request_id")?;
            let tool = text(request, "tool_name")?;
            let state = text(request, "state")?;
            let (glyph, tone) = match state {
                "pending" => ("◐", Tone::Warn),
                "evaluating" => ("◐", Tone::Meta),
                "approved" => ("✓", Tone::Success),
                "denied" => ("✗", Tone::Error),
                "cancelled" => ("⊘", Tone::Subtle),
                _ => ("?", Tone::Meta),
            };
            pending += usize::from(state == "pending");
            let requested = rfc3339(request.get("requested_at"));
            let mut details = vec![Field::new("id", one_line(id))];
            for (label, key) in [("run", "requesting_run_id"), ("call", "tool_use_id")] {
                if let Some(value) = text(request, key) {
                    details.push(Field::new(label, one_line(value)));
                }
            }
            if let Some(revision) = request.get("revision").and_then(Value::as_u64) {
                details.push(Field::new("rev", revision.to_string()));
            }
            Some(Row {
                cells: vec![
                    badge(glyph, tone, state),
                    plain(tool, Tone::Value),
                    plain(text(request, "tier").unwrap_or(""), Tone::Meta),
                    text(request, "target")
                        .map_or_else(Vec::new, |target| plain(&short_id(target), Tone::Meta)),
                    time_cell(requested),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let groups = parsed.get("groups").and_then(Value::as_array);
    let facts = groups
        .into_iter()
        .flatten()
        .take(3)
        .filter_map(|group| {
            let label = text(group, "label")?;
            let count = group.get("request_ids").and_then(Value::as_array)?.len();
            Some(Field::new(
                "group",
                format!(
                    "{} · {}",
                    one_line(label),
                    plural(count, "request", "requests")
                ),
            ))
        })
        .collect::<Vec<_>>();
    let requests = plural(rows.len(), "request", "requests");
    let long = if pending > 0 {
        format!("{requests} · {pending} pending")
    } else {
        requests.clone()
    };
    let mut data = table(
        "permissions",
        headers(None, &long, &requests, rows.len()),
        vec![
            column("state", Sizing::Fixed(11), Align::Left, 0),
            flex("tool", 1, 14),
            column("tier", Sizing::Fixed(6), Align::Left, 2),
            column("target", Sizing::Fixed(10), Align::Left, 3),
            column("requested", Sizing::Fixed(11), Align::Right, 1),
        ],
        rows,
        "(no permission requests)",
        "ids and runs",
    );
    data.facts = facts;
    Some(data)
}

/// Whitespace of any kind collapsed to single spaces.
fn squash(text: &str) -> String {
    one_line(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `shown of total` labels for a page of a longer result: long (with `· more` when the tool has a
/// next page) and short. A complete result is just its count.
fn paged(shown: usize, total: Option<u64>, more: bool, one: &str, many: &str) -> (String, String) {
    match total.filter(|total| *total > shown as u64) {
        Some(total) => (
            format!(
                "{shown} of {total} {many}{}",
                if more { " · more" } else { "" }
            ),
            format!("{shown} of {total}"),
        ),
        None => {
            let all = plural(shown, one, many);
            (all.clone(), all)
        }
    }
}

/// The search words of the call input, on one line.
fn query_of(input: Option<&Value>) -> String {
    input
        .and_then(|input| input.get("query"))
        .and_then(Value::as_str)
        .map(squash)
        .unwrap_or_default()
}

/// Header variants with the query as the subject, then the short query, then none.
fn query_headers(
    query: &str,
    long: &str,
    short: &str,
    count: usize,
) -> Vec<(Option<String>, String)> {
    if query.is_empty() {
        return headers(None, long, short, count);
    }
    let cut = format!("\"{}\"", crate::width::truncate(query, 12));
    let mut out = vec![(Some(format!("\"{query}\"")), long.to_owned())];
    out.push((Some(cut), long.to_owned()));
    out.extend(headers(None, long, short, count));
    out
}

/// The host of a URL, without login or `www.`.
fn host_of(url: &str) -> String {
    let url = safe_url(url);
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// `web.search`: results in the provider's order. The query is read from the call input. `content`
/// can hold a whole page and is never read; the full URL, date and score are under the row.
fn web_search(input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    let query = query_of(input);
    let rows = parsed
        .as_array()?
        .iter()
        .enumerate()
        .map(|(index, hit)| {
            let title = text(hit, "title")?;
            let url = text(hit, "url")?;
            let snippet = squash(text(hit, "snippet").unwrap_or(""));
            let shown_url = safe_url(url);
            let mut details = vec![Field::new("url", shown_url)];
            if let Some(date) = text(hit, "published_date") {
                details.push(Field::new("date", one_line(date)));
            }
            if let Some(score) = hit.get("score").and_then(Value::as_f64) {
                details.push(Field::new("score", format!("{score:.2}")));
            }
            if !snippet.is_empty() {
                details.push(Field::new("about", snippet.clone()));
            }
            let host = host_of(url);
            Some(Row {
                cells: vec![
                    plain(&(index + 1).to_string(), Tone::Subtle),
                    plain(title, Tone::Value),
                    if host.is_empty() {
                        Vec::new()
                    } else {
                        plain(&host, Tone::Accent)
                    },
                    plain(&snippet, Tone::Meta),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let count = plural(rows.len(), "result", "results");
    Some(table(
        "web search",
        query_headers(&query, &count, &count, rows.len()),
        vec![
            column("#", Sizing::Fixed(2), Align::Right, 3),
            flex("title", 2, 14),
            column("site", Sizing::Fixed(16), Align::Left, 1),
            Column {
                drop: 2,
                ..flex("snippet", 3, 16)
            },
        ],
        rows,
        "(no results)",
        "urls and scores",
    ))
}

/// `flow.search`: installed flows that match, best first. `version` is a hash and is not drawn.
fn flow_search(input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    let query = query_of(input);
    let rows = parsed
        .get("items")?
        .as_array()?
        .iter()
        .map(|item| {
            let flow = text(item, "ref")?;
            let summary = squash(text(item, "summary").unwrap_or(""));
            let mut details = Vec::new();
            if let Some(path) = text(item, "source_path") {
                details.push(Field::new("path", one_line(path)));
            }
            if !summary.is_empty() {
                details.push(Field::new("about", summary.clone()));
            }
            Some(Row {
                cells: vec![
                    plain(flow, Tone::Value),
                    plain(text(item, "scope").unwrap_or(""), Tone::Meta),
                    plain(&summary, Tone::Meta),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let more = text(parsed, "next_cursor").is_some();
    let total = parsed.get("total").and_then(Value::as_u64);
    let (long, short) = paged(rows.len(), total, more, "flow", "flows");
    let mut data = table(
        "flow search",
        query_headers(&query, &long, &short, rows.len()),
        vec![
            flex("flow", 2, 16),
            column("scope", Sizing::Fixed(7), Align::Left, 2),
            Column {
                drop: 1,
                ..flex("summary", 3, 16)
            },
        ],
        rows,
        "(no flows match)",
        "full paths",
    );
    if more && let Some(total) = total {
        let left = total.saturating_sub(data.rows.len() as u64);
        data.facts
            .push(Field::new("more", format!("{left} more flows match")).tone(Tone::Warn));
    }
    Some(data)
}

/// Glyph and colour of an MCP server state, the ones of the MCP manager window.
fn mcp_state(state: &str) -> (&'static str, Tone) {
    match state {
        "connected" => ("●", Tone::Success),
        "connecting" => ("◐", Tone::Warn),
        "disabled" => ("◌", Tone::Subtle),
        "error" => ("✗", Tone::Error),
        "disconnected" => ("○", Tone::Subtle),
        "timeout" => ("⏱", Tone::Warn),
        "pending" => ("·", Tone::Subtle),
        _ => ("?", Tone::Meta),
    }
}

/// `mcp.status`: one row per server. Only the name, state, tool count and message are read; the
/// message is error text from the server and is cleaned of credentials.
fn mcp_status(parsed: &Value) -> Option<TableData> {
    let mut connected = 0;
    let mut failing = 0;
    let rows = parsed
        .as_array()?
        .iter()
        .map(|server| {
            let name = text(server, "name")?;
            let state = text(server, "state")?;
            let (glyph, tone) = mcp_state(state);
            match state {
                "connected" => connected += 1,
                "error" | "disconnected" | "timeout" => failing += 1,
                _ => {}
            }
            let message = text(server, "message")
                .map(redact)
                .filter(|message| !message.is_empty());
            let mut details = Vec::new();
            if crate::width::width(name) > MCP_NAME {
                details.push(Field::new("server", one_line(name)));
            }
            if let Some(message) = &message {
                details.push(Field::new("msg", message.clone()).tone(Tone::Error));
            }
            Some(Row {
                cells: vec![
                    vec![seg(glyph, tone)],
                    plain(name, Tone::Value),
                    vec![seg(
                        one_line(state),
                        if state == "connected" {
                            Tone::Meta
                        } else {
                            tone
                        },
                    )],
                    match server.get("tool_count").and_then(Value::as_u64) {
                        Some(count) if count > 0 => plain(&count.to_string(), Tone::Value),
                        _ => dash(),
                    },
                    message.map_or_else(Vec::new, |message| plain(&message, Tone::Error)),
                ],
                details,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let servers = plural(rows.len(), "server", "servers");
    let long = format!("{servers} · {connected} connected · {failing} failing");
    Some(table(
        "mcp servers",
        headers(None, &long, &servers, rows.len()),
        vec![
            column("", Sizing::Fixed(1), Align::Left, 0),
            column("server", Sizing::Fixed(MCP_NAME), Align::Left, 0),
            column("state", Sizing::Fixed(12), Align::Left, 2),
            column("tools", Sizing::Fixed(5), Align::Right, 1),
            Column {
                drop: 3,
                ..flex("message", 1, 12)
            },
        ],
        rows,
        "(no MCP servers configured)",
        "full messages",
    ))
}

const MCP_NAME: usize = 14;

/// `mcp.tools`: one page of the tools the servers offer. The input schema is not drawn.
fn mcp_tools(parsed: &Value) -> Option<TableData> {
    let rows = parsed
        .get("tools")?
        .as_array()?
        .iter()
        .map(|tool| {
            let description = squash(text(tool, "description").unwrap_or(""));
            Some(Row {
                cells: vec![
                    plain(text(tool, "name")?, Tone::Value),
                    plain(text(tool, "server").unwrap_or(""), Tone::Accent),
                    plain(&description, Tone::Meta),
                ],
                details: if description.is_empty() {
                    Vec::new()
                } else {
                    vec![Field::new("about", description)]
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let more = text(parsed, "next_cursor").is_some();
    let total = parsed.get("total").and_then(Value::as_u64);
    let (long, short) = paged(rows.len(), total, more, "tool", "tools");
    let mut data = table(
        "mcp tools",
        headers(None, &long, &short, rows.len()),
        vec![
            flex("tool", 2, 16),
            column("server", Sizing::Fixed(10), Align::Left, 2),
            Column {
                drop: 1,
                ..flex("description", 3, 16)
            },
        ],
        rows,
        "(no matching tools)",
        "descriptions",
    );
    if more && let Some(total) = total {
        let left = total.saturating_sub(data.rows.len() as u64);
        data.facts
            .push(Field::new("more", format!("{left} more tools match")).tone(Tone::Warn));
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cell_text(cell: &Cell) -> String {
        cell.iter().map(|seg| seg.text.as_str()).collect()
    }

    fn rendered(data: &TableData, target: usize, expanded: bool) -> Vec<String> {
        data.body(target, ratatui::style::Color::Reset, expanded)
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    /// Every row is the target width and the header fits, collapsed and expanded, at the three
    /// widths of the design (40, 60 and 100 columns).
    fn assert_widths(data: &TableData) {
        for target in [40, 60, 100] {
            for expanded in [false, true] {
                for line in data.body(target, ratatui::style::Color::Reset, expanded) {
                    assert_eq!(
                        crate::width::spans_width(line.spans.iter()),
                        target,
                        "{} at {target}",
                        data.heading
                    );
                }
            }
            let (left, right) = data.header(target, ratatui::style::Color::Reset);
            let header = crate::width::spans_width(left.iter().chain(right.iter()));
            assert!(
                header <= target - 4,
                "{} header {header} at {target}",
                data.heading
            );
            // The fold hint is not cut off.
            let last = rendered(data, target, false).pop().unwrap();
            assert!(
                !last.contains('▼') || last.trim_end().ends_with("expand"),
                "{last:?}"
            );
        }
    }

    /// The labels of the label row at `target` columns.
    fn kept(data: &TableData, target: usize) -> Vec<String> {
        rendered(data, target, false)[0]
            .split("  ")
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn marks(cell: &Cell) -> Vec<&str> {
        cell.iter()
            .filter(|seg| seg.tone == Tone::Accent && seg.bold)
            .map(|seg| seg.text.as_str())
            .collect()
    }

    fn tones(cell: &Cell) -> Vec<Tone> {
        cell.iter().map(|seg| seg.tone).collect()
    }

    #[test]
    fn git_status_rows_keep_the_area_order_colours_and_counts() {
        let result = json!({
            "staged": [{"path": "crates/atman-tui/src/history/table.rs", "status": "modified"},
                       {"path": "新しい.rs", "status": "new"},
                       {"path": "old.rs", "status": "deleted"}],
            "unstaged": [{"path": "crates/atman-tui/src/history/table.rs", "status": "modified"},
                         {"path": "moved.rs", "status": "renamed"}],
            "untracked": ["notes 笔记.md", "scratch.txt"],
        });
        let data = parse("git.status", None, &result).expect("table");
        assert_eq!(data.heading, "status");
        assert_eq!(
            data.headers[0].1,
            "7 changes · 3 staged · 2 unstaged · 2 new"
        );
        assert_eq!(data.headers[1].1, "7 changes");
        let area: Vec<String> = data.rows.iter().map(|r| cell_text(&r.cells[0])).collect();
        assert_eq!(
            area,
            [
                "staged", "staged", "staged", "unstaged", "unstaged", "new", "new"
            ]
        );
        // The edited-after-staging file has a row in each area.
        assert_eq!(
            cell_text(&data.rows[0].cells[2]),
            cell_text(&data.rows[3].cells[2])
        );
        // Staged is ok, unstaged is warn, new is muted; the change word has its own colour.
        assert_eq!(tones(&data.rows[0].cells[0]), [Tone::Success]);
        assert_eq!(tones(&data.rows[3].cells[0]), [Tone::Warn]);
        assert_eq!(tones(&data.rows[5].cells[0]), [Tone::Meta]);
        let change = |row: usize| tones(&data.rows[row].cells[1]);
        assert_eq!(change(0), [Tone::Value]);
        assert_eq!(change(1), [Tone::Success]);
        assert_eq!(change(2), [Tone::Error]);
        assert_eq!(change(4), [Tone::Accent]);
        assert_eq!(
            data.rows[0].details[0].value,
            "crates/atman-tui/src/history/table.rs"
        );
        assert_widths(&data);
        // When the card is too narrow for every column, the change word goes first.
        assert_eq!(kept(&data, 100), ["area", "change", "path"]);
        assert_eq!(kept(&data, 32), ["area", "path"]);

        let clean = parse(
            "git.status",
            None,
            &json!({"staged": [], "unstaged": [], "untracked": []}),
        )
        .unwrap();
        assert_eq!(clean.headers[0].1, "clean");
        assert_eq!(rendered(&clean, 60, false).len(), 1);
        assert!(rendered(&clean, 60, false)[0].contains("clean — nothing to commit"));
        assert_widths(&clean);
        // Another shape keeps the plain card.
        assert!(parse("git.status", None, &json!({"staged": []})).is_none());
        assert!(
            parse(
                "git.status",
                None,
                &json!({"staged": [{"path": "a"}], "unstaged": [], "untracked": []})
            )
            .is_none()
        );
    }

    #[test]
    fn git_branches_mark_the_current_branch_and_keep_the_full_sha_for_the_details() {
        let sha = "e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4c5d";
        let result = json!([
            {"name": "main", "sha": sha, "current": true, "upstream": "origin/main"},
            {"name": "feat/表格-cards", "sha": "9f8e7d6c5b4a39281706f5e4d3c2b1a099887766", "current": false, "upstream": null},
            {"name": "unborn", "sha": null, "current": false, "upstream": null},
        ]);
        let data = parse("git.branch.list", None, &result).expect("table");
        assert_eq!(
            data.headers[0],
            (Some("on main".to_owned()), "3 local".to_owned())
        );
        assert_eq!(cell_text(&data.rows[0].cells[0]), "●");
        assert!(data.rows[0].cells[1][0].bold && !data.rows[1].cells[1][0].bold);
        assert_eq!(cell_text(&data.rows[0].cells[2]), "e4f5a6b");
        assert_eq!(cell_text(&data.rows[0].cells[3]), "origin/main");
        assert_eq!(cell_text(&data.rows[1].cells[3]), "—");
        assert_eq!(cell_text(&data.rows[2].cells[2]), "—");
        let detail = |row: usize| -> Vec<(&str, &str)> {
            data.rows[row]
                .details
                .iter()
                .map(|f| (f.label, f.value.as_str()))
                .collect()
        };
        assert_eq!(detail(0), [("sha", sha), ("track", "origin/main")]);
        assert_eq!(detail(2), [("track", "no upstream")]);
        assert_widths(&data);
        // The upstream column goes before the sha column on a narrow card.
        assert_eq!(kept(&data, 100), ["branch", "sha", "upstream"]);
        assert_eq!(kept(&data, 32), ["branch", "sha"]);
        let none = parse("git.branch.list", None, &json!([])).unwrap();
        assert!(rendered(&none, 60, false)[0].contains("(no local branches)"));
        assert!(parse("git.branch.list", None, &json!([{"name": "x"}])).is_none());
    }

    #[test]
    fn git_tags_are_one_column_of_names() {
        let data = parse(
            "git.tag.list",
            None,
            &json!(["v1.9.0", "v1.10.0", "夜间-2026"]),
        )
        .unwrap();
        assert_eq!(data.headers[0].1, "3 tags");
        assert_eq!(data.columns.len(), 1);
        assert_eq!(cell_text(&data.rows[2].cells[0]), "夜间-2026");
        assert!(data.rows.iter().all(|row| row.details.is_empty()));
        assert_widths(&data);
        assert!(parse("git.tag.list", None, &json!([1])).is_none());
        let long: Vec<String> = (0..12).map(|n| format!("v1.{n}.0")).collect();
        let many = parse("git.tag.list", None, &json!(long)).unwrap();
        let collapsed = rendered(&many, 60, false);
        assert!(
            collapsed.last().unwrap().contains("3 more rows"),
            "{collapsed:?}"
        );
    }

    #[test]
    fn git_remotes_hide_logins_and_secret_query_values() {
        let result = json!([
            {"name": "origin", "url": "https://builder:ghp_SECRETvalue@github.com/org/repo.git",
             "push_url": null},
            {"name": "mirror", "url": "https://example.com/r.git?access_token=abc123&ref=main",
             "push_url": "ssh://git@example.com/r.git"},
            {"name": "local", "url": null, "push_url": null},
        ]);
        let data = parse("git.remote.list", None, &result).expect("table");
        let shown = format!("{data:?}");
        for secret in ["ghp_SECRETvalue", "builder", "abc123"] {
            assert!(!shown.contains(secret), "{secret} leaked: {shown}");
        }
        assert_eq!(
            cell_text(&data.rows[0].cells[1]),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            cell_text(&data.rows[1].cells[1]),
            "https://example.com/r.git?access_token=••••••••&ref=main"
        );
        assert_eq!(cell_text(&data.rows[2].cells[1]), "—");
        // A push URL equal to the fetch URL is not repeated; a different one is.
        assert_eq!(data.rows[0].details.len(), 1);
        assert_eq!(data.rows[1].details[1].label, "push");
        let expanded = rendered(&data, 100, true).join("\n");
        assert!(!expanded.contains("SECRET") && !expanded.contains("abc123"));
        assert_widths(&data);
        assert!(parse("git.remote.list", None, &json!([{"url": "x"}])).is_none());
    }

    #[test]
    fn rule_index_lists_name_scope_source_and_description() {
        let result = json!([
            {"name": "skill:code-review", "description": "Review a diff for correctness",
             "scope": "project", "source": "skill", "source_path": "/p/.claude/skills/code-review/SKILL.md"},
            {"name": "规则：代码风格", "description": "团队的代码风格说明，需要遵守。".repeat(3),
             "scope": "user", "source": "cursor", "source_path": "/h/.cursorrules"},
        ]);
        let data = parse("rule.fetch", Some(&json!({"query": "review"})), &result).expect("table");
        assert_eq!(data.heading, "rules");
        assert_eq!(cell_text(&data.rows[0].cells[0]), "skill:code-review");
        assert_eq!(cell_text(&data.rows[0].cells[1]), "project");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "skill");
        assert_eq!(data.rows[0].details[0].label, "path");
        assert_eq!(data.headers[0].0.as_deref(), Some("\"review\""));
        assert_widths(&data);
        // A rule without a name is not an index entry; the text of a rule is not a list.
        assert!(parse("rule.fetch", None, &json!([{"scope": "x"}])).is_none());
        assert!(parse("rule.fetch", None, &json!("# Rule")).is_none());
        let empty = parse("rule.fetch", None, &json!([])).expect("table");
        assert!(rendered(&empty, 60, false)[0].contains("no rules match"));
    }

    #[test]
    fn git_worktrees_show_branch_head_and_state_words() {
        let result = json!([
            {"path": "/Users/a/Projects/atman", "head": "dc7866522ebce9626a63c90616442dc2d0065560",
             "branch": "refs/heads/main", "detached": false, "bare": false, "locked": null, "prunable": null},
            {"path": "/tmp/review-d", "head": "0e7f55b3bbbb0000000000000000000000000000",
             "branch": null, "detached": true, "bare": false, "locked": "", "prunable": "gitdir file points to non-existent location"},
            {"path": "/Users/a/Projects/atman-wt/功能", "head": null, "branch": "refs/heads/feat/x",
             "detached": false, "bare": true, "locked": "reviewing", "prunable": null},
        ]);
        let data = parse("git.worktree.list", None, &result).expect("table");
        assert_eq!(data.headers[0].1, "3 worktrees");
        assert_eq!(cell_text(&data.rows[0].cells[0]), "…/Projects/atman");
        assert_eq!(cell_text(&data.rows[0].cells[1]), "main");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "dc78665");
        assert!(data.rows[0].cells[3].is_empty());
        assert_eq!(cell_text(&data.rows[1].cells[1]), "—");
        assert_eq!(
            cell_text(&data.rows[1].cells[3]),
            "detached · locked · prunable"
        );
        assert_eq!(data.rows[1].cells[3][2].tone, Tone::Warn);
        assert_eq!(cell_text(&data.rows[2].cells[3]), "bare · locked");
        assert_eq!(cell_text(&data.rows[2].cells[1]), "feat/x");
        assert_eq!(data.rows[2].details.last().unwrap().value, "reviewing");
        assert_widths(&data);
        assert!(parse("git.worktree.list", None, &json!([{"branch": "x"}])).is_none());
    }

    #[test]
    fn web_search_rows_show_host_snippet_and_keep_the_page_content_out() {
        let result = json!([
            {"title": "Task cancellation in Tokio", "url": "https://www.tokio.rs/tokio/topics/shutdown",
             "snippet": "Cancellation is cooperative:\n dropping a future stops it.",
             "content": "WHOLE PAGE TEXT", "published_date": "2026-03-14", "score": 0.923},
            {"title": "异步取消很难", "url": "https://user:pw123@blog.example.org/a?api_key=k1&p=2",
             "snippet": "为什么取消安全很重要，以及基于 drop 的取消如何丢失数据。"},
            {"title": "No host", "url": "", "snippet": ""},
        ]);
        let input = json!({"query": "  tokio cancellation  safety "});
        let data = parse("web.search", Some(&input), &result).expect("table");
        assert_eq!(data.heading, "web search");
        assert_eq!(
            data.headers[0],
            (
                Some("\"tokio cancellation safety\"".to_owned()),
                "3 results".to_owned()
            )
        );
        assert_eq!(data.headers[1].0.as_deref(), Some("\"tokio cance…\""));
        assert_eq!(cell_text(&data.rows[0].cells[0]), "1");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "tokio.rs");
        assert_eq!(
            cell_text(&data.rows[0].cells[3]),
            "Cancellation is cooperative: dropping a future stops it."
        );
        assert_eq!(cell_text(&data.rows[1].cells[2]), "blog.example.org");
        assert!(data.rows[2].cells[2].is_empty());
        let labels =
            |row: usize| -> Vec<&str> { data.rows[row].details.iter().map(|f| f.label).collect() };
        assert_eq!(labels(0), ["url", "date", "score", "about"]);
        assert_eq!(data.rows[0].details[2].value, "0.92");
        let shown = format!("{data:?}");
        for hidden in ["WHOLE PAGE", "pw123", "user:", "k1&"] {
            assert!(!shown.contains(hidden), "{hidden} in {shown}");
        }
        assert_eq!(
            data.rows[1].details[0].value,
            "https://blog.example.org/a?api_key=••••••••&p=2"
        );
        assert_widths(&data);
        // A card without a query has no subject; no hits is one line.
        let bare = parse("web.search", None, &result).unwrap();
        assert_eq!(bare.headers[0].0, None);
        let none = parse("web.search", Some(&input), &json!([])).unwrap();
        assert_eq!(none.headers[0].1, "0 results");
        assert_eq!(rendered(&none, 60, false).len(), 1);
        assert!(parse("web.search", None, &json!([{"title": "t"}])).is_none());
    }

    #[test]
    fn media_cards_name_the_saved_file_and_the_started_video() {
        let saved = json!({
            "kind": "image", "model": "img-1", "shown_to_model": false,
            "files": [{"path": "/Users/a/.atman/sessions/s1/media/0123abcd.png",
                       "mime": "image/png", "bytes": 245_760}],
            "note": "Saved."});
        let data = parse("image.generate", None, &saved).expect("table");
        assert_eq!(data.heading, "image");
        assert_eq!(data.headers[0].1, "1 file saved");
        assert_eq!(cell_text(&data.rows[0].cells[0]), "image/png");
        assert_eq!(cell_text(&data.rows[0].cells[1]), "…/s1/media/0123abcd.png");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "240 KB");
        assert_eq!(
            data.rows[0].details[0].value,
            "/Users/a/.atman/sessions/s1/media/0123abcd.png"
        );
        assert_widths(&data);
        // A narrow card cuts the folder and keeps the file name.
        assert!(
            rendered(&data, 40, false)
                .join("\n")
                .contains("0123abcd.png")
        );

        let speech = json!({"kind": "audio", "model": "tts-1", "characters": 11,
            "files": [{"path": "/s/media/a.mp3", "mime": "audio/mpeg", "bytes": 900}]});
        let data = parse("audio.generate", None, &speech).unwrap();
        assert_eq!(data.heading, "audio");
        assert_eq!(data.rows[0].details.last().unwrap().value, "11 characters");

        let started = json!({"kind": "video", "status": "running", "model": "vid-1",
            "seconds": 5, "handle": "media_ab12cd34", "task_id": "t-1"});
        let data = parse("video.generate", None, &started).unwrap();
        assert_eq!(data.headers[0].1, "started · result follows");
        assert_eq!(
            cell_text(&data.rows[0].cells[1]),
            "◐ running · media_ab12cd34"
        );
        assert_eq!(cell_text(&data.rows[0].cells[2]), "5 s");
        assert_widths(&data);

        // Text from the tool is one clean line, and another shape keeps the plain card.
        let rude = json!({"kind": "image", "files": [{"path": "/s/media/a\u{1b}[31m\nb.png", "mime": "image/png"}]});
        let shown = format!("{:?}", parse("image.generate", None, &rude).unwrap());
        assert!(!shown.contains('\u{1b}'));
        assert!(parse("image.generate", None, &json!({"kind": "image"})).is_none());
    }

    #[test]
    fn media_card_folder_and_name_carry_no_control_characters() {
        // Debug text escapes control characters, so look at the drawn text itself.
        let rude = json!({"kind": "image", "files": [
            {"path": "/h\u{1b}[31m/ev\u{7}il\n/media/a\u{1b}]0;x\u{7}.png", "mime": "image/png"}]});
        let data = parse("image.generate", None, &rude).unwrap();
        let drawn = cell_text(&data.rows[0].cells[1]);
        assert!(!drawn.chars().any(char::is_control), "{drawn:?}");
        assert!(drawn.contains("media/"), "{drawn:?}");
        for line in rendered(&data, 60, false) {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
    }

    #[test]
    fn flow_search_reads_refs_and_never_draws_the_version_hash() {
        let hash = "a1b2c3d4".repeat(8);
        let result = json!({
            "items": [{"ref": "subagent.at@research", "version": hash, "summary": "Research a topic\nand report",
                       "scope": "user", "source_path": "/h/subagent.at"},
                      {"ref": "spec.at@interview", "version": hash, "summary": "", "scope": "builtin",
                       "source_path": "/b/spec.at"}],
            "next_cursor": "fp:2", "total": 9, "catalog_fingerprint": hash});
        let data = parse("flow.search", Some(&json!({"query": "research"})), &result).unwrap();
        assert_eq!(data.heading, "flow search");
        assert_eq!(data.headers[0].1, "2 of 9 flows · more");
        assert_eq!(
            cell_text(&data.rows[0].cells[2]),
            "Research a topic and report"
        );
        assert_eq!(data.facts[0].value, "7 more flows match");
        assert!(!format!("{data:?}").contains("a1b2c3d4"));
        assert_eq!(data.rows[1].details.len(), 1);
        assert_widths(&data);
        let all = parse(
            "flow.search",
            None,
            &json!({"items": [], "next_cursor": null, "total": 0}),
        )
        .unwrap();
        assert_eq!(all.headers[0].1, "0 flows");
        assert!(parse("flow.search", None, &json!({"items": [{"scope": "x"}]})).is_none());
    }

    #[test]
    fn mcp_status_uses_the_manager_symbols_and_never_reads_env_or_hides_nothing_in_messages() {
        let states = [
            ("docs", "connected", 12, None, "●", Tone::Success),
            ("search", "connecting", 0, None, "◐", Tone::Warn),
            (
                "fs",
                "error",
                0,
                Some("spawn npx ENOENT API_KEY=abc123 Authorization: Bearer abcdefgh12345"),
                "✗",
                Tone::Error,
            ),
            (
                "legacy-server-with-a-long-name",
                "disconnected",
                0,
                Some("stdio closed"),
                "○",
                Tone::Subtle,
            ),
            (
                "slow",
                "timeout",
                0,
                Some("no response within 30s"),
                "⏱",
                Tone::Warn,
            ),
            ("off", "disabled", 0, None, "◌", Tone::Subtle),
            ("later", "pending", 0, None, "·", Tone::Subtle),
        ];
        let result: Vec<Value> = states
            .iter()
            .map(|(name, state, count, message, ..)| {
                json!({"name": name, "state": state, "tool_count": count, "message": message,
                       "env": {"GITHUB_TOKEN": "ghp_envsecret"}, "token": "tok_secret"})
            })
            .collect();
        let data = parse("mcp.status", None, &json!(result)).expect("table");
        assert_eq!(data.heading, "mcp servers");
        assert_eq!(data.headers[0].1, "7 servers · 1 connected · 3 failing");
        for (row, (_, state, _, _, glyph, tone)) in data.rows.iter().zip(states) {
            assert_eq!(cell_text(&row.cells[0]), glyph, "{state}");
            assert_eq!(row.cells[0][0].tone, tone, "{state}");
        }
        assert_eq!(cell_text(&data.rows[0].cells[3]), "12");
        assert_eq!(cell_text(&data.rows[1].cells[3]), "—");
        let shown = format!("{data:?}");
        for hidden in ["ghp_envsecret", "tok_secret", "abc123", "abcdefgh12345"] {
            assert!(!shown.contains(hidden), "{hidden} in {shown}");
        }
        assert!(cell_text(&data.rows[2].cells[4]).contains("API_KEY=••••••••"));
        // A name longer than the column is whole under the row.
        assert_eq!(data.rows[3].details[0].label, "server");
        assert_widths(&data);
        let wide = rendered(&data, 100, false)[0].clone();
        assert!(wide.contains("message") && wide.contains("tools"), "{wide}");
        assert_eq!(kept(&data, 32), ["server", "tools"]);
        // The older short result and other shapes keep the plain card.
        assert!(parse("mcp.status", None, &json!([{"name": "docs"}])).is_none());
        let none = parse("mcp.status", None, &json!([])).unwrap();
        assert!(rendered(&none, 60, false)[0].contains("no MCP servers configured"));
    }

    #[test]
    fn mcp_tools_show_one_page_and_what_is_left() {
        let result = json!({
            "tools": [{"name": "mcp.docs.search", "server": "docs", "tool": "search",
                       "description": "Search the docs\nby keyword.",
                       "input_schema": {"properties": {"api_token": {"default": "schema_secret"}}}},
                      {"name": "mcp.docs.page", "server": "docs", "tool": "page", "description": null}],
            "next_cursor": "mcp.docs.page", "total": 17});
        let data = parse("mcp.tools", None, &result).unwrap();
        assert_eq!(data.headers[0].1, "2 of 17 tools · more");
        assert_eq!(data.headers[1].1, "2 of 17");
        assert_eq!(
            cell_text(&data.rows[0].cells[2]),
            "Search the docs by keyword."
        );
        assert!(data.rows[1].cells[2].is_empty() && data.rows[1].details.is_empty());
        assert_eq!(data.facts[0].value, "15 more tools match");
        assert!(data.cursor.is_none());
        assert!(!format!("{data:?}").contains("schema_secret"));
        assert_widths(&data);
        let done = parse(
            "mcp.tools",
            None,
            &json!({"tools": [], "next_cursor": null, "total": 0}),
        );
        assert_eq!(done.unwrap().headers[0].1, "0 tools");
        assert!(parse("mcp.tools", None, &json!({"tools": [{"server": "x"}]})).is_none());
    }

    fn timer(id: &str, due: &str, content: Value, status: &str, ended: Option<&str>) -> Value {
        let mut record = json!({
            "timer": {"id": id, "due_at": due, "content": content},
            "scheduled_at": "2026-12-05T04:00:00Z", "status": status});
        if let Some(ended) = ended {
            record["ended_at"] = json!(ended);
        }
        record
    }

    #[test]
    fn timer_list_sorts_like_the_timers_window_and_uses_its_symbols() {
        let result = json!([
            timer(
                "a1b2c3d4-0000-7000-8000-000000000001",
                "2026-12-05T09:00:00Z",
                json!("Poll the deploy status"),
                "fired",
                Some("2026-12-05T09:00:01Z")
            ),
            timer(
                "b2c3d4e5-0000-7000-8000-000000000002",
                "2026-12-06T08:00:00Z",
                json!("later 稍后检查"),
                "scheduled",
                None
            ),
            timer(
                "c3d4e5f6-0000-7000-8000-000000000003",
                "2026-12-05T10:00:00Z",
                json!({"task": "nightly build", "api_token": "tok_timer_secret"}),
                "scheduled",
                None
            ),
            timer(
                "d4e5f6a7-0000-7000-8000-000000000004",
                "2026-12-05T12:00:00Z",
                json!("Stand-up summary with a long description that does not fit"),
                "cancelled",
                Some("2026-12-05T11:00:00Z")
            ),
            timer(
                "e5f6a7b8-0000-7000-8000-000000000005",
                "2026-12-05T13:00:00Z",
                json!("closed with the flow"),
                "cancelled",
                None
            ),
        ]);
        let data = parse("timer.list", None, &result).expect("table");
        assert_eq!(data.headers[0].1, "2 scheduled · 1 fired · 2 cancelled");
        // Scheduled by due time, then finished by end time, newest first; no end sorts by set time.
        let order: Vec<&str> = data.rows.iter().map(|r| &r.details[0].value[..8]).collect();
        assert_eq!(
            order,
            ["c3d4e5f6", "b2c3d4e5", "d4e5f6a7", "a1b2c3d4", "e5f6a7b8"]
        );
        let symbols: Vec<String> = data.rows.iter().map(|r| cell_text(&r.cells[0])).collect();
        assert_eq!(symbols, ["◔", "◔", "⊘", "[x]", "⊘"].map(String::from));
        assert_eq!(data.rows[0].cells[0][0].tone, Tone::Accent);
        assert_eq!(data.rows[2].cells[0][0].tone, Tone::Subtle);
        assert_eq!(data.rows[3].cells[0][0].tone, Tone::Success);
        // A cancelled timer without an end time shows a dash, not the due time.
        assert_eq!(cell_text(&data.rows[4].cells[2]), "—");
        // Clock times, never a countdown.
        let when = cell_text(&data.rows[0].cells[2]);
        assert!(!when.contains("in ") && when.contains(':'), "{when}");
        assert!(
            cell_text(&data.rows[0].cells[1]).contains("api_token")
                && !format!("{data:?}").contains("tok_timer_secret")
        );
        assert!(cell_text(&data.rows[0].cells[1]).contains("••••••••"));
        assert!(data.rows[2].details.iter().any(|f| f.label == "content"));
        assert!(!data.rows[1].details.iter().any(|f| f.label == "content"));
        assert_eq!(
            data.rows[0].details[0].value,
            "c3d4e5f6-0000-7000-8000-000000000003"
        );
        assert_widths(&data);
        let none = parse("timer.list", None, &json!([])).unwrap();
        assert_eq!(none.headers[0].1, "0 timers");
        assert!(parse("timer.list", None, &json!([{"timer": {"id": "x"}}])).is_none());
    }

    #[test]
    fn todo_list_marks_status_and_keeps_where_before_why() {
        let todo = |place: &str, why: &str, status: &str| {
            json!({"id": "7c1e0000-0000-7000-8000-000000000001", "where": place, "why": why,
                   "how": "Add the arm", "expected_result": "Cards", "status": status})
        };
        let result = json!([
            todo(
                "crates/atman-tui/src/history.rs",
                "Route the new result cards",
                "inprogress"
            ),
            todo("app.rs", "Failure truth", "pending"),
            todo("docs/变更.md", "Note the cards", "done"),
            todo("old_card.rs", "Remove it", "cancelled"),
            todo("odd.rs", "Future status", "blocked"),
        ]);
        let data = parse("memory.todo.list", None, &result).expect("table");
        assert_eq!(data.headers[0].1, "5 todos · 1 done · 1 active");
        let marks: Vec<String> = data.rows.iter().map(|r| cell_text(&r.cells[0])).collect();
        assert_eq!(marks, ["◐", "[ ]", "[x]", "⊘", "?"].map(String::from));
        let tone = |row: usize| data.rows[row].cells[0][0].tone;
        assert_eq!(
            [tone(0), tone(1), tone(2), tone(3)],
            [Tone::Accent, Tone::Value, Tone::Success, Tone::Subtle]
        );
        assert!(data.rows[0].cells[1][0].bold && !data.rows[1].cells[1][0].bold);
        assert_eq!(data.rows[2].cells[1][0].tone, Tone::Meta);
        assert_eq!(
            cell_text(&data.rows[0].cells[2]),
            "Route the new result cards"
        );
        let labels: Vec<&str> = data.rows[0].details.iter().map(|f| f.label).collect();
        assert_eq!(labels, ["why", "how", "expect", "state", "id"]);
        // The runtime's status word is shown as it is.
        assert_eq!(data.rows[0].details[3].value, "inprogress");
        assert_widths(&data);
        assert_eq!(kept(&data, 40), ["where", "why"]);
        assert_eq!(kept(&data, 30), ["where"]);
        assert!(parse("memory.todo.list", None, &json!([{"where": "x"}])).is_none());
    }

    #[test]
    fn permission_list_shows_requests_and_a_few_groups() {
        let request = |id: &str, state: &str, tool: &str| {
            json!({"request_id": id, "revision": 3, "requesting_run_id": "01a24c00-1111-7222-8333-444455556666",
                   "tool_use_id": "toolu_1", "tool_name": tool, "tier": "two", "state": state,
                   "target": if state == "pending" { json!("user") } else { Value::Null },
                   "requested_at": "2026-12-05T04:30:00+00:00"})
        };
        let groups: Vec<Value> = (1..=4)
            .map(|n| json!({"group_id": format!("g{n}"), "owner": "user", "label": format!("batch {n}"),
                            "request_ids": ["r1", "r2"], "created_at": "2026-12-05T04:30:00+00:00", "revision": 1}))
            .collect();
        let result = json!({"requests": [
            request("r1", "pending", "git.push"), request("r2", "approved", "fs.edit"),
            request("r3", "denied", "bash.spawn")], "groups": groups});
        let data = parse("permission.list", None, &result).expect("table");
        assert_eq!(data.headers[0].1, "3 requests · 1 pending");
        let state = |row: usize| {
            (
                cell_text(&data.rows[row].cells[0]),
                data.rows[row].cells[0][0].tone,
            )
        };
        assert_eq!(state(0), ("◐ pending".to_owned(), Tone::Warn));
        assert_eq!(state(1), ("✓ approved".to_owned(), Tone::Success));
        assert_eq!(state(2), ("✗ denied".to_owned(), Tone::Error));
        assert_eq!(cell_text(&data.rows[0].cells[3]), "user");
        assert_eq!(data.facts.len(), 3);
        assert_eq!(data.facts[0].value, "batch 1 · 2 requests");
        assert_widths(&data);
        let none = parse(
            "permission.list",
            None,
            &json!({"requests": [], "groups": []}),
        )
        .unwrap();
        assert!(rendered(&none, 60, false)[0].contains("(no permission requests)"));
        assert!(
            parse(
                "permission.list",
                None,
                &json!({"requests": [{"state": "pending"}]})
            )
            .is_none()
        );
    }

    #[test]
    fn bash_and_terminal_lists_show_the_end_of_each_process() {
        let started = 1_796_446_800_000_i64;
        let bash = json!([
            {"handle": "bg_01", "status": "running", "started_at": started, "live": true, "bytes_total": 2048},
            {"handle": "bg_02", "status": "exited", "started_at": started, "live": true, "exit_code": 0, "bytes_total": 12},
            {"handle": "bg_03", "status": "exited", "started_at": started, "live": true, "exit_code": 2, "bytes_total": 0},
            {"handle": "bg_04", "status": "timed_out", "started_at": started, "live": true, "bytes_total": 5},
            {"handle": "bg_05", "status": "exited", "started_at": started, "live": false, "bytes_total": 3_500_000},
        ]);
        let data = parse("bash.list", None, &bash).expect("table");
        assert_eq!(data.headers[0].1, "5 processes · 1 running");
        let states: Vec<(String, Tone)> = data
            .rows
            .iter()
            .map(|r| (cell_text(&r.cells[1]), r.cells[1][0].tone))
            .collect();
        assert_eq!(
            states,
            [
                ("◐ running".to_owned(), Tone::Accent),
                ("✓ exited".to_owned(), Tone::Success),
                ("✗ exit 2".to_owned(), Tone::Error),
                ("⏱ timed out".to_owned(), Tone::Warn),
                ("○ exited".to_owned(), Tone::Meta),
            ]
        );
        assert_eq!(cell_text(&data.rows[0].cells[3]), "2 KB");
        assert_eq!(cell_text(&data.rows[4].cells[3]), "3.3 MB");
        assert_ne!(cell_text(&data.rows[0].cells[2]), "—");
        assert_eq!(data.rows[4].details[1].value, "no, log only");
        assert_widths(&data);
        assert!(parse("bash.list", None, &json!([{"handle": "x"}])).is_none());

        let terminals = json!({"terminals": [
            {"handle": "term_1", "state": {"kind": "running", "pid": 4242, "started_at": started}},
            {"handle": "term_2", "state": {"kind": "exited", "exit_code": null, "ended_at": started}},
            {"handle": "term_3", "state": {"kind": "failed", "error": "spawn failed API_KEY=abc999", "ended_at": started}},
            {"handle": "term_4", "state": {"kind": "killed", "ended_at": started}}]});
        let data = parse("term.list", None, &terminals).expect("table");
        assert_eq!(data.headers[0].1, "4 terminals · 1 running");
        assert_eq!(cell_text(&data.rows[0].cells[2]), "4242");
        assert_eq!(cell_text(&data.rows[1].cells[1]), "○ exited");
        assert_eq!(cell_text(&data.rows[2].cells[1]), "✗ failed");
        assert_eq!(cell_text(&data.rows[3].cells[1]), "⊘ killed");
        assert!(!format!("{data:?}").contains("abc999"));
        assert!(data.rows[2].details[1].value.contains("API_KEY=••••••••"));
        assert_widths(&data);
        assert!(parse("term.list", None, &json!({"terminals": [{"handle": "x"}]})).is_none());
        assert!(parse("term.list", None, &json!([])).is_none());
    }

    #[test]
    fn task_list_hides_credentials_in_labels_and_formats_elapsed_time() {
        let task = |id: &str, kind: &str, label: &str, status: &str, ms: u64| {
            json!({"id": id, "kind": kind, "label": label, "status": status, "elapsed_ms": ms,
                   "source_handle": "bg_01", "termination": if status == "killed" { json!("killed") } else { Value::Null }})
        };
        let result = json!([
            task(
                "t1",
                "bash",
                "curl -H 'Authorization: Bearer abcdefgh12345' https://u:pw@h.example/x",
                "running",
                65_000
            ),
            task("t2", "flow", "整理发布说明", "ok", 7_500_000),
            task("t3", "terminal", "vim", "killed", 900),
            task("t4", "bash", "make", "err", 59_999),
        ]);
        let data = parse("task.list", None, &result).expect("table");
        assert_eq!(data.headers[0].1, "4 tasks · 1 running");
        let shown = format!("{data:?}");
        for hidden in ["abcdefgh12345", "u:pw"] {
            assert!(!shown.contains(hidden), "{hidden} in {shown}");
        }
        let elapsed: Vec<String> = data.rows.iter().map(|r| cell_text(&r.cells[3])).collect();
        assert_eq!(elapsed, ["1:05", "2h05m", "0:00", "0:59"].map(String::from));
        assert_eq!(cell_text(&data.rows[1].cells[2]), "✓ ok");
        assert_eq!(
            data.rows[2]
                .details
                .iter()
                .find(|f| f.label == "ended")
                .unwrap()
                .value,
            "killed"
        );
        assert_widths(&data);
        assert!(parse("task.list", None, &json!([{"id": "t"}])).is_none());
    }

    #[test]
    fn history_search_marks_the_query_and_hides_pasted_credentials() {
        let result = json!({"total": 25, "hits": [
            {"session_id": "s1", "seq": 12, "ts": "2026-12-04T14:58:41Z", "kind": "user",
             "snippet": "the Plan we agreed on, API_KEY=abc777 pasted"},
            {"session_id": "s1", "seq": 14, "ts": "not a date", "kind": "assistant", "snippet": "计划已经确认"}]});
        let input = json!({"query": "plan agreed"});
        let data = parse("memory.history.search", Some(&input), &result).expect("table");
        assert_eq!(data.headers[0].0.as_deref(), Some("\"plan agreed\""));
        assert_eq!(data.headers[0].1, "2 of 25 hits");
        assert_eq!(marks(&data.rows[0].cells[1]), ["Plan", "agreed"]);
        assert!(!format!("{data:?}").contains("abc777"));
        assert!(cell_text(&data.rows[0].cells[1]).contains("API_KEY=••••••••"));
        // A time that does not parse is shown as the tool wrote it.
        assert_eq!(cell_text(&data.rows[1].cells[2]), "not a date");
        assert_eq!(data.facts[0].value, "23 more hits");
        assert_widths(&data);
        assert!(parse("memory.history.search", None, &json!({"total": 0})).is_none());
    }

    #[test]
    fn confessions_list_triggers_with_the_story_under_each_row() {
        let result = json!([{"id": "c1", "trigger": "force push", "rule_violated": "Never push without approval",
            "what_i_did": "Pushed\nto main", "why": "Hurry", "mitigation": "Ask first"},
            {"id": "c2", "trigger": "编辑生成文件", "rule_violated": "", "what_i_did": "", "why": "", "mitigation": ""}]);
        let data = parse("memory.fetch_confessions", None, &result).unwrap();
        assert_eq!(data.headers[0].1, "2 confessions");
        let labels: Vec<&str> = data.rows[0].details.iter().map(|f| f.label).collect();
        assert_eq!(labels, ["rule", "did", "why", "fix", "id"]);
        assert_eq!(data.rows[0].details[1].value, "Pushed to main");
        assert_eq!(data.rows[1].details.len(), 1);
        assert_widths(&data);
        assert_eq!(kept(&data, 40), ["trigger", "rule"]);
        assert_eq!(kept(&data, 30), ["trigger"]);
        assert!(parse("memory.fetch_confessions", None, &json!([{"id": "c"}])).is_none());
    }
}

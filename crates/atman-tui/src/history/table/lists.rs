//! Table data for tools whose result is a list of records: the `git` lists, `web.search`, `mcp`
//! status and tools, timers, todos and the other listings.
//!
//! These build the same width-free [`TableData`] as the parsers in the parent module and share its
//! rules: they run when the result is installed, a result of another shape gives `None`, and every
//! string is one clean line. Values that can hold a credential (URLs with a login, error text,
//! command lines, timer content) go through [`redact`] or [`safe_url`] first.

use super::*;
use crate::history::summary::is_secret_key;

const HIDDEN: &str = "••••••••";

pub(super) fn parse(tool: &str, _input: Option<&Value>, parsed: &Value) -> Option<TableData> {
    match tool {
        "git.status" => git_status(parsed),
        "git.branch.list" => git_branches(parsed),
        "git.tag.list" => git_tags(parsed),
        "git.remote.list" => git_remotes(parsed),
        "git.worktree.list" => git_worktrees(parsed),
        _ => None,
    }
}

/// A URL without its login and without the value of any secret query parameter.
fn safe_url(url: &str) -> String {
    let url = one_line(url);
    let (head, query) = match url.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (url.as_str(), None),
    };
    let head = match head.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}://{host}{path}")
        }
        None => head.to_owned(),
    };
    let Some(query) = query else {
        return head;
    };
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((key, _)) if is_secret_key(key) => format!("{key}={HIDDEN}"),
            _ => pair.to_owned(),
        })
        .collect();
    format!("{head}?{}", pairs.join("&"))
}

fn plain(cell: &str, tone: Tone) -> Cell {
    vec![seg(one_line(cell), tone)]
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

/// Text with credentials hidden: the login of a URL, the value of a `key=value` word whose key is
/// a secret, and the word after `Bearer` or `Basic`. Whitespace is collapsed.
fn redact(text: &str) -> String {
    let mut hide_next = false;
    one_line(text)
        .split_whitespace()
        .map(|word| {
            if std::mem::take(&mut hide_next) && word.chars().count() >= 8 {
                return HIDDEN.to_owned();
            }
            if word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic") {
                hide_next = true;
            }
            if word.contains("://") {
                return safe_url(word);
            }
            match word.split_once('=') {
                Some((key, _)) if is_secret_key(key) => format!("{key}={HIDDEN}"),
                _ => word.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
    fn redact_hides_logins_secret_pairs_and_bearer_tokens() {
        let text = "spawn failed API_KEY=abc --token=xyz url https://u:p@h.example/x?password=1 \
                    Authorization: Bearer abcdefgh12345 max_tokens=5 Basic usage";
        let shown = redact(text);
        for secret in ["abc ", "xyz", "u:p", "password=1", "abcdefgh12345"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains("API_KEY=••••••••") && shown.contains("--token=••••••••"));
        assert!(
            shown.contains("max_tokens=5") && shown.contains("Basic usage"),
            "{shown}"
        );
        assert!(shown.contains("https://h.example/x?password=••••••••"));
    }
}

//! Project the original Flow owner's PTY. Observing a terminal never opens an execution owner.
use super::*;
use atman_proto::terminals::*;
use atman_runtime::{
    redact::Redactor,
    task_registry::{KillOutcome, TaskFilter, TaskId, TaskKind, TaskRegistry, TaskSnapshot},
    tools::term::{TermEntry, TermState, TerminalCell, TerminalColor},
};
use std::sync::OnceLock;

const PAGE_ROWS: u16 = 64;
const PAGE_COLS: u16 = 160;
static DEFAULT_REDACTOR: OnceLock<Redactor> = OnceLock::new();

fn task_row(task: TaskSnapshot, redactor: &Redactor, call_key: Option<String>) -> TerminalTask {
    let text = |text: String| history_search::bounded(redactor.redact(&text).0, 1024);
    TerminalTask {
        id: task.id.0,
        label: text(task.label),
        command: task.command.map(text),
        status: task.status.display_label().into(),
        finished: task.status.is_terminal(),
        call_key,
    }
}

pub(super) async fn list(service: &SessionService, query: TerminalQuery) -> Result<Value> {
    let owner = interactions::loaded_flow(service, &query.flow);
    tokio::task::spawn_blocking(move || {
        let Some((_, worker)) = owner else {
            return Ok(serde_json::to_value(TerminalDirectory {
                flow: query.flow,
                offset: query.offset,
                total: 0,
                tasks: vec![],
            })?);
        };
        let context = worker.context();
        let configured = context.sink().redactor();
        let redactor = configured
            .as_deref()
            .unwrap_or_else(|| DEFAULT_REDACTOR.get_or_init(Redactor::builtin));
        let tasks = worker.resources().tasks().list(&TaskFilter {
            kind: Some(TaskKind::Terminal),
            session_id: Some(context.id().to_string()),
            ..Default::default()
        });
        Ok(serde_json::to_value(TerminalDirectory {
            total: tasks.len(),
            flow: query.flow.clone(),
            offset: query.offset,
            tasks: tasks
                .into_iter()
                .rev()
                .skip(query.offset)
                .take(32)
                .map(|task| {
                    let key = terminal_key(&worker, &query.flow, &task);
                    task_row(task, redactor, key)
                })
                .collect(),
        })?)
    })
    .await?
}

fn terminal_key(worker: &FlowWorker, flow: &FlowAddress, task: &TaskSnapshot) -> Option<String> {
    let entry = worker
        .resources()
        .terminals()
        .lookup(&task.source_handle, &task.session_id)
        .ok()?;
    if entry.task_id.lock().unwrap().as_ref() != Some(&task.id) {
        return None;
    }
    let origin = entry.origin()?;
    super::approvals::tool_call_key(flow, origin.run.0.0, &origin.tool_use_id)
}

/// The terminal task of this Flow with this id, running or finished.
fn owned_task(tasks: &TaskRegistry, owner: &str, id: Uuid) -> Result<TaskSnapshot> {
    tasks
        .lookup(&TaskId(id))
        .filter(|t| t.kind == TaskKind::Terminal && t.session_id == owner)
        .context("Terminal task is unavailable on this Flow")
}

fn source(worker: &FlowWorker, id: Uuid) -> Result<(TaskSnapshot, Arc<TermEntry>)> {
    let owner = worker.context().id().to_string();
    let task = owned_task(worker.resources().tasks(), &owner, id)?;
    let entry = worker
        .resources()
        .terminals()
        .lookup(&task.source_handle, &owner)?;
    anyhow::ensure!(
        entry.task_id.lock().unwrap().as_ref() == Some(&task.id),
        "Terminal task changed"
    );
    Ok((task, entry))
}

fn stop_outcome(outcome: KillOutcome) -> Result<TerminalStopOutcome> {
    match outcome {
        KillOutcome::Killed { .. } => Ok(TerminalStopOutcome::Stopping),
        KillOutcome::NotRunning => Ok(TerminalStopOutcome::NotRunning),
        // An operator has no Flow identity, so a self kill cannot happen; a missing task is gone.
        KillOutcome::NotFound | KillOutcome::SelfKillRejected => {
            anyhow::bail!("Terminal task is unavailable on this Flow")
        }
    }
}

fn stop_task(tasks: &TaskRegistry, owner: &str, id: Uuid) -> Result<TerminalStopOutcome> {
    let task = owned_task(tasks, owner, id)?;
    stop_outcome(tasks.kill_from_operator(&task.id))
}

/// The operator's stop control, as the terminal UI has it. Only the Flow's own terminal tasks can be
/// stopped (`owned_task` checks the owner and the kind); typing into a terminal is not offered. The
/// task registry decides, so a terminal that already ended, even one whose screen is gone, answers
/// `not_running` and not an error.
pub(super) async fn stop(service: &SessionService, request: TerminalStop) -> Result<Value> {
    let (session, worker) = interactions::loaded_flow(service, &request.flow)
        .context("Terminal owner is unavailable")?;
    let _operation = session.retain_operation().await?;
    let owner = worker.context().id().to_string();
    let outcome = stop_task(worker.resources().tasks(), &owner, request.task)?;
    Ok(serde_json::to_value(TerminalStopReceipt {
        flow: request.flow,
        task: request.task,
        outcome,
    })?)
}

pub(super) async fn resize(service: &SessionService, size: TerminalSize) -> Result<Value> {
    let (session, worker) =
        interactions::loaded_flow(service, &size.flow).context("Terminal owner is unavailable")?;
    let _operation = session.retain_operation().await?;
    let (task, entry) = source(&worker, size.task)?;
    anyhow::ensure!(task.is_running(), "Terminal has finished");
    entry
        .resize_and_settle(size.rows, size.cols, std::time::Duration::ZERO, true)
        .await?;
    Ok(serde_json::to_value(size)?)
}

fn color(color: TerminalColor) -> Option<u32> {
    match color {
        TerminalColor::Default => None,
        TerminalColor::Idx(i) => Some(i.into()),
        TerminalColor::Rgb(r, g, b) => Some(u32::from_be_bytes([1, r, g, b])),
    }
}

struct CapturedLine {
    // The whole logical line is scanned before clipping or splitting at style boundaries.
    text: String,
    rows: Vec<Vec<(usize, TerminalCell)>>,
}

fn runs(captured: CapturedLine, redactor: &Redactor) -> Vec<Vec<TerminalRun>> {
    let hits = redactor.scan(&captured.text);
    captured
        .rows
        .into_iter()
        .map(|row| {
            let mut runs = Vec::<TerminalRun>::new();
            for (offset, c) in row {
                let fg = color(c.fg);
                let bg = color(c.bg);
                let width = if c.wide { 2 } else { 1 };
                let masked = hits
                    .get(hits.partition_point(|h| h.end <= offset))
                    .is_some_and(|h| h.start < offset + c.chars.len());
                let text = if masked {
                    if c.wide { "••" } else { "•" }
                } else if c.chars.is_empty() {
                    " "
                } else {
                    &c.chars
                };
                if let Some(last) = runs.last_mut().filter(|last| {
                    last.fg == fg
                        && last.bg == bg
                        && last.bold == c.bold
                        && last.italic == c.italic
                        && last.underline == c.underline
                        && last.dim == c.dim
                        && last.inverse == c.inverse
                }) {
                    last.text.push_str(text);
                    last.columns += width;
                } else {
                    runs.push(TerminalRun {
                        text: text.into(),
                        columns: width,
                        fg,
                        bg,
                        bold: c.bold,
                        italic: c.italic,
                        underline: c.underline,
                        dim: c.dim,
                        inverse: c.inverse,
                    });
                }
            }
            runs
        })
        .collect()
}

fn capture_lines(screen: &vt100::Screen, top: u16, left: u16) -> Vec<CapturedLine> {
    let (rows, cols) = screen.size();
    let bottom = rows.min(top.saturating_add(PAGE_ROWS));
    let right = cols.min(left.saturating_add(PAGE_COLS));
    let mut lines = Vec::new();
    let mut row = top;
    // Bound work under the parser lock even for a program with extremely wide or wrapped output.
    let mut budget = 65536usize;
    while row < bottom {
        let mut start = row;
        let mut end = row + 1;
        let limit = (budget.min(16384) / usize::from(cols.max(1))) as u16;
        while start > 0 && end - start <= limit && screen.row_wrapped(start - 1) {
            start -= 1;
        }
        while end < rows && end - start <= limit && screen.row_wrapped(end - 1) {
            end += 1;
        }
        if end - start > limit {
            // Skip entire visible rows if their complete logical line cannot be screened.
            end = row + 1;
            while end < bottom && screen.row_wrapped(end - 1) {
                end += 1;
            }
            let omitted = TerminalCell {
                chars: "…".into(),
                ..Default::default()
            };
            lines.push(CapturedLine {
                text: String::new(),
                rows: vec![vec![(0, omitted)]; (end - row).into()],
            });
        } else {
            budget -= usize::from(end - start) * usize::from(cols);
            let mut line = CapturedLine {
                text: String::new(),
                rows: Vec::new(),
            };
            for r in start..end {
                let mut visible = Vec::new();
                for col in 0..cols {
                    let Some(cell) = screen.cell(r, col) else {
                        continue;
                    };
                    let offset = line.text.len();
                    if !cell.is_wide_continuation() {
                        line.text.push_str(if cell.contents().is_empty() {
                            " "
                        } else {
                            cell.contents()
                        });
                    }
                    if !(row..bottom).contains(&r) || !(left..right).contains(&col) {
                        continue;
                    }
                    if (cell.is_wide_continuation() && col == left)
                        || (cell.is_wide() && col + 1 == right)
                    {
                        visible.push((offset, TerminalCell::default()));
                    } else if !cell.is_wide_continuation() {
                        visible.push((offset, cell.into()));
                    }
                }
                if (row..bottom).contains(&r) {
                    line.rows.push(visible);
                }
            }
            lines.push(line);
        }
        row = end;
    }
    lines
}

pub(super) async fn screen(service: &SessionService, query: TerminalScreenQuery) -> Result<Value> {
    let (_, worker) =
        interactions::loaded_flow(service, &query.flow).context("Terminal owner is unavailable")?;
    tokio::task::spawn_blocking(move || {
        let (task, entry) = source(&worker, query.task)?;
        let configured = worker.context().sink().redactor();
        let redactor = configured
            .as_deref()
            .unwrap_or_else(|| DEFAULT_REDACTOR.get_or_init(Redactor::builtin));
        let (rows, cols, top, left, revision, capture) =
            entry.inspect_screen(|screen, output, geometry| {
                let (rows, cols) = screen.size();
                let top = query.top.min(rows.saturating_sub(1));
                let left = query.left.min(cols.saturating_sub(1));
                let revision = format!("{}:{output}:{geometry}:{top}:{left}", query.task);
                let capture = (query.known.as_ref() != Some(&revision))
                    .then(|| capture_lines(screen, top, left));
                (rows, cols, top, left, revision, capture)
            });
        let exit_code = match entry.current_state() {
            TermState::Exited { exit_code, .. } if task.status.is_terminal() => exit_code,
            _ => None,
        };
        let lines = capture.map(|lines| {
            lines
                .into_iter()
                .flat_map(|line| runs(line, redactor))
                .collect()
        });
        let call_key = entry.origin().and_then(|origin| {
            super::approvals::tool_call_key(&query.flow, origin.run.0.0, &origin.tool_use_id)
        });
        Ok(serde_json::to_value(TerminalFrame {
            flow: query.flow,
            task: task_row(task, redactor, call_key),
            rows,
            cols,
            top,
            left,
            revision,
            exit_code,
            lines,
        })?)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_answers_stopping_or_not_running_and_refuses_what_is_not_there() {
        use atman_runtime::task_registry::TaskTermination;
        let killed = KillOutcome::Killed {
            termination: TaskTermination::Killed,
        };
        assert_eq!(stop_outcome(killed).unwrap(), TerminalStopOutcome::Stopping);
        assert_eq!(
            stop_outcome(KillOutcome::NotRunning).unwrap(),
            TerminalStopOutcome::NotRunning
        );
        assert!(stop_outcome(KillOutcome::NotFound).is_err());
        assert!(stop_outcome(KillOutcome::SelfKillRejected).is_err());
    }

    #[test]
    fn a_stop_is_refused_for_another_kind_or_flow_and_a_finished_terminal_is_not_running() {
        use atman_runtime::task_registry::TaskStatus;
        let tasks = TaskRegistry::new();
        let add = |kind, owner: &str| {
            tasks.register(
                kind,
                "t".into(),
                "term_1".into(),
                owner.into(),
                tokio_util::sync::CancellationToken::new(),
            )
        };
        let own = add(TaskKind::Terminal, "flow-a");
        let bash = add(TaskKind::Bash, "flow-a");
        let other = add(TaskKind::Terminal, "flow-b");
        // Not a terminal, another Flow's terminal, an unknown id: refused, and nothing is stopped.
        for refused in [bash.0, other.0, Uuid::new_v4()] {
            assert!(stop_task(&tasks, "flow-a", refused).is_err(), "{refused}");
        }
        for untouched in [&bash, &other] {
            assert_eq!(tasks.lookup(untouched).unwrap().status, TaskStatus::Running);
        }
        assert_eq!(
            stop_task(&tasks, "flow-a", own.0).unwrap(),
            TerminalStopOutcome::Stopping
        );
        // Once it has ended, by the stop or by itself, a stop answers `not_running`.
        tasks.finish(&own, TaskStatus::Killed);
        let done = add(TaskKind::Terminal, "flow-a");
        tasks.finish(&done, TaskStatus::Ok);
        for id in [own, done] {
            assert_eq!(
                stop_task(&tasks, "flow-a", id.0).unwrap(),
                TerminalStopOutcome::NotRunning
            );
        }
    }

    #[test]
    fn viewport_masks_a_wrapped_secret_across_styles_before_clipping() {
        let mut parser = vt100::Parser::new(6, 12, 0);
        parser.process(b"sk-aaaaaaaaaaaa\x1b[34mbbbbbbbbbbbbbbbb\x1b[0m\r\n");
        parser.process("界 done".as_bytes());
        let redactor = Redactor::builtin();
        let rows: Vec<_> = capture_lines(parser.screen(), 1, 1)
            .into_iter()
            .flat_map(|line| runs(line, &redactor))
            .collect();
        let text = |i: usize| {
            rows[i]
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>()
        };
        assert_eq!(text(0), "•".repeat(11));
        assert!(rows[0].len() > 1, "the color boundary must survive masking");
        assert!(text(2).starts_with("  done"));
    }
}

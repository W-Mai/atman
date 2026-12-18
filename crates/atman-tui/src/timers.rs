//! Timers and watchers of the viewing flow, prepared when an activity snapshot is installed so drawing never parses.

use atman_runtime::flow_runtime::activity::ActivitySnapshot;
use atman_runtime::flow_store::{
    timer::{TimerRecord, TimerStatus},
    watch_view::{WatchRecord, WatchRegistration},
};
use atman_runtime::presentation::one_line;
use chrono::{DateTime, Local, Utc};
use uuid::Uuid;

/// Longest content kept for the expanded card; the full text stays in the journal.
const CONTENT_LIMIT: usize = 400;

#[derive(Clone, Debug, PartialEq)]
pub struct TimerRow {
    pub id: Uuid,
    pub label: String,
    pub scheduled_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub status: TimerStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WatcherRow {
    pub id: Uuid,
    pub kind: &'static str,
    pub status: String,
    pub label: String,
    pub registered_at: DateTime<Utc>,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimersView {
    /// False until the first durable read; distinguishes loading from empty.
    pub loaded: bool,
    pub error: Option<String>,
    /// Scheduled timers by due time.
    pub scheduled: Vec<TimerRow>,
    /// Fired and cancelled timers, newest end first.
    pub finished: Vec<TimerRow>,
    pub watching: Vec<WatcherRow>,
    pub ended_watchers: Vec<WatcherRow>,
}

impl TimersView {
    pub fn from_snapshot(snapshot: &ActivitySnapshot) -> Self {
        let mut view = Self {
            loaded: snapshot.timers.is_some(),
            error: snapshot
                .timers_error
                .clone()
                .or_else(|| snapshot.watchers_error.clone()),
            ..Self::default()
        };
        for record in snapshot.timers.iter().flatten() {
            let row = timer_row(record);
            if record.status == TimerStatus::Scheduled {
                view.scheduled.push(row);
            } else {
                view.finished.push(row);
            }
        }
        view.scheduled.sort_by_key(|row| (row.due_at, row.id));
        view.finished
            .sort_by_key(|row| std::cmp::Reverse((row.end(), row.id)));
        for record in snapshot.watchers.iter().flatten() {
            let row = watcher_row(record);
            if row.active {
                view.watching.push(row);
            } else {
                view.ended_watchers.push(row);
            }
        }
        for mesh in &snapshot.remote_mesh_watchers {
            let row = remote_mesh_watcher_row(mesh);
            if row.active {
                view.watching.push(row);
            } else {
                view.ended_watchers.push(row);
            }
        }
        view.watching.sort_by_key(|row| (row.registered_at, row.id));
        view.ended_watchers
            .sort_by_key(|row| std::cmp::Reverse((row.registered_at, row.id)));
        view
    }

    /// Whether the snapshot would produce this view, without building it.
    pub fn same_source(before: &ActivitySnapshot, after: &ActivitySnapshot) -> bool {
        before.timers == after.timers
            && before.timers_error == after.timers_error
            && before.watchers_error == after.watchers_error
            && watcher_keys(before) == watcher_keys(after)
            && remote_mesh_keys(before) == remote_mesh_keys(after)
    }

    pub fn title_count(&self) -> usize {
        self.scheduled.len() + self.finished.len()
    }

    /// Only scheduled timers count down, so only they need a clock tick.
    pub fn counts_down(&self) -> bool {
        !self.scheduled.is_empty()
    }
}

impl TimerRow {
    /// Wall-clock time the timer left the scheduled state; cancelled-by-close timers have none.
    pub fn end(&self) -> DateTime<Utc> {
        self.ended_at.unwrap_or(self.scheduled_at)
    }

    /// History sorts by this: when the entry finished, or was set when no end was recorded.
    pub fn history_time(&self) -> DateTime<Utc> {
        self.end()
    }
}

fn watcher_keys(snapshot: &ActivitySnapshot) -> Option<Vec<&WatchRegistration>> {
    snapshot
        .watchers
        .as_ref()
        .map(|rows| rows.iter().map(|row| &row.registration).collect())
}

#[derive(PartialEq, Eq)]
struct RemoteMeshDisplayKey<'a> {
    id: Uuid,
    host: &'a str,
    target: &'a atman_runtime::remote_host::MeshWatchTarget,
    pattern: Option<&'a str>,
    status: atman_runtime::remote_host::MeshWatcherStatus,
    registered_at_unix_ms: u64,
    matched_total: u64,
    fires_count: u64,
}

fn remote_mesh_keys(snapshot: &ActivitySnapshot) -> Vec<RemoteMeshDisplayKey<'_>> {
    snapshot
        .remote_mesh_watchers
        .iter()
        .map(|mesh| RemoteMeshDisplayKey {
            id: mesh.watch_id,
            host: mesh.entry.alias.as_str(),
            target: &mesh.target,
            pattern: mesh.pattern.as_deref(),
            status: mesh.status,
            registered_at_unix_ms: mesh.registered_at_unix_ms,
            matched_total: mesh.matched_total,
            fires_count: mesh.fires_count,
        })
        .collect()
}

fn timer_row(record: &TimerRecord) -> TimerRow {
    TimerRow {
        id: record.timer.id,
        label: one_line(&content_text(&record.timer.content), CONTENT_LIMIT),
        scheduled_at: record.scheduled_at,
        due_at: record.timer.due_at,
        ended_at: record.ended_at,
        status: record.status,
    }
}

fn watcher_row(record: &WatchRecord) -> WatcherRow {
    let (kind, status, _once, condition) = crate::flow_hub::watch_summary(record);
    let (registered_at, active) = match &record.registration {
        WatchRegistration::Flow(flow) => (
            flow.registered_at,
            flow.status == atman_runtime::flow_store::subscription::SubscriptionStatus::Active,
        ),
        WatchRegistration::Process(process) => (
            process.registered_at,
            process.status == atman_runtime::flow_store::process_watch::ProcessWatchStatus::Active,
        ),
    };
    WatcherRow {
        id: record.registration.id(),
        kind,
        status,
        label: one_line(&condition, CONTENT_LIMIT),
        registered_at,
        active,
    }
}

fn remote_mesh_watcher_row(mesh: &atman_runtime::remote_host::PersistedMeshWatcher) -> WatcherRow {
    use atman_runtime::remote_host::{MeshFlowWatchEvent, MeshWatchTarget, MeshWatcherStatus};

    let status = match mesh.status {
        MeshWatcherStatus::Active => "Active",
        MeshWatcherStatus::Matched => "Matched",
        MeshWatcherStatus::Cancelled => "Cancelled",
        MeshWatcherStatus::Expired => "Expired",
        MeshWatcherStatus::Exited => "Exited",
        MeshWatcherStatus::SourceClosed => "Source closed",
    }
    .to_owned();
    let condition = match (&mesh.target, &mesh.pattern) {
        (MeshWatchTarget::Flow { .. }, Some(pat)) => {
            format!("@{} · {}", mesh.display_handle(), pat)
        }
        (MeshWatchTarget::Flow { event, .. }, None) => {
            let ev = match event {
                MeshFlowWatchEvent::FinalAnswer => "Final answers",
                MeshFlowWatchEvent::TurnCompleted { .. } => "Turn completed",
                MeshFlowWatchEvent::InstanceClosed => "Flow closed",
            };
            format!("@{} · {ev}", mesh.display_handle())
        }
        (MeshWatchTarget::Terminal { label, .. }, Some(pat)) => {
            format!("@{} ({label}) · {pat}", mesh.display_handle())
        }
        (MeshWatchTarget::Terminal { label, .. }, None) => {
            if label.is_empty() {
                format!("@{} · Terminal exit", mesh.display_handle())
            } else {
                format!("@{} ({label}) · Terminal exit", mesh.display_handle())
            }
        }
    };
    let registered_at =
        DateTime::from_timestamp_millis(mesh.registered_at_unix_ms as i64).unwrap_or_else(Utc::now);
    WatcherRow {
        id: mesh.watch_id,
        kind: match &mesh.target {
            MeshWatchTarget::Flow { .. } => "Remote Flow",
            MeshWatchTarget::Terminal { .. } => "Remote Terminal",
        },
        status,
        label: one_line(&condition, CONTENT_LIMIT),
        registered_at,
        active: mesh.status.is_active(),
    }
}

/// A string is shown as written; any other JSON is shown as compact JSON.
fn content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `format_elapsed` never truncates and has no hours, so countdowns use their own fixed-shape text.
pub(crate) fn countdown(due: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (due - now).num_seconds();
    if secs <= 0 {
        "due".into()
    } else if secs < 3600 {
        format!("in {}:{:02}", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("in {}h{:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("in {}d{}h", secs / 86_400, secs % 86_400 / 3600)
    }
}

/// Planned wait between setting and due time, in the same shape as a countdown without the prefix.
pub(crate) fn wait_text(scheduled: DateTime<Utc>, due: DateTime<Utc>) -> String {
    countdown(due, scheduled)
        .strip_prefix("in ")
        .unwrap_or("0:00")
        .to_owned()
}

pub(crate) fn clock(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local).format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn countdown_shapes_never_truncate() {
        let now = Utc::now();
        assert_eq!(countdown(now - Duration::seconds(5), now), "due");
        assert_eq!(countdown(now + Duration::seconds(252), now), "in 4:12");
        assert_eq!(countdown(now + Duration::seconds(7500), now), "in 2h05m");
        assert_eq!(countdown(now + Duration::seconds(93_600), now), "in 1d2h");
        assert_eq!(
            countdown(now + Duration::days(400), now),
            "in 400d0h",
            "long waits grow instead of cutting digits"
        );
    }

    #[test]
    fn labels_are_one_line_and_bounded() {
        assert_eq!(one_line("a\n  b\tc ", 50), "a b c");
        assert_eq!(content_text(&serde_json::json!("hi")), "hi");
        assert_eq!(content_text(&serde_json::json!({"pr": 4})), "{\"pr\":4}");
        let long = "x".repeat(1000);
        assert_eq!(one_line(&long, 10).chars().count(), 11);
    }

    #[test]
    fn view_orders_scheduled_by_due_and_finished_by_end() {
        let now = Utc::now();
        let record = |offset: i64, status, ended: Option<i64>| TimerRecord {
            timer: atman_runtime::flow_store::timer::Timer {
                id: Uuid::new_v4(),
                due_at: now + Duration::seconds(offset),
                content: serde_json::json!(format!("t{offset}")),
            },
            history_head: None,
            scheduled_at: now,
            status,
            ended_at: ended.map(|end| now + Duration::seconds(end)),
        };
        let snapshot = ActivitySnapshot {
            timers: Some(vec![
                record(60, TimerStatus::Scheduled, None),
                record(10, TimerStatus::Scheduled, None),
                record(5, TimerStatus::Fired, Some(5)),
                record(9, TimerStatus::Cancelled, Some(20)),
                record(1, TimerStatus::Cancelled, None),
            ]),
            ..ActivitySnapshot::default()
        };
        let view = TimersView::from_snapshot(&snapshot);
        let labels = |rows: &[TimerRow]| rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>();
        assert!(view.loaded);
        assert_eq!(labels(&view.scheduled), ["t10", "t60"]);
        assert_eq!(labels(&view.finished), ["t9", "t5", "t1"]);
        assert_eq!(view.title_count(), 5);
        assert!(!TimersView::from_snapshot(&ActivitySnapshot::default()).loaded);
    }

    #[test]
    fn remote_mesh_same_source_ignores_volatile_terminal_viewport_and_labels_terminal_exit() {
        use atman_runtime::remote_host::{
            MeshWatchTarget, MeshWatcherStatus, PersistedMeshWatcher,
        };

        let make_mesh = |rev: &str,
                         lines: &[&str],
                         status: MeshWatcherStatus,
                         matched: u64|
         -> PersistedMeshWatcher {
            serde_json::from_value(serde_json::json!({
                "watch_id": "0194f2c1-0000-7000-8000-0000000000aa",
                "local_session_id": "0194f2c1-0000-7000-8000-000000000001",
                "local_instance_id": "0194f2c1-0000-7000-8000-000000000002",
                "entry": {
                    "alias": "gpu-box",
                    "endpoint": "ssh://gpu-box.example",
                },
                "target": MeshWatchTarget::Terminal {
                    session_id: Uuid::parse_str("0194f2c1-0000-7000-8000-000000000003").unwrap(),
                    instance_id: Uuid::parse_str("0194f2c1-0000-7000-8000-000000000004").unwrap(),
                    task_id: Uuid::parse_str("0194f2c1-0000-7000-8000-000000000005").unwrap(),
                    label: "train".into(),
                },
                "pattern": null,
                "once": false,
                "cooldown_ms": 10_000,
                "max_fires": null,
                "status": status,
                "registered_at_unix_ms": 1_766_000_000_000u64,
                "expires_at_unix_ms": null,
                "fires_count": 0,
                "matched_total": matched,
                "last_terminal_revision": rev,
                "seen_terminal_lines": lines,
            }))
            .expect("mesh watcher fixture")
        };

        let before = ActivitySnapshot {
            timers: Some(Vec::new()),
            remote_mesh_watchers: vec![make_mesh(
                "rev-1",
                &["epoch 1"],
                MeshWatcherStatus::Active,
                0,
            )],
            ..ActivitySnapshot::default()
        };
        let viewport_only_churn = ActivitySnapshot {
            timers: Some(Vec::new()),
            remote_mesh_watchers: vec![make_mesh(
                "rev-2",
                &["epoch 1", "epoch 2", "epoch 3"],
                MeshWatcherStatus::Active,
                0,
            )],
            ..ActivitySnapshot::default()
        };
        assert!(
            TimersView::same_source(&before, &viewport_only_churn),
            "volatile seen_terminal_lines / last_terminal_revision changes must not churn :timers"
        );

        let status_changed = ActivitySnapshot {
            timers: Some(Vec::new()),
            remote_mesh_watchers: vec![make_mesh(
                "rev-2",
                &["epoch 3"],
                MeshWatcherStatus::Exited,
                1,
            )],
            ..ActivitySnapshot::default()
        };
        assert!(
            !TimersView::same_source(&before, &status_changed),
            "status or matched_total transitions must invalidate :timers"
        );

        let view = TimersView::from_snapshot(&before);
        assert_eq!(view.watching.len(), 1);
        assert!(view.watching[0].label.contains("Terminal exit"));
        assert!(!view.watching[0].label.contains("exit != 0"));
    }
}

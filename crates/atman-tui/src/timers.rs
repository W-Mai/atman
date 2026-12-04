//! Timers and watchers of the viewing flow, prepared when an activity snapshot is installed so drawing never parses.

use atman_runtime::flow_runtime::activity::ActivitySnapshot;
use atman_runtime::flow_store::{
    timer::{TimerRecord, TimerStatus},
    watch_view::{WatchRecord, WatchRegistration},
};
use chrono::{DateTime, Local, Utc};
use uuid::Uuid;

/// Longest content kept for the expanded card; the full text stays in the journal.
const CONTENT_LIMIT: usize = 400;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TimerRow {
    pub id: Uuid,
    pub label: String,
    pub scheduled_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub status: TimerStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WatcherRow {
    pub id: Uuid,
    pub kind: &'static str,
    pub status: String,
    pub label: String,
    pub registered_at: DateTime<Utc>,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TimersView {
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

/// A string is shown as written; any other JSON is shown as compact JSON.
fn content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn one_line(text: &str, limit: usize) -> String {
    let mut line = String::new();
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = !line.is_empty();
            continue;
        }
        if std::mem::take(&mut space) {
            line.push(' ');
        }
        line.push(ch);
        if line.chars().count() >= limit {
            line.push('…');
            break;
        }
    }
    line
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
}

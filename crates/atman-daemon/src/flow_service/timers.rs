//! The timers a Flow has scheduled. Reading them inspects the recorded journal and never opens an
//! execution owner, so it cannot make a due timer fire; cancelling one is an explicit control on the
//! canonical owner, authorized for exactly that Flow like cancelling a watcher.
use super::*;
use atman_proto::timers::*;
use atman_runtime::{
    flow_store::timer::{TimerRecord, TimerStatus},
    redact::Redactor,
};

const MAX_ROWS: usize = 64;
const LABEL_BYTES: usize = 400;

/// What a timer will send, as one masked line. A string is shown as written, any other JSON as
/// compact JSON.
fn label(content: &serde_json::Value, redactor: &Redactor) -> String {
    let text = match content {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let (mut shown, cut) = atman_runtime::presentation::masked_line(&text, LABEL_BYTES, redactor);
    if cut {
        shown.push('…');
    }
    shown
}

fn status(status: TimerStatus) -> FlowTimerStatus {
    match status {
        TimerStatus::Scheduled => FlowTimerStatus::Scheduled,
        TimerStatus::Fired => FlowTimerStatus::Fired,
        TimerStatus::Cancelled => FlowTimerStatus::Cancelled,
    }
}

/// Scheduled timers by due time, then finished ones with the latest end first, at most `MAX_ROWS`.
fn page(flow: FlowAddress, mut records: Vec<TimerRecord>, redactor: &Redactor) -> FlowTimersPage {
    let total = records.len();
    records.sort_by_key(|record| {
        let scheduled = record.status == TimerStatus::Scheduled;
        let end = record.ended_at.unwrap_or(record.scheduled_at);
        (
            !scheduled,
            if scheduled {
                record.timer.due_at
            } else {
                chrono::DateTime::UNIX_EPOCH
            },
            std::cmp::Reverse(if scheduled {
                chrono::DateTime::UNIX_EPOCH
            } else {
                end
            }),
            record.timer.id,
        )
    });
    FlowTimersPage {
        flow,
        total,
        timers: records
            .into_iter()
            .take(MAX_ROWS)
            .map(|record| FlowTimerRow {
                id: record.timer.id,
                status: status(record.status),
                scheduled_at: record.scheduled_at,
                due_at: record.timer.due_at,
                ended_at: record.ended_at,
                label: label(&record.timer.content, redactor),
            })
            .collect(),
    }
}

pub(super) async fn list(state: &DaemonState, request: ReadFlowTimers) -> Result<Value> {
    let flow = core_address(request.flow.clone());
    let inspection = overview::catalog(state)
        .inspect_flow(&flow, |_| Ok(()))
        .await?;
    let redactor = overview::flow_redactor(state, &request.flow);
    Ok(serde_json::to_value(page(
        request.flow,
        inspection.timers,
        &redactor,
    ))?)
}

pub(super) async fn cancel(state: &DaemonState, request: CancelTimerRequest) -> Result<Value> {
    let owner = core_address(request.flow.clone());
    let service = super::service(state);
    // Inspecting never opens an owner. The explicit control uses the canonical worker.
    service
        .host
        .open_session(state.data_dir(), owner.session_id.0)
        .await?;
    let worker = service.host.flow(&owner).await?;
    let receipt = worker
        .cancel_timer(request.id, directories::exact_owner(owner))
        .await?;
    Ok(serde_json::to_value(CancelTimerResponse {
        flow: request.flow,
        id: request.id,
        receipt: wire::cursor(&receipt)?,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::flow_store::timer::Timer;
    use chrono::{TimeZone, Utc};

    fn record(
        id: u128,
        status: TimerStatus,
        due: i64,
        ended: Option<i64>,
        content: serde_json::Value,
    ) -> TimerRecord {
        let at = |seconds: i64| Utc.timestamp_opt(seconds, 0).unwrap();
        TimerRecord {
            timer: Timer {
                id: Uuid::from_u128(id),
                due_at: at(due),
                content,
            },
            history_head: None,
            scheduled_at: at(10),
            status,
            ended_at: ended.map(at),
        }
    }

    fn address() -> FlowAddress {
        FlowAddress {
            session_id: atman_proto::SessionId(Uuid::from_u128(1)),
            instance_id: Uuid::from_u128(2),
        }
    }

    #[test]
    fn scheduled_timers_come_first_by_due_time_then_the_latest_finished() {
        let text = |value: &str| serde_json::json!(value);
        let records = vec![
            record(1, TimerStatus::Fired, 100, Some(200), text("fired early")),
            record(2, TimerStatus::Scheduled, 900, None, text("later")),
            record(
                3,
                TimerStatus::Cancelled,
                100,
                Some(300),
                text("cancelled late"),
            ),
            record(4, TimerStatus::Scheduled, 500, None, text("sooner")),
            record(
                5,
                TimerStatus::Cancelled,
                100,
                None,
                text("cancelled by close"),
            ),
        ];
        let shown = page(address(), records, &Redactor::builtin());
        let order: Vec<_> = shown.timers.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(
            order,
            [
                "sooner",
                "later",
                "cancelled late",
                "fired early",
                "cancelled by close"
            ]
        );
        assert_eq!(shown.total, 5);
        assert_eq!(shown.timers[4].ended_at, None);
        let wire = serde_json::to_value(&shown.timers[0]).unwrap();
        assert_eq!(wire["status"], "scheduled");
        assert!(wire.get("ended_at").is_none());
    }

    #[test]
    fn a_label_is_one_masked_line_cut_at_400_bytes_and_never_raw_json_of_a_secret() {
        let redactor = Redactor::builtin();
        let content = serde_json::json!({"note": "deploy", "env": "API_KEY=abc123 DB_PASS=hunter2222", "bearer": "sk-abcdefghijklmnop1234567890"});
        let shown = label(&content, &redactor);
        for secret in ["abc123", "hunter2222", "abcdefghijklmnop"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains("deploy") && !shown.contains('\n'));
        assert_eq!(
            label(&serde_json::json!("  two\n lines "), &redactor),
            "two lines"
        );
        let long = label(&serde_json::json!("x ".repeat(5000)), &redactor);
        assert!(long.ends_with('…') && long.len() <= LABEL_BYTES + '…'.len_utf8());
    }

    #[test]
    fn at_most_sixty_four_rows_are_sent_and_the_total_says_how_many_exist() {
        let records: Vec<_> = (0..100)
            .map(|id| {
                record(
                    id + 1,
                    TimerStatus::Scheduled,
                    1000 + id as i64,
                    None,
                    serde_json::json!("t"),
                )
            })
            .collect();
        let shown = page(address(), records, &Redactor::builtin());
        assert_eq!((shown.timers.len(), shown.total), (MAX_ROWS, 100));
        assert_eq!(shown.timers[0].id, Uuid::from_u128(1));
    }
}

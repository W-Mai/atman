//! Local operator view of the timers a Flow has scheduled, and the cancel of one of them.
use crate::flows::{FlowAddress, FlowCursor};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFlowTimers {
    pub flow: FlowAddress,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlowTimerStatus {
    Scheduled,
    Fired,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct FlowTimerRow {
    pub id: Uuid,
    pub status: FlowTimerStatus,
    pub scheduled_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
    /// When the timer fired or was cancelled. Absent while it is scheduled, and for a timer that
    /// was cancelled by closing the Flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// What the timer will send, on one line: masked and cut at 400 bytes. Never the raw content.
    #[schema(max_length = 404)]
    pub label: String,
}

/// Scheduled timers first by due time, then finished ones with the latest end first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct FlowTimersPage {
    pub flow: FlowAddress,
    /// All timers the Flow has recorded, including the ones left out of `timers`.
    pub total: usize,
    #[schema(max_items = 64)]
    pub timers: Vec<FlowTimerRow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelTimerRequest {
    pub flow: FlowAddress,
    pub id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct CancelTimerResponse {
    pub flow: FlowAddress,
    pub id: Uuid,
    pub receipt: FlowCursor,
}

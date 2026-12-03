use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ActivityPosition {
    pub session: Uuid,
    pub before: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HostActivityRequest {
    pub after: Option<ActivityPosition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Running,
    Waiting,
    Closing,
    Interrupted,
    Idle,
    Closed,
    Detached,
    Unavailable,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ActivityEntry {
    pub flow: FlowAddress,
    pub title: String,
    pub session_title: Option<String>,
    pub state: ActivityState,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HostActivityPage {
    pub after: Option<ActivityPosition>,
    #[schema(max_items = 32)]
    pub entries: Vec<ActivityEntry>,
    pub next: Option<ActivityPosition>,
    pub warnings: Vec<String>,
}

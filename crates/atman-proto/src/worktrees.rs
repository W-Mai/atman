//! Local operator views over registered worktrees.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{flows::FlowAddress, overview::WorkbenchCheckout};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorktreeScanCursor {
    Projects {
        before: String,
    },
    Sessions {
        before: Uuid,
    },
    Flows {
        session_id: Option<Uuid>,
        before: Option<Uuid>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ReadWorktreeDirectory {
    pub flow: FlowAddress,
    pub after: Option<WorktreeScanCursor>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorktreeDirectoryPage {
    pub flow: FlowAddress,
    pub next: Option<WorktreeScanCursor>,
    pub locations: Vec<WorktreeLocation>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorktreeSource {
    Project { fingerprint: String },
    Session { session_id: Uuid },
    Flow { flow: FlowAddress },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorktreeLocation {
    pub source: WorktreeSource,
    pub repository: String,
    pub storage: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ReadWorktreeRegistry {
    pub flow: FlowAddress,
    pub source: WorktreeSource,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorktreeRegistryView {
    pub flow: FlowAddress,
    pub location: WorktreeLocation,
    pub registry_present: bool,
    pub entries: Vec<WorktreeEntry>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorktreeEntry {
    pub id: String,
    pub path: String,
    pub state: String,
    pub retained: bool,
    pub checkout: WorkbenchCheckout,
    pub references: Vec<FlowAddress>,
    pub retention_target: Option<bool>,
    pub releasable: bool,
    pub pending_force: Option<bool>,
    pub observed: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorktreeChange {
    Retain { retained: bool },
    Release { force: bool },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ChangeWorktree {
    pub flow: FlowAddress,
    pub source: WorktreeSource,
    pub id: String,
    pub observed: String,
    pub change: WorktreeChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorktreeChangeResponse {
    pub flow: FlowAddress,
    pub source: WorktreeSource,
    pub id: String,
    pub state: String,
    pub retained: bool,
}

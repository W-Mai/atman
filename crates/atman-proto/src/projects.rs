//! Public projection and Pin command for the registered Project directory.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    SessionId,
    flows::{FlowAddress, FlowCursor},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectListCursor {
    /// Revision of the directory contents returned with the previous page.
    pub revision: String,
    pub offset: u32,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListProjectsRequest {
    /// Maximum number of entries, from 1 to 50. Defaults to 50.
    #[schema(minimum = 1, maximum = 50)]
    pub limit: Option<u32>,
    pub after: Option<ProjectListCursor>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ProjectListEntry {
    pub fingerprint: String,
    pub display_name: String,
    /// Display path and join key for existing Session summaries. It grants no filesystem access.
    pub project_root: String,
    pub pinned: bool,
    pub archived: bool,
    pub last_opened: DateTime<Utc>,
    /// Whether the project's directory exists on the host. Left out by a host that does not check it.
    /// Operator tokens only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_available: Option<bool>,
    /// Where Atman keeps data for new Sessions of the project. Left out when the host could not read
    /// its configuration. Operator tokens only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_scope: Option<crate::settings::ProjectStorageScope>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ProjectListPage {
    pub revision: String,
    pub projects: Vec<ProjectListEntry>,
    pub after: Option<ProjectListCursor>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectDirectoryTarget {
    Projects,
    Sessions { project_root: Option<String> },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSessionSort {
    #[default]
    NewestFirst,
    OldestFirst,
    NameAscending,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadProjectDirectoryRequest {
    pub target: ProjectDirectoryTarget,
    #[serde(default)]
    pub sort: ProjectSessionSort,
    #[schema(max_length = 256)]
    pub search: Option<String>,
    #[schema(minimum = 1, maximum = 50)]
    pub limit: Option<u32>,
    pub after: Option<ProjectListCursor>,
    /// Observe the current stored catalog for a first page.
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSessionKind {
    Native,
    Legacy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ProjectSessionEntry {
    pub id: SessionId,
    pub kind: ProjectSessionKind,
    pub title: String,
    pub updated_at: Option<DateTime<Utc>>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleanup_pending: bool,
    /// The end of the latest output of the Session's default Flow, masked, at most 512 characters.
    /// Only the Sessions in a project's `preview` list carry it, and only once it has been read:
    /// a first request may leave it out and a later one fills it. Operator tokens only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(max_length = 512)]
    pub preview: Option<String>,
    /// The goal of the default Flow of a Session that is loaded on the host right now, masked, at most
    /// 512 characters. A Session nobody has loaded has none: the host reads no journal for it, as the
    /// terminal's Project panel does. Operator tokens only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(max_length = 512)]
    pub goal: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ProjectDirectoryGroup {
    pub project_root: Option<String>,
    pub label: String,
    pub record: Option<ProjectListEntry>,
    pub session_count: u32,
    pub preview: Vec<ProjectSessionEntry>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectDirectoryRows {
    Projects {
        projects: Vec<ProjectDirectoryGroup>,
    },
    Sessions {
        project_root: Option<String>,
        sessions: Vec<ProjectSessionEntry>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ProjectDirectoryPage {
    pub revision: String,
    pub catalog_revision: String,
    pub sort: ProjectSessionSort,
    pub total: u32,
    pub rows: ProjectDirectoryRows,
    pub after: Option<ProjectListCursor>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadProjectDirectoryResponse {
    Ready { page: ProjectDirectoryPage },
    Changed,
    UnknownProject,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetProjectPinnedRequest {
    pub fingerprint: String,
    /// Directory revision observed with the target Project.
    pub expected_revision: String,
    pub pinned: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct SetProjectPinnedResponse {
    pub revision: String,
    pub project: ProjectListEntry,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectDirectoryEdit {
    SetArchived { archived: bool },
    Delete,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditProjectRequest {
    pub fingerprint: String,
    pub expected_revision: String,
    pub change: ProjectDirectoryEdit,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct EditProjectResponse {
    pub revision: String,
    pub fingerprint: String,
    pub project: Option<ProjectListEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkspaceRootsRequest {}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRoot {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRoots {
    pub roots: Vec<WorkspaceRoot>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkspaceFoldersRequest {
    pub root_id: String,
    pub components: Vec<String>,
    #[schema(minimum = 1, maximum = 50)]
    pub limit: Option<u32>,
    pub after: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFolderPage {
    pub root_id: String,
    pub components: Vec<String>,
    pub folders: Vec<String>,
    /// A short-lived receipt for the observed directory and current authorization.
    pub selection: Uuid,
    pub after: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceBrowseFailure {
    Busy,
    InvalidPolicy,
    UnknownRoot,
    DirectoryUnavailable,
    DirectoryChanged,
    DirectoryTooLarge,
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceRootsResponse {
    Ready { directory: WorkspaceRoots },
    Unavailable { reason: WorkspaceBrowseFailure },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceFolderResponse {
    Ready { page: WorkspaceFolderPage },
    Unavailable { reason: WorkspaceBrowseFailure },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenWorkspaceRequest {
    pub operation_id: Uuid,
    pub selection: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceOpenStatusRequest {
    pub operation_id: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceOpenFailure {
    SelectionExpired,
    DirectoryChanged,
    ReadOnlyRoot,
    DirectoryUnavailable,
    InvalidConfiguration,
    ProjectUnavailable,
    SessionUnavailable,
    ConversationUnavailable,
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceOpenProgress {
    Unseen,
    Prepared,
    ProjectPinned {
        fingerprint: String,
    },
    SessionCreated {
        fingerprint: String,
        session_id: SessionId,
        catalog: FlowCursor,
    },
    ConversationReady {
        fingerprint: String,
        flow: FlowAddress,
        catalog: FlowCursor,
        receipt: FlowCursor,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceOpenResponse {
    pub operation_id: Uuid,
    pub progress: WorkspaceOpenProgress,
    pub failure: Option<WorkspaceOpenFailure>,
}

/// Local operator changes target the exact catalog presented for review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NameSessionRequest {
    pub flow: FlowAddress,
    pub expected_catalog: FlowCursor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditSessionRequest {
    pub session_id: SessionId,
    pub expected_catalog: FlowCursor,
    pub change: SessionDirectoryChange,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionDirectoryChange {
    Rename { title: Option<String> },
    Move { project_root: Option<String> },
    SetDefaultFlow { instance_id: Uuid },
    SetFlowArchived { instance_id: Uuid, archived: bool },
    Delete,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditSessionResponse {
    Updated {
        view: crate::responses::SessionView,
    },
    Deleted {
        session_id: SessionId,
        reviewed: FlowCursor,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_sends_no_host_facts_still_decodes_and_encodes_without_them() {
        let old = serde_json::json!({
            "fingerprint": "0123456789abcdef", "display_name": "p", "project_root": "/p",
            "pinned": false, "archived": false, "last_opened": "2026-12-08T00:00:00Z",
        });
        let entry: ProjectListEntry = serde_json::from_value(old.clone()).unwrap();
        assert_eq!((entry.path_available, entry.storage_scope), (None, None));
        assert_eq!(serde_json::to_value(&entry).unwrap(), old);
    }

    #[test]
    fn a_session_row_without_a_goal_has_no_goal_field_and_an_old_row_decodes() {
        let old = serde_json::json!({"id": Uuid::nil(), "kind": "native", "title": "t", "available": true});
        let row: ProjectSessionEntry = serde_json::from_value(old).unwrap();
        assert_eq!(row.goal, None);
        assert!(serde_json::to_value(&row).unwrap().get("goal").is_none());
        let row = ProjectSessionEntry {
            goal: Some("Ship".into()),
            ..row
        };
        assert_eq!(serde_json::to_value(&row).unwrap()["goal"], "Ship");
    }

    #[test]
    fn host_facts_use_the_names_the_web_client_reads() {
        let entry: ProjectListEntry = serde_json::from_value(serde_json::json!({
            "fingerprint": "0123456789abcdef", "display_name": "p", "project_root": "/p",
            "pinned": false, "archived": false, "last_opened": "2026-12-08T00:00:00Z",
            "path_available": false, "storage_scope": "local",
        }))
        .unwrap();
        assert_eq!(entry.path_available, Some(false));
        assert_eq!(
            entry.storage_scope,
            Some(crate::settings::ProjectStorageScope::Local)
        );
    }
}

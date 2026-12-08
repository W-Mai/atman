//! Browse Project records through the authenticated operator's current storage profile.

use atman_proto::{
    JsonRpcError,
    projects::{
        EditProjectRequest, EditProjectResponse, ListProjectsRequest, ProjectDirectoryEdit,
        ProjectListCursor, ProjectListEntry, ProjectListPage, SetProjectPinnedRequest,
        SetProjectPinnedResponse,
    },
};
use atman_runtime::{
    flow_runtime::host::{HostOperationToken, ProfileHandle},
    project_catalog::{ObservedProjectEdit, ProjectCatalogStore, ProjectRecord},
};
use serde_json::Value;

use crate::DaemonState;

pub(crate) mod indexed;
mod sessions;
pub(crate) use sessions::{SessionDirectory, read_directory};

const PAGE_ROWS: u32 = 50;
// Includes headroom for response metadata and array punctuation.
const PAGE_ROW_BYTES: usize = 128 * 1024 - 1024;

fn validate_page(
    limit: Option<u32>,
    after: Option<&ProjectListCursor>,
) -> Result<(), JsonRpcError> {
    if limit.is_some_and(|limit| !(1..=PAGE_ROWS).contains(&limit)) {
        return Err(JsonRpcError::invalid_params(
            "Project page limit must be from 1 to 50",
        ));
    }
    if after.is_some_and(|cursor| cursor.offset == 0 || !lower_hex(&cursor.revision, 64)) {
        return Err(JsonRpcError::invalid_params(
            "Invalid Project directory cursor",
        ));
    }
    Ok(())
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub(crate) fn parse_pin(params: Value) -> Result<SetProjectPinnedRequest, JsonRpcError> {
    let request: SetProjectPinnedRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid Project Pin command"))?;
    validate_project_revision(&request.fingerprint, &request.expected_revision)?;
    Ok(request)
}

pub(crate) fn parse_edit(params: Value) -> Result<EditProjectRequest, JsonRpcError> {
    let request: EditProjectRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid Project edit command"))?;
    validate_project_revision(&request.fingerprint, &request.expected_revision)?;
    Ok(request)
}

fn validate_project_revision(fingerprint: &str, revision: &str) -> Result<(), JsonRpcError> {
    if !lower_hex(fingerprint, 16) || !lower_hex(revision, 64) {
        return Err(JsonRpcError::invalid_params(
            "Invalid Project fingerprint or directory revision",
        ));
    }
    Ok(())
}

pub(crate) async fn set_pinned(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<SetProjectPinnedResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request = parse_pin(params)?;
    let (owner, operation) = project_owner(state).await?;
    let (record, revision) = owner
        .set_project_pinned(
            request.fingerprint,
            request.expected_revision,
            request.pinned,
            operation,
        )
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::NotConnected => JsonRpcError::application(error.to_string()),
            _ => JsonRpcError::application(
                "Project Pin outcome is unavailable; refresh the directory",
            ),
        })?;
    Ok(SetProjectPinnedResponse {
        revision,
        project: describe(state, vec![record]).await.swap_remove(0),
    })
}

pub(crate) async fn edit(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<EditProjectResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request = parse_edit(params)?;
    let edit = match request.change {
        ProjectDirectoryEdit::SetArchived { archived } => ObservedProjectEdit::Archive(archived),
        ProjectDirectoryEdit::Delete => ObservedProjectEdit::Delete,
    };
    let (owner, operation) = project_owner(state).await?;
    let receipt = owner
        .edit_project(
            request.fingerprint.clone(),
            request.expected_revision,
            edit,
            operation,
        )
        .await
        .map_err(|error| JsonRpcError::application(error.to_string()))?;
    let project = match receipt.project {
        Some(record) => Some(describe(state, vec![record]).await.swap_remove(0)),
        None => None,
    };
    Ok(EditProjectResponse {
        revision: receipt.revision,
        fingerprint: request.fingerprint,
        project,
    })
}

async fn project_owner(
    state: &DaemonState,
) -> Result<(ProfileHandle, HostOperationToken), JsonRpcError> {
    let host = state.runtime_host();
    let operation = host
        .retain_host_operation()
        .map_err(|error| JsonRpcError::application(error.to_string()))?;
    let owner = match host.profile_control_port() {
        Some(owner) => owner,
        None => host
            .open_profile(state.data_dir())
            .await
            .map_err(|_| JsonRpcError::application("Project Profile owner is unavailable"))?,
    };
    Ok((owner, operation))
}

fn entry(record: ProjectRecord) -> ProjectListEntry {
    ProjectListEntry {
        fingerprint: record.fingerprint,
        display_name: record.display_name,
        project_root: record.root.to_string_lossy().into_owned(),
        pinned: record.pinned,
        archived: record.archived,
        last_opened: record.last_opened,
        path_available: None,
        storage_scope: None,
    }
}

/// Time the disk checks of one answer may take. A directory on a hung mount blocks its `stat`
/// without end, and `describe` runs while the directory refresh lock is held.
const FACTS_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// The result of `work` run on the blocking pool, or nothing when it has not finished within
/// `budget`: the entries then carry neither fact, as for a check that could not run.
///
/// shortcut: a stuck `stat` cannot be cancelled, so its blocking thread stays until the mount
/// answers. Upgrade to a per-path check with a skip list if a mount stays down for long.
async fn within<T: Send + 'static>(
    budget: std::time::Duration,
    work: impl FnOnce() -> Vec<T> + Send + 'static,
) -> Vec<T> {
    match tokio::time::timeout(budget, tokio::task::spawn_blocking(work)).await {
        Ok(done) => done.unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// The wire entries of `records`, with what the terminal's Project panel shows besides them: whether
/// the directory exists and where new Sessions keep their data (`tui_projects.rs`). Both read the
/// disk, so they run on the blocking pool. A record whose checks could not run keeps neither fact.
pub(crate) async fn describe(
    state: &DaemonState,
    records: Vec<ProjectRecord>,
) -> Vec<ProjectListEntry> {
    let mut entries: Vec<_> = records.iter().cloned().map(entry).collect();
    let config_dir = state
        .launcher()
        .as_ref()
        .and_then(|launcher| launcher.config_dir.clone());
    let facts = within(FACTS_BUDGET, move || {
        let hub = crate::bootstrap::resolve_config_hub(config_dir.as_deref()).ok();
        records
            .iter()
            .map(|record| {
                let scope = hub
                    .as_ref()
                    .and_then(|hub| hub.project_storage_scope(&record.root));
                (record.path_available(), scope)
            })
            .collect::<Vec<_>>()
    })
    .await;
    for (entry, (available, scope)) in entries.iter_mut().zip(facts) {
        entry.path_available = Some(available);
        entry.storage_scope = scope.map(crate::flow_service::project_storage::wire);
    }
    entries
}

pub(crate) async fn list(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<ProjectListPage, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request: ListProjectsRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid Project directory query"))?;
    validate_page(request.limit, request.after.as_ref())?;
    let observation = ProjectCatalogStore::new(state.data_dir())
        .observe()
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::WouldBlock => {
                JsonRpcError::application("Project directory reader is busy; retry")
            }
            std::io::ErrorKind::InvalidData => JsonRpcError::application(
                "Project directory exceeds the read budget or has an unsupported version",
            ),
            _ => JsonRpcError::application("Project directory is unavailable"),
        })?;
    let revision = observation.revision;
    let offset = match request.after {
        Some(cursor) if cursor.revision == revision => cursor.offset as usize,
        Some(_) => {
            return Err(JsonRpcError::application(
                "Project directory changed; restart paging",
            ));
        }
        None => 0,
    };
    let total = observation.catalog.projects.len();
    if offset != 0 && offset >= total {
        return Err(JsonRpcError::invalid_params(
            "Project directory cursor is outside the snapshot",
        ));
    }
    let limit = request.limit.unwrap_or(PAGE_ROWS) as usize;
    let mut projects = Vec::with_capacity(limit);
    let mut available = PAGE_ROW_BYTES;
    let records = observation
        .catalog
        .projects
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();
    for entry in describe(state, records).await {
        let bytes = serde_json::to_vec(&entry)
            .map_err(|_| JsonRpcError::internal("Project entry could not be encoded"))?
            .len();
        if bytes > available {
            if projects.is_empty() {
                return Err(JsonRpcError::application(
                    "Project entry exceeds the page byte budget",
                ));
            }
            break;
        }
        available -= bytes;
        projects.push(entry);
    }
    let next = offset + projects.len();
    let after = (next < total).then(|| ProjectListCursor {
        revision: revision.clone(),
        offset: u32::try_from(next).expect("row count is bounded by the catalog byte budget"),
    });
    Ok(ProjectListPage {
        revision,
        projects,
        after,
    })
}

#[cfg(test)]
mod tests {
    use super::within;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn a_disk_check_that_hangs_gives_no_facts_within_the_budget() {
        let started = Instant::now();
        let hung = within(Duration::from_millis(100), || {
            // Stands in for a `stat` on a mount that does not answer.
            std::thread::sleep(Duration::from_millis(1500));
            vec![(true, None::<u8>)]
        })
        .await;
        assert!(hung.is_empty());
        assert!(started.elapsed() < Duration::from_millis(1000));
        assert_eq!(within(Duration::from_secs(5), || vec![1, 2]).await, [1, 2]);
    }
}

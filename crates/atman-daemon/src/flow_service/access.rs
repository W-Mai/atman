//! Operator inspection and management of durable cross-session / cross-project `SessionAccess` grants.

use std::collections::BTreeSet;
use std::path::Path;

use atman_proto::{
    JsonRpcError,
    access::{
        FlowAccessAction, GrantSessionAccessRequest, GrantSessionAccessResponse,
        ReadSessionAccessRequest, ReadSessionAccessResponse, RevokeSessionAccessRequest,
        RevokeSessionAccessResponse, SessionAccessGrantView, SessionAccessTarget,
    },
};
use atman_runtime::flow_store::{
    RuntimeStore,
    access::{AccessTarget, FlowAction, FlowGrant},
};
use serde_json::Value;
use uuid::Uuid;

use super::{address, core_address};
use crate::DaemonState;

fn normalize_root(raw: &str) -> String {
    let path = Path::new(raw);
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn to_wire_action(action: FlowAction) -> FlowAccessAction {
    match action {
        FlowAction::Discover => FlowAccessAction::Discover,
        FlowAction::ReadOutput => FlowAccessAction::ReadOutput,
        FlowAction::ReadContext => FlowAccessAction::ReadContext,
        FlowAction::Send => FlowAccessAction::Send,
        FlowAction::Watch => FlowAccessAction::Watch,
        FlowAction::Control => FlowAccessAction::Control,
        FlowAction::ManageGoal => FlowAccessAction::ManageGoal,
        FlowAction::Rename => FlowAccessAction::Rename,
        FlowAction::ApprovePermission => FlowAccessAction::ApprovePermission,
        FlowAction::Delegate => FlowAccessAction::Delegate,
    }
}

fn from_wire_action(action: FlowAccessAction) -> FlowAction {
    match action {
        FlowAccessAction::Discover => FlowAction::Discover,
        FlowAccessAction::ReadOutput => FlowAction::ReadOutput,
        FlowAccessAction::ReadContext => FlowAction::ReadContext,
        FlowAccessAction::Send => FlowAction::Send,
        FlowAccessAction::Watch => FlowAction::Watch,
        FlowAccessAction::Control => FlowAction::Control,
        FlowAccessAction::ManageGoal => FlowAction::ManageGoal,
        FlowAccessAction::Rename => FlowAction::Rename,
        FlowAccessAction::ApprovePermission => FlowAction::ApprovePermission,
        FlowAccessAction::Delegate => FlowAction::Delegate,
    }
}

fn to_wire_target(target: &AccessTarget) -> SessionAccessTarget {
    match target {
        AccessTarget::Flow(flow) => SessionAccessTarget::Flow {
            flow: address(flow),
        },
        AccessTarget::Session(session_id) => SessionAccessTarget::Session {
            session_id: *session_id,
        },
        AccessTarget::AllSessions => SessionAccessTarget::AllSessions,
        AccessTarget::RemoteHost(host) => SessionAccessTarget::RemoteHost { host: host.clone() },
    }
}

fn from_wire_target(target: SessionAccessTarget) -> Result<AccessTarget, JsonRpcError> {
    match target {
        SessionAccessTarget::Flow { flow } => {
            if flow.session_id.0.is_nil() || flow.instance_id.is_nil() {
                return Err(JsonRpcError::invalid_params(
                    "flow target identity must not be nil",
                ));
            }
            Ok(AccessTarget::Flow(core_address(flow)))
        }
        SessionAccessTarget::Session { session_id } => {
            if session_id.is_nil() {
                return Err(JsonRpcError::invalid_params(
                    "session target identity must not be nil",
                ));
            }
            Ok(AccessTarget::Session(session_id))
        }
        SessionAccessTarget::AllSessions => Ok(AccessTarget::AllSessions),
        SessionAccessTarget::RemoteHost { host } => {
            if host.trim().is_empty() {
                return Err(JsonRpcError::invalid_params(
                    "remote host alias must not be empty",
                ));
            }
            Ok(AccessTarget::RemoteHost(host))
        }
    }
}

fn session_metadata(state: &DaemonState, session_id: Uuid) -> (Option<String>, Option<String>) {
    let live_title = state
        .session_service
        .get()
        .and_then(|service| service.host.session(session_id).ok())
        .and_then(|session| session.subscribe_title().borrow().clone());
    let Ok(recorded) = RuntimeStore::inspect_session(state.data_dir(), session_id) else {
        return (live_title, None);
    };
    let title = live_title
        .or(recorded.projection.title)
        .or(Some(recorded.projection.descriptor.title))
        .filter(|value| !value.trim().is_empty());
    let project = recorded
        .projection
        .project
        .or(recorded.projection.descriptor.project)
        .map(|project| project.root().to_string_lossy().into_owned());
    (title, project)
}

fn project_grant(
    state: &DaemonState,
    source_session_id: Uuid,
    source_project_root: Option<&str>,
    grant: &FlowGrant,
) -> SessionAccessGrantView {
    let (target_session_title, target_project_root, cross_project) = match &grant.target {
        AccessTarget::AllSessions => (Some("All sessions on host".into()), None, true),
        AccessTarget::RemoteHost(host) => (Some(format!("Remote host {host}")), None, true),
        AccessTarget::Session(target_id) => {
            let (title, root) = session_metadata(state, *target_id);
            let same = if *target_id == source_session_id {
                true
            } else {
                match (source_project_root, root.as_deref()) {
                    (Some(left), Some(right)) => normalize_root(left) == normalize_root(right),
                    _ => false,
                }
            };
            (title, root, !same)
        }
        AccessTarget::Flow(flow) => {
            let (title, root) = session_metadata(state, flow.session_id.0);
            let same = if flow.session_id.0 == source_session_id {
                true
            } else {
                match (source_project_root, root.as_deref()) {
                    (Some(left), Some(right)) => normalize_root(left) == normalize_root(right),
                    _ => false,
                }
            };
            (title, root, !same)
        }
    };
    SessionAccessGrantView {
        grant_id: grant.id,
        grantee: address(&grant.grantee),
        target: to_wire_target(&grant.target),
        actions: grant.actions.iter().copied().map(to_wire_action).collect(),
        target_session_title,
        target_project_root,
        cross_project,
    }
}

/// Read durable `SessionAccess` grants without cold-opening an execution owner.
pub(crate) async fn read(
    state: &DaemonState,
    params: Value,
) -> Result<ReadSessionAccessResponse, JsonRpcError> {
    let request: ReadSessionAccessRequest = serde_json::from_value(params)
        .map_err(|error| JsonRpcError::invalid_params(format!("invalid session.access: {error}")))?;
    if request.session_id.is_nil() {
        return Err(JsonRpcError::invalid_params("session_id must not be nil"));
    }
    let session_id = request.session_id;
    let (_, source_project_root) = session_metadata(state, session_id);
    let live_grants = if let Some(handle) = state
        .session_service
        .get()
        .and_then(|service| service.host.session(session_id).ok())
    {
        let snapshot = handle
            .snapshot()
            .await
            .map_err(|error| JsonRpcError::application(error.to_string()))?;
        snapshot
            .catalog
            .access
            .grants()
            .filter(|record| !record.revoked)
            .map(|record| record.grant.clone())
            .collect::<Vec<_>>()
    } else {
        let data_dir = state.data_dir().to_path_buf();
        let recorded = tokio::task::spawn_blocking(move || {
            RuntimeStore::inspect_session(&data_dir, session_id)
        })
        .await
        .map_err(|error| JsonRpcError::internal(error.to_string()))?
        .map_err(|error| JsonRpcError::application(error.to_string()))?;
        recorded
            .projection
            .access
            .grants()
            .filter(|record| !record.revoked)
            .map(|record| record.grant.clone())
            .collect::<Vec<_>>()
    };
    let grants = live_grants
        .iter()
        .map(|grant| project_grant(state, session_id, source_project_root.as_deref(), grant))
        .collect();
    Ok(ReadSessionAccessResponse { session_id, grants })
}

pub(crate) async fn grant(
    state: &DaemonState,
    params: Value,
) -> Result<GrantSessionAccessResponse, JsonRpcError> {
    let request: GrantSessionAccessRequest = serde_json::from_value(params).map_err(|error| {
        JsonRpcError::invalid_params(format!("invalid session.grant_access: {error}"))
    })?;
    if request.session_id.is_nil() || request.grantee.session_id.0 != request.session_id {
        return Err(JsonRpcError::invalid_params(
            "grantee must belong to the target session",
        ));
    }
    if request.grantee.instance_id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "grantee instance_id must not be nil",
        ));
    }
    let actions: BTreeSet<FlowAction> = request
        .actions
        .into_iter()
        .map(from_wire_action)
        .collect();
    if actions.is_empty() {
        return Err(JsonRpcError::invalid_params(
            "grant requires at least one action",
        ));
    }
    let target = from_wire_target(request.target)?;
    let grant = FlowGrant {
        id: Uuid::now_v7(),
        grantee: core_address(request.grantee),
        target,
        actions,
    };
    let service = super::service(state);
    let session = service
        .host
        .open_session(state.data_dir(), request.session_id)
        .await
        .map_err(|error| JsonRpcError::application(error.to_string()))?;
    for attempt in 0..3 {
        let expected = session
            .snapshot()
            .await
            .map_err(|error| JsonRpcError::application(error.to_string()))?
            .cursor;
        match session.grant_access(expected, grant.clone()).await {
            Ok(_) => {
                let (_, source_project_root) = session_metadata(state, request.session_id);
                let view = project_grant(
                    state,
                    request.session_id,
                    source_project_root.as_deref(),
                    &grant,
                );
                return Ok(GrantSessionAccessResponse {
                    session_id: request.session_id,
                    grant: view,
                });
            }
            Err(error)
                if attempt < 2
                    && error.kind() == std::io::ErrorKind::InvalidInput
                    && error.to_string().contains("cursor") =>
            {
                continue;
            }
            Err(error) => return Err(JsonRpcError::application(error.to_string())),
        }
    }
    Err(JsonRpcError::application(
        "could not commit session access grant",
    ))
}

pub(crate) async fn revoke(
    state: &DaemonState,
    params: Value,
) -> Result<RevokeSessionAccessResponse, JsonRpcError> {
    let request: RevokeSessionAccessRequest = serde_json::from_value(params).map_err(|error| {
        JsonRpcError::invalid_params(format!("invalid session.revoke_access: {error}"))
    })?;
    if request.session_id.is_nil() || request.grant_id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "session_id and grant_id must not be nil",
        ));
    }
    let service = super::service(state);
    let session = service
        .host
        .open_session(state.data_dir(), request.session_id)
        .await
        .map_err(|error| JsonRpcError::application(error.to_string()))?;
    for attempt in 0..3 {
        let expected = session
            .snapshot()
            .await
            .map_err(|error| JsonRpcError::application(error.to_string()))?
            .cursor;
        match session.revoke_access(expected, request.grant_id).await {
            Ok(_) => {
                return Ok(RevokeSessionAccessResponse {
                    session_id: request.session_id,
                    grant_id: request.grant_id,
                });
            }
            Err(error)
                if attempt < 2
                    && error.kind() == std::io::ErrorKind::InvalidInput
                    && error.to_string().contains("cursor") =>
            {
                continue;
            }
            Err(error) => return Err(JsonRpcError::application(error.to_string())),
        }
    }
    Err(JsonRpcError::application(
        "could not revoke session access grant",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::flow_runtime::host::RuntimeHost;
    use atman_runtime::flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, SessionDescriptor,
    };
    use atman_runtime::source_program::RevisionBundle;
    use atman_runtime::storage::ProjectContext;

    fn flow_descriptor(session_id: Uuid) -> FlowDescriptor {
        FlowDescriptor {
            address: FlowRef {
                session_id: session_id.into(),
                instance_id: FlowInstanceId::now(),
            },
            creation_request: Uuid::now_v7(),
            created_by: None,
            content: EntrySnapshot {
                name: "main".into(),
                path: "main.at".into(),
                bundle: RevisionBundle {
                    entry: "main.at".into(),
                    sources: [("main.at".into(), "flow main() { }".into())].into(),
                    edges: Default::default(),
                },
            }
            .into(),
        }
    }

    #[tokio::test]
    async fn session_access_read_grant_and_revoke_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let proj_a_dir = dir.path().join("project-alpha");
        let proj_b_dir = dir.path().join("project-beta");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&proj_a_dir).unwrap();
        std::fs::create_dir_all(&proj_b_dir).unwrap();

        let hub = atman_runtime::config_hub::ConfigHub::from_config_dir(dir.path().join("config"));
        let proj_a = ProjectContext::resolve(&hub, &proj_a_dir, &data_dir).unwrap();
        let proj_b = ProjectContext::resolve(&hub, &proj_b_dir, &data_dir).unwrap();

        let root = RuntimeStore::open(&data_dir).unwrap();
        let seed = RuntimeHost::default();
        let sess_a_id = Uuid::now_v7();
        let sess_b_id = Uuid::now_v7();
        let sess_a = seed
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_a_id,
                    title: "Alpha Work".into(),
                    project: Some(proj_a),
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let _sess_b = seed
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_b_id,
                    title: "Beta Backend".into(),
                    project: Some(proj_b),
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let flow_a = sess_a
            .create_flow(flow_descriptor(sess_a_id))
            .await
            .unwrap()
            .address()
            .clone();
        seed.shutdown().await.unwrap();

        let state = DaemonState::new(data_dir);
        // 1. Reading detached session never cold-opens an execution owner.
        let initial = read(
            &state,
            serde_json::to_value(ReadSessionAccessRequest {
                session_id: sess_a_id,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(initial.grants.is_empty());
        assert!(state.session_service.get().is_none());

        // 2. Grant cross-project access.
        let granted = grant(
            &state,
            serde_json::to_value(GrantSessionAccessRequest {
                session_id: sess_a_id,
                grantee: address(&flow_a),
                target: SessionAccessTarget::Session {
                    session_id: sess_b_id,
                },
                actions: vec![FlowAccessAction::Discover, FlowAccessAction::Send],
            })
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(granted.grant.cross_project);
        assert_eq!(
            granted.grant.target_session_title.as_deref(),
            Some("Beta Backend")
        );

        // 3. Read returns the persisted grant with target metadata.
        let listed = read(
            &state,
            serde_json::to_value(ReadSessionAccessRequest {
                session_id: sess_a_id,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(listed.grants.len(), 1);
        assert_eq!(listed.grants[0].grant_id, granted.grant.grant_id);

        // 4. Revoke removes it immediately.
        let revoked = revoke(
            &state,
            serde_json::to_value(RevokeSessionAccessRequest {
                session_id: sess_a_id,
                grant_id: granted.grant.grant_id,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(revoked.grant_id, granted.grant.grant_id);

        let after = read(
            &state,
            serde_json::to_value(ReadSessionAccessRequest {
                session_id: sess_a_id,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(after.grants.is_empty());
    }
}

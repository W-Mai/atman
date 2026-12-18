//! Session discovery shares the runtime's read-only catalog projection.

use anyhow::Result;
use atman_proto::{PersistentSessionSummary, SessionId, SessionStatus, SessionSummary};
use atman_runtime::flow_runtime::catalog::{
    CatalogStatus, SessionCatalog, SessionOverview, SessionSummary as RuntimeSummary,
};
use atman_runtime::flow_store::local_operator::LocalOperator;

use super::{SessionService, core_address, execution};
use crate::DaemonState;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) async fn host_sessions(
    state: &DaemonState,
    request: atman_proto::responses::ReadHostSessions,
) -> Result<atman_proto::responses::HostSessionsPage> {
    let page = super::overview::catalog(state)
        .page(request.before.map(|id| id.0), request.limit, |_| Ok(true))
        .await?;
    Ok(atman_proto::responses::HostSessionsPage {
        sessions: page
            .sessions
            .into_iter()
            .map(|summary_view| {
                summary(SessionOverview {
                    summary: summary_view,
                    default_goal: None,
                })
            })
            .collect(),
        next: page.next.map(SessionId),
        total: page.total,
    })
}

pub(super) async fn input_status(
    state: &DaemonState,
    request: atman_proto::flows::InputStatusRequest,
) -> Result<serde_json::Value> {
    input_status_for(state, request, LocalOperator::new(state.operator_id())).await
}

pub(crate) async fn input_status_for(
    state: &DaemonState,
    request: atman_proto::flows::InputStatusRequest,
    operator: LocalOperator,
) -> Result<serde_json::Value> {
    let service = state.session_service.get();
    let catalog = SessionCatalog::new(
        service.map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let flow = super::core_address(request.flow.clone());
    let mut observation = catalog
        .observe_operator_input(&flow, operator, request.request_id, |_| Ok(()))
        .await?;
    if observation.is_none()
        && let Some(service) = service
    {
        observation = catalog
            .observe_input_request(
                &flow,
                atman_runtime::flow_store::inbox::SenderIdentity::Host(service.host.generation()),
                request.request_id,
                |_| Ok(()),
            )
            .await?;
    }
    Ok(serde_json::to_value(
        atman_proto::responses::InputStatusResponse {
            flow: request.flow,
            request_id: request.request_id,
            observation: observation
                .map(super::wire::input_observation)
                .transpose()?,
        },
    )?)
}

pub(super) async fn execution_control(
    state: &DaemonState,
    request: atman_proto::execution::FlowExecutionRequest,
) -> Result<serde_json::Value> {
    let operator = state
        .session_service
        .get()
        .map_or(super::CONTROL_OPERATOR, |service| service.control_operator);
    Ok(serde_json::to_value(
        execution_control_for(state, request, operator, true).await?,
    )?)
}

pub(crate) async fn execution_control_for(
    state: &DaemonState,
    request: atman_proto::execution::FlowExecutionRequest,
    operator: uuid::Uuid,
    include_pause_keys: bool,
) -> Result<atman_proto::execution::FlowExecutionResponse> {
    use atman_proto::{execution::*, flows::FlowControl};
    use atman_rt::{InstanceActivity, InstanceState, Interruption, TurnPhase};
    use atman_runtime::flow_store::{control::ControlAction, inbox::SenderIdentity};

    let service = state.session_service.get();
    let catalog = SessionCatalog::new(
        service.map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let observed = catalog
        .observe_execution_control(
            &super::core_address(request.flow.clone()),
            SenderIdentity::User(operator),
            request.request_id,
        )
        .await?;
    let attached =
        service.is_some_and(|service| service.host.session(request.flow.session_id.0).is_ok());
    let mut allowed_actions = Vec::new();
    let mut interruption = None;
    let mut active_turn = None;
    let phase = FlowExecutionPhase::observe(observed.execution.state(), observed.loaded);
    match observed.execution.state() {
        InstanceState::Open(InstanceActivity::Active(active)) => {
            active_turn = Some(active.lease.turn.0.0);
            if observed.loaded && !state.is_stopping() && active.phase != TurnPhase::Cancelling {
                allowed_actions.push(FlowControl::CancelTurn);
            }
        }
        InstanceState::Open(InstanceActivity::Interrupted { reason, .. }) => {
            if !state.is_stopping() && attached {
                allowed_actions.push(FlowControl::Recover);
            }
            interruption = Some(match reason {
                Interruption::Cancelled => FlowInterruption::Cancelled,
                Interruption::Failed => FlowInterruption::Failed,
                Interruption::HostLost => FlowInterruption::HostLost,
            });
        }
        _ => {}
    }
    let control = observed
        .control
        .map(|record| -> anyhow::Result<_> {
            Ok(FlowExecutionControlReceipt {
                action: match record.action {
                    ControlAction::CancelTurn => FlowControl::CancelTurn,
                    ControlAction::Recover => FlowControl::Recover,
                    _ => unreachable!("execution projection only contains stop and recover"),
                },
                accepted: super::wire::cursor(&record.accepted)?,
                applied: record
                    .applied
                    .as_ref()
                    .map(super::wire::cursor)
                    .transpose()?,
            })
        })
        .transpose()?;
    Ok(FlowExecutionResponse {
        flow: request.flow,
        cursor: super::wire::cursor(&observed.cursor)?,
        revision: observed.execution.revision(),
        loaded: observed.loaded,
        paused: !observed.execution.pauses().is_empty(),
        pause_keys: include_pause_keys.then(|| {
            observed
                .execution
                .pauses()
                .iter()
                .map(|key| key.0)
                .collect()
        }),
        phase,
        active_turn,
        interruption,
        allowed_actions,
        request_id: request.request_id,
        control,
    })
}

pub(crate) async fn list(state: &DaemonState) -> Result<Vec<SessionSummary>> {
    // Listing must not initialize the Session service, profile, or any execution owner.
    let catalog = SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let mut rows = Vec::new();
    for id in catalog.ids().await? {
        let view = catalog
            .overview(id)
            .await
            .unwrap_or_else(|error| SessionOverview {
                summary: RuntimeSummary::unavailable(id, error),
                default_goal: None,
            });
        rows.push(summary(view));
    }
    Ok(rows)
}

fn summary(view: SessionOverview) -> SessionSummary {
    let row = view.summary;
    SessionSummary {
        id: SessionId(row.session_id),
        title: row.title.unwrap_or_else(|| "Unavailable session".into()),
        project_root: row.project_root.map(|root| root.display().to_string()),
        status: match row.status {
            CatalogStatus::Running => SessionStatus::Running,
            CatalogStatus::Idle => SessionStatus::Idle,
            CatalogStatus::Closed => SessionStatus::Finished,
            CatalogStatus::Detached => SessionStatus::Detached,
            CatalogStatus::Unavailable => SessionStatus::Unavailable,
        },
        event_count: None,
        first_ts: None,
        goal: view.default_goal,
        name_source: Default::default(),
        persistent: Some(PersistentSessionSummary {
            default_flow: row.default_flow.map(|id| id.0.0),
            flow_count: row.flow_count,
            loaded_flows: row.loaded_flows,
            catalog_sequence: row.catalog.as_ref().map(|cursor| cursor.sequence),
            catalog: row.catalog.as_ref().map(super::events::cursor),
            trailing_bytes: row.trailing_bytes,
            unavailable: row.unavailable,
        }),
    }
}

pub(super) async fn edit(
    service: &super::SessionService,
    request: atman_proto::projects::EditSessionRequest,
) -> Result<serde_json::Value> {
    use atman_proto::projects::{EditSessionResponse, SessionDirectoryChange};
    let id = request.session_id.0;
    let expected = super::events::receipt(request.expected_catalog.clone());
    if let SessionDirectoryChange::Delete = request.change {
        service
            .host
            .close_and_delete_session(
                &service.data_dir,
                atman_runtime::flow_store::SessionRemoval {
                    session_id: id,
                    expected,
                },
            )
            .await?;
        return Ok(serde_json::to_value(EditSessionResponse::Deleted {
            session_id: request.session_id,
            reviewed: request.expected_catalog,
        })?);
    }
    let session = service.session(id)?;
    match request.change {
        SessionDirectoryChange::Rename { title } => {
            session.set_title(expected, title).await?;
        }
        SessionDirectoryChange::Move { project_root } => {
            let project = if let Some(root) = project_root {
                let snapshot = session.snapshot().await?;
                let data = service.data_dir.clone();
                Some(
                    tokio::task::spawn_blocking(move || {
                        atman_runtime::storage::ProjectContext::for_session_move(
                            &snapshot.catalog.descriptor.configuration,
                            std::path::Path::new(&root),
                            &data,
                        )
                    })
                    .await??,
                )
            } else {
                None
            };
            session.set_project(expected, project).await?;
        }
        SessionDirectoryChange::SetDefaultFlow { instance_id } => {
            session
                .select_default(expected, atman_rt::FlowInstanceId(instance_id.into()))
                .await?;
        }
        SessionDirectoryChange::SetFlowArchived {
            instance_id,
            archived,
        } => {
            session
                .set_flow_archived(
                    expected,
                    atman_rt::FlowInstanceId(instance_id.into()),
                    archived,
                )
                .await?;
        }
        SessionDirectoryChange::Delete => unreachable!(),
    }
    Ok(serde_json::json!({"kind": "updated", "view": super::describe_session(&session).await?}))
}

pub(super) async fn auto_name(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: atman_proto::projects::NameSessionRequest,
) -> Result<Value> {
    let _host = service.host.retain_host_operation()?;
    let id = request.flow.session_id.0;
    let session = service.session(id)?;
    let _owner = session.retain_operation().await?;
    // One title can be published for this Session. Do not start another provider call for a concurrent click.
    struct Naming<'a>(&'a SessionService, Uuid);
    impl Drop for Naming<'_> {
        fn drop(&mut self) {
            self.0.naming_sessions.lock().unwrap().remove(&self.1);
        }
    }
    anyhow::ensure!(
        service.naming_sessions.lock().unwrap().insert(id),
        "A name is already being generated for this Session."
    );
    let _naming = Naming(service, id);
    let snapshot = session.snapshot().await?;
    let expected = super::events::receipt(request.expected_catalog);
    anyhow::ensure!(
        snapshot.cursor == expected,
        "Session catalog changed. Reload the Session."
    );
    let instance = core_address(request.flow).instance_id;
    anyhow::ensure!(
        !snapshot.catalog.archived_flows.contains(&instance)
            && snapshot.catalog.flows.iter().any(|row| row.id == instance),
        "The source Flow is unavailable"
    );

    let worker = session.open_flow(instance).await?;
    let project = worker.project().await?;
    let executor = service
        .executor(
            state,
            &snapshot.catalog.descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await
        .map_err(|_| anyhow::anyhow!("The naming provider is unavailable"))?;
    let context = worker.context();
    let (goal, messages) = (context.goal(), context.messages_full());
    let naming: futures::future::BoxFuture<'static, Result<String>> = Box::pin(async move {
        atman_runtime::session_naming::suggest_catalog_title(&executor, goal.as_deref(), &messages)
            .await
    });
    let title = atman_runtime::operator_work::background(naming).await
    .map_err(|_| {
        anyhow::anyhow!(
            "Session naming failed. Check the cheap model configuration and provider availability."
        )
    })?;
    session.set_title(expected, Some(title)).await?;
    Ok(serde_json::json!({"kind":"updated","view":super::describe_session(&session).await?}))
}

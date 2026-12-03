use atman_proto::activity::*;
use atman_rt::{InstanceActivity, InstanceState, TurnPhase, WaitReason};
use atman_runtime::{
    event::AtmanUuid,
    flow_runtime::catalog::{
        FlowCatalogCursor, FlowCatalogEntry, OverviewExecution, SessionCatalog,
    },
};

use super::{address, history_search::bounded};

pub(crate) async fn host_activity(
    state: &crate::DaemonState,
    request: HostActivityRequest,
) -> anyhow::Result<HostActivityPage> {
    read_activity(&super::overview::catalog(state), request, |worker| {
        let registries = state
            .session_service
            .get()
            .map(|service| {
                super::interactions::registries(state, service, worker.context().forms())
            })
            .unwrap_or_default();
        worker.awaits_user(registries.into_iter().skip(1))
    })
    .await
}

pub async fn read_host_activity(
    catalog: &SessionCatalog,
    request: HostActivityRequest,
) -> anyhow::Result<HostActivityPage> {
    read_activity(catalog, request, |worker| {
        worker.awaits_user(std::iter::empty())
    })
    .await
}

async fn read_activity(
    catalog: &SessionCatalog,
    request: HostActivityRequest,
    awaits_user: impl Fn(&atman_runtime::flow_runtime::FlowWorker) -> bool + Sync,
) -> anyhow::Result<HostActivityPage> {
    let cursor = request.after.as_ref().map(|position| FlowCatalogCursor {
        session_id: position.session,
        before: position
            .before
            .map(|flow| atman_rt::FlowInstanceId(flow.into())),
    });
    let page = catalog.activity_page(cursor, 32, awaits_user).await?;
    let mut result = HostActivityPage {
        after: request.after,
        entries: Vec::new(),
        next: page.next.map(|cursor| ActivityPosition {
            session: cursor.session_id,
            before: cursor.before.map(|flow| flow.0.0),
        }),
        warnings: Vec::new(),
    };
    for entry in page.entries {
        match entry {
            FlowCatalogEntry::SessionUnavailable { session_id, error } => {
                result
                    .warnings
                    .push(bounded(format!("Session {session_id}: {error}"), 512));
            }
            FlowCatalogEntry::Flow {
                owner,
                session_title,
                snapshot,
            } => {
                let (title, state, error) = match snapshot {
                    Ok(snapshot) if snapshot.archived => continue,
                    Ok(snapshot) => {
                        let (state, error) = match snapshot.execution {
                            OverviewExecution::Loaded { .. } if snapshot.awaits_user => {
                                (ActivityState::Waiting, None)
                            }
                            OverviewExecution::Loaded { state } => (activity(state.state()), None),
                            OverviewExecution::Detached
                                if matches!(
                                    snapshot.recorded_state.state(),
                                    InstanceState::Closed
                                ) =>
                            {
                                (ActivityState::Closed, None)
                            }
                            OverviewExecution::Detached => (ActivityState::Detached, None),
                            OverviewExecution::Unavailable { reason } => {
                                (ActivityState::Unavailable, Some(reason))
                            }
                        };
                        (snapshot.title, state, error)
                    }
                    Err(error) => (
                        owner.instance_id.to_string(),
                        ActivityState::Unavailable,
                        Some(error),
                    ),
                };
                result.entries.push(ActivityEntry {
                    flow: address(&owner),
                    title: bounded(title, 256),
                    session_title: session_title.map(|title| bounded(title, 256)),
                    state,
                    error: error.map(|error| bounded(error, 512)),
                });
            }
        }
    }
    Ok(result)
}

fn activity(state: &InstanceState<AtmanUuid>) -> ActivityState {
    match state {
        InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle) => {
            ActivityState::Idle
        }
        InstanceState::Open(InstanceActivity::Active(turn))
            if turn.phase == TurnPhase::Waiting(WaitReason::Reply) =>
        {
            ActivityState::Waiting
        }
        InstanceState::Open(InstanceActivity::Active(_)) => ActivityState::Running,
        InstanceState::Open(InstanceActivity::Interrupted { .. }) => ActivityState::Interrupted,
        InstanceState::Closing { .. } => ActivityState::Closing,
        InstanceState::Closed => ActivityState::Closed,
    }
}

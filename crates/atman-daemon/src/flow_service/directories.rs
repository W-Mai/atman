use anyhow::{Result, ensure};
use atman_proto::directories::*;
use atman_runtime::{
    flow_runtime::{
        FlowWorker,
        catalog::{FlowCatalogCursor, FlowCatalogEntry, SessionCatalog},
        host::RuntimeHost,
        peer::PeerTarget,
    },
    flow_store::{
        FlowRef,
        access::AccessTarget,
        process_watch::{ProcessSource, ProcessWatch, ProcessWatchStatus},
        relation::{FlowRelation, RelationKind},
        subscription::{
            FlowEventFilter, FlowSubscription, SubscriptionPurpose, SubscriptionStatus,
        },
        watch_edit::WatchDefinition,
        watch_view::{WatchRecord, WatchRegistration},
    },
};
use serde_json::Value;

use super::{address, core_address, overview, wire};
use crate::DaemonState;

const SCAN_LIMIT: usize = 8;
const WATCHER_LIMIT: usize = 24;

pub(super) async fn links(state: &DaemonState, request: ReadLinks) -> Result<Value> {
    let mut response = LinksPage {
        flow: request.flow,
        global: request.global,
        next: None,
        inspected: 1,
        total_sessions: 1,
        links: Vec::new(),
        failures: Vec::new(),
    };
    if request.global {
        let page = host_links(
            state,
            ReadHostLinks {
                before: request.before,
            },
        )
        .await?;
        response.next = page.next;
        response.inspected = page.inspected;
        response.total_sessions = page.total_sessions;
        response.links = page.links;
        response.failures = page.failures;
    } else {
        ensure!(
            request.before.is_none(),
            "Session Links has no catalog continuation"
        );
        response.links = overview::catalog(state)
            .relations(response.flow.session_id.0)
            .await?
            .into_iter()
            .map(link)
            .collect();
    }
    Ok(serde_json::to_value(response)?)
}

pub(crate) async fn host_links(
    state: &DaemonState,
    request: ReadHostLinks,
) -> Result<HostLinksPage> {
    ensure!(
        request.before.is_none_or(|cursor| !cursor.is_nil()),
        "Invalid link directory cursor"
    );
    let page = overview::catalog(state)
        .relation_page(request.before, SCAN_LIMIT, |_| Ok(true))
        .await?;
    let mut response = HostLinksPage {
        next: page.next,
        inspected: page.sessions.len(),
        total_sessions: page.total,
        links: Vec::new(),
        failures: Vec::new(),
    };
    for entry in page.sessions {
        match entry.relations {
            Ok(links) => response.links.extend(links.into_iter().map(link)),
            Err(error) => response
                .failures
                .push(format!("{}: {error}", entry.session_id)),
        }
    }
    Ok(response)
}

fn link(relation: FlowRelation) -> FlowLink {
    FlowLink {
        id: relation.id,
        source: address(&relation.source),
        target: match relation.target {
            AccessTarget::Flow(flow) => LinkTarget::Flow(address(&flow)),
            AccessTarget::Session(id) => LinkTarget::Session(id),
            AccessTarget::AllSessions => LinkTarget::AllSessions,
            AccessTarget::RemoteHost(host) => LinkTarget::RemoteHost(host),
        },
        kind: match relation.kind {
            RelationKind::Created => LinkKind::Created,
            RelationKind::Read => LinkKind::Read,
            RelationKind::Watch => LinkKind::Watch,
            RelationKind::Interject => LinkKind::Interject,
        },
        active: relation.active,
    }
}

pub(super) async fn watch_directory(
    state: &DaemonState,
    request: ReadWatchDirectory,
) -> Result<Value> {
    let page = read_host_watch_directory(&overview::catalog(state), request.after).await?;
    Ok(serde_json::to_value(WatchDirectoryPage {
        flow: request.flow,
        next: page.next,
        inspected: page.inspected,
        total_sessions: page.total_sessions,
        owners: page.owners,
        failures: page.failures,
    })?)
}

pub(crate) async fn host_watch_directory(
    state: &DaemonState,
    request: ReadHostWatchDirectory,
) -> Result<HostWatchDirectoryPage> {
    read_host_watch_directory(&overview::catalog(state), request.after).await
}

pub async fn read_host_watch_directory(
    catalog: &SessionCatalog,
    after: Option<WatchDirectoryPosition>,
) -> Result<HostWatchDirectoryPage> {
    let page = catalog
        .watch_page(
            after.map(|cursor| FlowCatalogCursor {
                session_id: cursor.session_id,
                before: cursor.before.map(|id| atman_rt::FlowInstanceId(id.into())),
            }),
            SCAN_LIMIT,
            |_| Ok(true),
            |_| Ok(()),
        )
        .await?;
    let mut response = HostWatchDirectoryPage {
        next: page.next.map(|cursor| WatchDirectoryPosition {
            session_id: cursor.session_id,
            before: cursor.before.map(|id| id.0.0),
        }),
        inspected: page.inspected,
        total_sessions: page.total_sessions,
        owners: Vec::new(),
        failures: Vec::new(),
    };
    for entry in page.entries {
        match entry {
            FlowCatalogEntry::Flow {
                owner,
                snapshot: Ok(snapshot),
                ..
            } => {
                let total = snapshot.records.len() + snapshot.remote_mesh.len();
                if total > 0 {
                    let active_local = snapshot
                        .records
                        .iter()
                        .filter(|row| watcher_status(&row.registration) == WatcherStatus::Active)
                        .count();
                    let active_mesh = snapshot
                        .remote_mesh
                        .iter()
                        .filter(|mesh| mesh.status.is_active())
                        .count();
                    response.owners.push(WatcherDirectoryOwner {
                        owner: address(&owner),
                        title: snapshot.title,
                        total,
                        active: active_local + active_mesh,
                    });
                }
            }
            FlowCatalogEntry::Flow {
                owner,
                snapshot: Err(error),
                ..
            } => {
                response
                    .failures
                    .push(format!("{}: {error}", owner.instance_id));
            }
            FlowCatalogEntry::SessionUnavailable { session_id, error } => {
                response.failures.push(format!("{session_id}: {error}"));
            }
        }
    }
    Ok(response)
}

pub(super) async fn watchers(state: &DaemonState, request: ReadFlowWatchers) -> Result<Value> {
    let flow = core_address(request.flow.clone());
    let inspection = overview::catalog(state)
        .inspect_flow(&flow, |_| Ok(()))
        .await?;
    let mut page: Vec<_> = inspection
        .watchers
        .into_iter()
        .rev()
        .filter(|row| {
            request
                .before
                .is_none_or(|before| row.registration.id() < before)
        })
        .take(WATCHER_LIMIT + 1)
        .collect();
    let local_has_more = page.len() > WATCHER_LIMIT;
    if local_has_more {
        page.pop();
    }
    let flow_session_uuid = flow.session_id.0;
    let flow_instance_uuid = flow.instance_id.0.0;
    let processes = match state
        .session_service
        .get()
        .and_then(|service| service.host.session(flow_session_uuid).ok())
    {
        Some(session) => session
            .process_watch_sources(flow.instance_id)
            .await?
            .into_iter()
            .map(|choice| WatcherProcessChoice {
                source: process_view(choice.source),
                label: choice.label,
            })
            .collect(),
        None => Vec::new(),
    };
    let mut records: Vec<WatcherRow> = page.into_iter().map(watcher).collect();
    let session_dir = state
        .data_dir()
        .join("runtime-v1")
        .join("sessions")
        .join(flow_session_uuid.to_string());
    let mesh_records = tokio::task::spawn_blocking(move || {
        atman_runtime::remote_host::list_remote_mesh_watchers(
            &session_dir,
            flow_instance_uuid,
            false,
        )
    })
    .await
    .unwrap_or_default();
    for mesh in mesh_records {
        if request.before.is_some_and(|before| mesh.watch_id >= before) {
            continue;
        }
        records.push(mesh_watcher_row(mesh));
    }
    records.sort_by_key(|a| std::cmp::Reverse(a.definition.id));
    let merged_has_more = records.len() > WATCHER_LIMIT;
    if merged_has_more {
        records.truncate(WATCHER_LIMIT);
    }
    let next = if local_has_more || merged_has_more {
        records.last().map(|row| row.definition.id)
    } else {
        None
    };
    Ok(serde_json::to_value(FlowWatchersPage {
        flow: request.flow,
        next,
        title: inspection.descriptor.content.title().into(),
        records,
        processes,
    })?)
}

fn mesh_watcher_row(mesh: atman_runtime::remote_host::PersistedMeshWatcher) -> WatcherRow {
    use atman_runtime::remote_host::{MeshFlowWatchEvent, MeshWatchTarget, MeshWatcherStatus};

    let status = match mesh.status {
        MeshWatcherStatus::Active => WatcherStatus::Active,
        MeshWatcherStatus::Matched => WatcherStatus::Matched,
        MeshWatcherStatus::Cancelled => WatcherStatus::Cancelled,
        MeshWatcherStatus::Expired => WatcherStatus::Expired,
        MeshWatcherStatus::Exited => WatcherStatus::Exited,
        MeshWatcherStatus::SourceClosed => WatcherStatus::SourceClosed,
    };
    let pending = mesh.pending_coalesced_count();
    let host = mesh.entry.alias.clone();
    let handle = mesh.display_handle();
    let target_display = format!("@{handle}");
    let (target_kind, event_label, source) = match &mesh.target {
        MeshWatchTarget::Flow {
            instance_id, event, ..
        } => {
            let event_name = match event {
                MeshFlowWatchEvent::FinalAnswer => "final_answer",
                MeshFlowWatchEvent::TurnCompleted { .. } => "turn_completed",
                MeshFlowWatchEvent::InstanceClosed => "instance_closed",
            };
            let pattern = mesh
                .pattern
                .clone()
                .unwrap_or_else(|| event_name.to_owned());
            (
                "flow".to_owned(),
                Some(event_name.to_owned()),
                WatcherSource::Process {
                    source: WatcherProcess {
                        kind: WatcherProcessKind::Bash,
                        handle,
                        incarnation: *instance_id,
                    },
                    pattern,
                },
            )
        }
        MeshWatchTarget::Terminal { task_id, .. } => (
            "terminal".to_owned(),
            None,
            WatcherSource::Process {
                source: WatcherProcess {
                    kind: WatcherProcessKind::Terminal,
                    handle,
                    incarnation: *task_id,
                },
                pattern: mesh
                    .pattern
                    .clone()
                    .unwrap_or_else(|| "Terminal exit".into()),
            },
        ),
    };
    let registered_at = chrono::DateTime::from_timestamp_millis(mesh.registered_at_unix_ms as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    let expires_at = mesh
        .expires_at_unix_ms
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
        .map(|dt| dt.to_rfc3339());
    let last_matched_at = mesh
        .last_matched_at_unix_ms
        .or(mesh.last_fired_unix_ms)
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
        .map(|dt| dt.to_rfc3339());
    let last_event = if let Some(err) = &mesh.last_error {
        Some(format!("error: {err}"))
    } else if let Some(ts) = &last_matched_at {
        Some(format!("matched ({ts})"))
    } else {
        match mesh.status {
            MeshWatcherStatus::Active => None,
            MeshWatcherStatus::Matched => Some("matched".into()),
            MeshWatcherStatus::Cancelled => Some("cancelled".into()),
            MeshWatcherStatus::Expired => Some("expired".into()),
            MeshWatcherStatus::Exited => Some("exited".into()),
            MeshWatcherStatus::SourceClosed => Some("source_closed".into()),
        }
    };

    WatcherRow {
        definition: WatcherDefinition {
            id: mesh.watch_id,
            source,
            once: mesh.once,
            expires_at,
        },
        status,
        registered_at,
        matched: mesh.matched_total as usize,
        pending,
        input_committed: mesh.fires_count as usize,
        cancelled: usize::from(mesh.status == MeshWatcherStatus::Cancelled),
        last_event,
        remote_mesh: Some(RemoteMeshWatcherMeta {
            host,
            target_kind,
            target: target_display,
            event: event_label,
            cooldown_ms: mesh.cooldown_ms,
            max_fires: mesh.max_fires,
            fires_count: mesh.fires_count,
            last_matched_at,
            last_error: mesh.last_error,
        }),
    }
}

fn watcher_status(registration: &WatchRegistration) -> WatcherStatus {
    match registration {
        WatchRegistration::Flow(record) => match record.status {
            SubscriptionStatus::Active => WatcherStatus::Active,
            SubscriptionStatus::Matched => WatcherStatus::Matched,
            SubscriptionStatus::Cancelled => WatcherStatus::Cancelled,
            SubscriptionStatus::Expired => WatcherStatus::Expired,
            SubscriptionStatus::SourceClosed => WatcherStatus::SourceClosed,
        },
        WatchRegistration::Process(record) => match record.status {
            ProcessWatchStatus::Active => WatcherStatus::Active,
            ProcessWatchStatus::Matched => WatcherStatus::Matched,
            ProcessWatchStatus::Cancelled => WatcherStatus::Cancelled,
            ProcessWatchStatus::Expired => WatcherStatus::Expired,
            ProcessWatchStatus::Exited => WatcherStatus::Exited,
            ProcessWatchStatus::SourceLost => WatcherStatus::SourceLost,
            ProcessWatchStatus::HistoryGap => WatcherStatus::HistoryGap,
        },
    }
}

fn watcher(row: WatchRecord) -> WatcherRow {
    let id = row.registration.id();
    let status = watcher_status(&row.registration);
    let (source, once, registered_at, expires_at) = match row.registration {
        WatchRegistration::Flow(record) => {
            let subscription = record.subscription;
            (
                WatcherSource::Flow {
                    source: address(&subscription.source),
                    filter: filter_view(subscription.filter),
                },
                subscription.once,
                record.registered_at,
                subscription.expires_at,
            )
        }
        WatchRegistration::Process(record) => (
            WatcherSource::Process {
                source: process_view(record.watch.source),
                pattern: record.watch.pattern,
            },
            record.watch.once,
            record.registered_at,
            record.watch.expires_at,
        ),
    };
    WatcherRow {
        definition: WatcherDefinition {
            id,
            source,
            once,
            expires_at: expires_at.map(|at| at.to_rfc3339()),
        },
        status,
        registered_at: registered_at.to_rfc3339(),
        matched: row.progress.matched,
        pending: row.progress.pending,
        input_committed: row.progress.input_committed,
        cancelled: row.progress.cancelled,
        last_event: row.progress.last_delivery.map(|delivery| delivery.event),
        remote_mesh: None,
    }
}

fn filter_view(filter: FlowEventFilter) -> WatchEventRule {
    match filter {
        FlowEventFilter::FinalAnswers => WatchEventRule::FinalAnswers,
        FlowEventFilter::AnswerContains(text) => WatchEventRule::AnswerContains { text },
        FlowEventFilter::AnswersExceptTurn(turn) => {
            WatchEventRule::AnswersExceptTurn { turn: turn.0.0 }
        }
        FlowEventFilter::TurnCompleted { turn } => WatchEventRule::TurnCompleted {
            turn: turn.map(|turn| turn.0.0),
        },
        FlowEventFilter::InstanceClosed => WatchEventRule::InstanceClosed,
    }
}

fn process_view(source: ProcessSource) -> WatcherProcess {
    match source {
        ProcessSource::Bash {
            handle,
            incarnation,
        } => WatcherProcess {
            kind: WatcherProcessKind::Bash,
            handle,
            incarnation,
        },
        ProcessSource::Terminal {
            handle,
            incarnation,
        } => WatcherProcess {
            kind: WatcherProcessKind::Terminal,
            handle,
            incarnation,
        },
    }
}

fn definition(watch: WatcherDefinition) -> Result<WatchDefinition> {
    let WatcherDefinition {
        id,
        source,
        once,
        expires_at,
    } = watch;
    ensure!(!id.is_nil(), "watcher identity must not be nil");
    let expires_at = expires_at.map(|at| at.parse()).transpose()?;
    Ok(match source {
        WatcherSource::Flow { source, filter } => {
            ensure!(
                !source.session_id.0.is_nil() && !source.instance_id.is_nil(),
                "watcher source identity must not be nil"
            );
            let filter = match filter {
                WatchEventRule::FinalAnswers => FlowEventFilter::FinalAnswers,
                WatchEventRule::AnswerContains { text } => FlowEventFilter::AnswerContains(text),
                WatchEventRule::AnswersExceptTurn { turn } => {
                    FlowEventFilter::AnswersExceptTurn(atman_rt::TurnId(turn.into()))
                }
                WatchEventRule::TurnCompleted { turn } => FlowEventFilter::TurnCompleted {
                    turn: turn.map(|id| atman_rt::TurnId(id.into())),
                },
                WatchEventRule::InstanceClosed => FlowEventFilter::InstanceClosed,
            };
            WatchDefinition::Flow(FlowSubscription {
                id,
                source: core_address(source),
                filter,
                once,
                expires_at,
                purpose: SubscriptionPurpose::Watcher,
                reply: None,
            })
        }
        WatcherSource::Process { source, pattern } => {
            let WatcherProcess {
                kind,
                handle,
                incarnation,
            } = source;
            ensure!(
                !incarnation.is_nil() && !handle.is_empty(),
                "watcher process identity is incomplete"
            );
            let source = match kind {
                WatcherProcessKind::Bash => ProcessSource::Bash {
                    handle,
                    incarnation,
                },
                WatcherProcessKind::Terminal => ProcessSource::Terminal {
                    handle,
                    incarnation,
                },
            };
            WatchDefinition::Process(ProcessWatch {
                id,
                source,
                pattern,
                once,
                expires_at,
            })
        }
    })
}

async fn prepare_publisher(
    state: &DaemonState,
    host: &RuntimeHost,
    worker: &FlowWorker,
    subscription: &FlowSubscription,
) -> Result<()> {
    let session = subscription.source.session_id.0;
    if host.session(session).is_ok()
        || worker
            .flow_subscriptions()
            .await?
            .iter()
            .any(|record| record.subscription.id == subscription.id)
    {
        return Ok(());
    }
    if let Some(port) = host.peer_port() {
        match port.locate(PeerTarget::Session(session)).await {
            Ok(_) => return Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotConnected
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    host.open_session(state.data_dir(), session).await?;
    Ok(())
}

async fn ensure_operator_watch_grant(
    host: &RuntimeHost,
    owner: &FlowRef,
    source: &FlowRef,
) -> Result<()> {
    use atman_runtime::flow_store::access::{AccessTarget, FlowAction, FlowGrant};
    if owner.session_id == source.session_id {
        return Ok(());
    }
    let session = host.session(owner.session_id.0)?;
    if host.allows_durable_scope(
        &session,
        owner,
        &AccessTarget::Flow(source.clone()),
        FlowAction::Watch,
    ) {
        return Ok(());
    }
    let grant = FlowGrant {
        id: uuid::Uuid::now_v7(),
        grantee: owner.clone(),
        target: AccessTarget::Flow(source.clone()),
        actions: [FlowAction::Discover, FlowAction::Watch].into(),
    };
    for attempt in 0..3 {
        let expected = session.snapshot().await?.cursor;
        match session.grant_access(expected, grant.clone()).await {
            Ok(_) => return Ok(()),
            Err(error)
                if attempt < 2
                    && error.kind() == std::io::ErrorKind::InvalidInput
                    && error.to_string().contains("cursor") =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("could not commit cross-session watcher access grant")
}

pub(super) fn exact_owner(
    owner: FlowRef,
) -> impl Fn(&FlowRef) -> std::io::Result<()> + Send + Sync + 'static {
    move |actual| {
        if actual == &owner {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "watcher owner changed",
            ))
        }
    }
}

pub(super) async fn save(state: &DaemonState, request: SaveWatcherRequest) -> Result<Value> {
    let owner = core_address(request.flow.clone());
    let expected = request.expected.map(definition).transpose()?;
    let replacement = definition(request.replacement)?;
    let id = replacement.id();
    ensure!(
        expected.as_ref().is_none_or(|current| current.id() != id),
        "replacement requires a new watcher identity"
    );
    if let Some(current) = &expected {
        let session_dir = state
            .data_dir()
            .join("runtime-v1")
            .join("sessions")
            .join(owner.session_id.0.to_string());
        let is_remote_mesh = atman_runtime::remote_host::list_remote_mesh_watchers_async(
            session_dir,
            owner.instance_id.0.0,
            false,
        )
        .await
        .into_iter()
        .any(|mesh| mesh.watch_id == current.id());
        if is_remote_mesh {
            anyhow::bail!(
                "Remote mesh watchers cannot be edited in place; cancel and re-create instead."
            );
        }
    }
    let host = &super::service(state).host;
    host.open_session(state.data_dir(), owner.session_id.0)
        .await?;
    let worker = host.flow(&owner).await?;
    let authorize = exact_owner(owner.clone());
    if let WatchDefinition::Flow(subscription) = &replacement {
        prepare_publisher(state, host, &worker, subscription).await?;
        ensure_operator_watch_grant(host, &owner, &subscription.source).await?;
    }
    match (expected, replacement) {
        (Some(expected), replacement) => {
            host.replace_watcher(owner, expected, replacement, authorize)
                .await?;
        }
        (None, WatchDefinition::Flow(subscription)) => {
            host.watch_events(owner, subscription, authorize).await?;
        }
        (None, WatchDefinition::Process(watch)) => {
            worker.watch_process_source(watch, authorize).await?;
        }
    }
    Ok(serde_json::to_value(SaveWatcherResponse {
        flow: request.flow,
        id,
    })?)
}

pub(super) async fn cancel(state: &DaemonState, request: CancelWatcherRequest) -> Result<Value> {
    let owner = core_address(request.flow.clone());
    let service = super::service(state);
    // Inspecting the directory never opens an owner. The explicit control uses the canonical worker.
    service
        .host
        .open_session(state.data_dir(), owner.session_id.0)
        .await?;
    let worker = service.host.flow(&owner).await?;
    let session_dir = state
        .data_dir()
        .join("runtime-v1")
        .join("sessions")
        .join(owner.session_id.0.to_string());
    if atman_runtime::remote_host::cancel_remote_mesh_watcher_async(
        session_dir,
        owner.instance_id.0.0,
        request.id,
    )
    .await
    {
        let receipt = worker.subscribe_commits().borrow().clone();
        return Ok(serde_json::to_value(CancelWatcherResponse {
            flow: request.flow,
            id: request.id,
            receipt: wire::cursor(&receipt)?,
        })?);
    }
    let receipt = worker.unwatch(request.id, exact_owner(owner)).await?;
    Ok(serde_json::to_value(CancelWatcherResponse {
        flow: request.flow,
        id: request.id,
        receipt: wire::cursor(&receipt)?,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_proto::directories::{WatchEventRule, WatcherDefinition, WatcherSource};
    use atman_runtime::flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, RuntimeStore, SessionDescriptor,
    };
    use atman_runtime::source_program::RevisionBundle;
    use uuid::Uuid;

    fn entry_descriptor(session_id: Uuid) -> FlowDescriptor {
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
    async fn human_save_watcher_commits_cross_session_watch_grant_and_opens_detached_source() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(dir.path().to_path_buf());
        let root = RuntimeStore::open(dir.path()).unwrap();

        let owner_sess_id = Uuid::now_v7();
        let source_sess_id = Uuid::now_v7();

        let seed = RuntimeHost::default();
        let owner_sess = seed
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: owner_sess_id,
                    title: "Watcher Owner".into(),
                    project: None,
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let source_sess = seed
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: source_sess_id,
                    title: "Detached Publisher".into(),
                    project: None,
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let owner_worker = owner_sess
            .create_flow(entry_descriptor(owner_sess_id))
            .await
            .unwrap();
        let rev = owner_worker.state().await.unwrap().revision();
        owner_worker
            .transition(rev, atman_runtime::flow_store::FlowTransition::Activated)
            .await
            .unwrap();
        let owner_flow = owner_worker.address().clone();
        let source_worker = source_sess
            .create_flow(entry_descriptor(source_sess_id))
            .await
            .unwrap();
        let rev = source_worker.state().await.unwrap().revision();
        source_worker
            .transition(rev, atman_runtime::flow_store::FlowTransition::Activated)
            .await
            .unwrap();
        let source_flow = source_worker.address().clone();
        seed.shutdown().await.unwrap();

        let watcher_id = Uuid::now_v7();
        let saved = save(
            &state,
            SaveWatcherRequest {
                flow: super::super::address(&owner_flow),
                expected: None,
                replacement: WatcherDefinition {
                    id: watcher_id,
                    once: true,
                    expires_at: None,
                    source: WatcherSource::Flow {
                        source: super::super::address(&source_flow),
                        filter: WatchEventRule::InstanceClosed,
                    },
                },
            },
        )
        .await
        .expect("cross-session human watcher should succeed");
        assert_eq!(saved["id"], serde_json::json!(watcher_id));

        let host = &super::super::service(&state).host;
        let owner_handle = host.session(owner_sess_id).unwrap();
        let grants: Vec<_> = owner_handle
            .snapshot()
            .await
            .unwrap()
            .catalog
            .access
            .grants()
            .cloned()
            .collect();
        assert_eq!(grants.len(), 1);
        assert!(
            grants[0]
                .grant
                .actions
                .contains(&atman_runtime::flow_store::access::FlowAction::Watch)
        );
    }
}

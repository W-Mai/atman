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
                if !snapshot.records.is_empty() {
                    response.owners.push(WatcherDirectoryOwner {
                        owner: address(&owner),
                        title: snapshot.title,
                        total: snapshot.records.len(),
                        active: snapshot
                            .records
                            .iter()
                            .filter(|row| {
                                watcher_status(&row.registration) == WatcherStatus::Active
                            })
                            .count(),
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
    let next = if page.len() > WATCHER_LIMIT {
        page.pop();
        page.last().map(|row| row.registration.id())
    } else {
        None
    };
    let processes = match state
        .session_service
        .get()
        .and_then(|service| service.host.session(flow.session_id.0).ok())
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
    Ok(serde_json::to_value(FlowWatchersPage {
        flow: request.flow,
        next,
        title: inspection.descriptor.content.title().into(),
        records: page.into_iter().map(watcher).collect(),
        processes,
    })?)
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
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    host.open_session(state.data_dir(), session).await?;
    Ok(())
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
    let host = &super::service(state).host;
    host.open_session(state.data_dir(), owner.session_id.0)
        .await?;
    let worker = host.flow(&owner).await?;
    let authorize = exact_owner(owner.clone());
    if let WatchDefinition::Flow(subscription) = &replacement {
        prepare_publisher(state, host, &worker, subscription).await?;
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
    let receipt = worker.unwatch(request.id, exact_owner(owner)).await?;
    Ok(serde_json::to_value(CancelWatcherResponse {
        flow: request.flow,
        id: request.id,
        receipt: wire::cursor(&receipt)?,
    })?)
}

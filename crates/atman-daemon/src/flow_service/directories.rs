use anyhow::{Result, ensure};
use atman_proto::directories::*;
use atman_runtime::{
    flow_runtime::catalog::{FlowCatalogCursor, FlowCatalogEntry},
    flow_store::{
        access::AccessTarget,
        process_watch::ProcessWatchStatus,
        relation::{FlowRelation, RelationKind},
        subscription::{FlowEventFilter, SubscriptionStatus},
        watch_view::{WatchRecord, WatchRegistration},
    },
};
use serde_json::Value;

use super::{address, core_address, overview, wire};
use crate::DaemonState;

const SCAN_LIMIT: usize = 8;
const WATCHER_LIMIT: usize = 24;

pub(super) async fn links(state: &DaemonState, request: ReadLinks) -> Result<Value> {
    let catalog = overview::catalog(state);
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
        let page = catalog
            .relation_page(request.before, SCAN_LIMIT, |_| Ok(true))
            .await?;
        response.next = page.next;
        response.inspected = page.sessions.len();
        response.total_sessions = page.total;
        for entry in page.sessions {
            match entry.relations {
                Ok(links) => response.links.extend(links.into_iter().map(link)),
                Err(error) => response
                    .failures
                    .push(format!("{}: {error}", entry.session_id)),
            }
        }
    } else {
        ensure!(
            request.before.is_none(),
            "Session Links has no catalog continuation"
        );
        response.links = catalog
            .relations(response.flow.session_id.0)
            .await?
            .into_iter()
            .map(link)
            .collect();
    }
    Ok(serde_json::to_value(response)?)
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
    let page = overview::catalog(state)
        .watch_page(
            request.after.map(|cursor| FlowCatalogCursor {
                session_id: cursor.session_id,
                before: cursor.before.map(|id| atman_rt::FlowInstanceId(id.into())),
            }),
            SCAN_LIMIT,
            |_| Ok(true),
            |_| Ok(()),
        )
        .await?;
    let mut response = WatchDirectoryPage {
        flow: request.flow,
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
    Ok(serde_json::to_value(response)?)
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
    Ok(serde_json::to_value(FlowWatchersPage {
        flow: request.flow,
        next,
        title: inspection.descriptor.content.title().into(),
        records: page.into_iter().map(watcher).collect(),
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
            let filter = match subscription.filter {
                FlowEventFilter::FinalAnswers => "Final answers".into(),
                FlowEventFilter::AnswerContains(text) => format!("Answer contains {text}"),
                FlowEventFilter::AnswersExceptTurn(turn) => {
                    format!("Answers except turn {}", turn.0)
                }
                FlowEventFilter::TurnCompleted { turn: Some(turn) } => {
                    format!("Turn {} completed", turn.0)
                }
                FlowEventFilter::TurnCompleted { turn: None } => "Turn completed".into(),
                FlowEventFilter::InstanceClosed => "Flow closed".into(),
            };
            (
                WatcherSourceView::Flow {
                    source: address(&subscription.source),
                    filter,
                },
                subscription.once,
                record.registered_at,
                subscription.expires_at,
            )
        }
        WatchRegistration::Process(record) => (
            WatcherSourceView::Process {
                handle: record.watch.source.handle().to_owned(),
                pattern: record.watch.pattern,
            },
            record.watch.once,
            record.registered_at,
            record.watch.expires_at,
        ),
    };
    WatcherRow {
        id,
        status,
        source,
        once,
        registered_at: registered_at.to_rfc3339(),
        expires_at: expires_at.map(|at| at.to_rfc3339()),
        matched: row.progress.matched,
        pending: row.progress.pending,
        input_committed: row.progress.input_committed,
        cancelled: row.progress.cancelled,
        last_event: row.progress.last_delivery.map(|delivery| delivery.event),
    }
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
    let receipt = worker
        .unwatch(request.id, move |actual| {
            if actual == &owner {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "watcher owner changed",
                ))
            }
        })
        .await?;
    Ok(serde_json::to_value(CancelWatcherResponse {
        flow: request.flow,
        id: request.id,
        receipt: wire::cursor(&receipt)?,
    })?)
}

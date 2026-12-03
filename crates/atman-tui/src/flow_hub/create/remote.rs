//! Project the existing watcher form to and from the authenticated wire definitions.

use atman_proto::{
    SessionId,
    directories::{
        WatchEventRule, WatcherDefinition, WatcherProcess, WatcherProcessKind, WatcherSource,
    },
    flows::FlowAddress,
};
use atman_runtime::flow_store::{
    FlowRef,
    process_watch::{ProcessSource, ProcessWatch},
    subscription::{FlowEventFilter, FlowSubscription, SubscriptionPurpose},
};

use super::WatchDefinition;
use crate::flow_hub::watch::process_source;

pub(super) fn definition(value: WatcherDefinition) -> Result<WatchDefinition, String> {
    let WatcherDefinition {
        id,
        source,
        once,
        expires_at,
    } = value;
    let expires_at = expires_at
        .map(|at| at.parse::<chrono::DateTime<chrono::Utc>>())
        .transpose()
        .map_err(|error| format!("Invalid watcher expiry: {error}"))?;
    Ok(match source {
        WatcherSource::Flow { source, filter } => WatchDefinition::Flow(FlowSubscription {
            id,
            source: FlowRef {
                session_id: source.session_id.0.into(),
                instance_id: atman_rt::FlowInstanceId(source.instance_id.into()),
            },
            filter: match filter {
                WatchEventRule::FinalAnswers => FlowEventFilter::FinalAnswers,
                WatchEventRule::AnswerContains { text } => FlowEventFilter::AnswerContains(text),
                WatchEventRule::AnswersExceptTurn { turn } => {
                    FlowEventFilter::AnswersExceptTurn(atman_rt::TurnId(turn.into()))
                }
                WatchEventRule::TurnCompleted { turn } => FlowEventFilter::TurnCompleted {
                    turn: turn.map(|id| atman_rt::TurnId(id.into())),
                },
                WatchEventRule::InstanceClosed => FlowEventFilter::InstanceClosed,
            },
            once,
            expires_at,
            purpose: SubscriptionPurpose::Watcher,
            reply: None,
        }),
        WatcherSource::Process { source, pattern } => WatchDefinition::Process(ProcessWatch {
            id,
            source: process_source(source),
            pattern,
            once,
            expires_at,
        }),
    })
}

pub(super) fn wire_definition(value: &WatchDefinition) -> WatcherDefinition {
    match value {
        WatchDefinition::Flow(watch) => WatcherDefinition {
            id: watch.id,
            once: watch.once,
            expires_at: watch.expires_at.map(|at| at.to_rfc3339()),
            source: WatcherSource::Flow {
                source: FlowAddress {
                    session_id: SessionId(watch.source.session_id.0),
                    instance_id: watch.source.instance_id.0.0,
                },
                filter: match &watch.filter {
                    FlowEventFilter::FinalAnswers => WatchEventRule::FinalAnswers,
                    FlowEventFilter::AnswerContains(text) => {
                        WatchEventRule::AnswerContains { text: text.clone() }
                    }
                    FlowEventFilter::AnswersExceptTurn(turn) => {
                        WatchEventRule::AnswersExceptTurn { turn: turn.0.0 }
                    }
                    FlowEventFilter::TurnCompleted { turn } => WatchEventRule::TurnCompleted {
                        turn: turn.as_ref().map(|id| id.0.0),
                    },
                    FlowEventFilter::InstanceClosed => WatchEventRule::InstanceClosed,
                },
            },
        },
        WatchDefinition::Process(watch) => {
            let (kind, handle, incarnation) = match &watch.source {
                ProcessSource::Bash {
                    handle,
                    incarnation,
                } => (WatcherProcessKind::Bash, handle, incarnation),
                ProcessSource::Terminal {
                    handle,
                    incarnation,
                } => (WatcherProcessKind::Terminal, handle, incarnation),
            };
            WatcherDefinition {
                id: watch.id,
                once: watch.once,
                expires_at: watch.expires_at.map(|at| at.to_rfc3339()),
                source: WatcherSource::Process {
                    source: WatcherProcess {
                        kind,
                        handle: handle.clone(),
                        incarnation: *incarnation,
                    },
                    pattern: watch.pattern.clone(),
                },
            }
        }
    }
}

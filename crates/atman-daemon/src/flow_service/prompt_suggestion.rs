//! Read-only next-turn prompt suggestions for loaded and cold persistent Flows and Quick Ask windows.

use std::sync::Arc;

use atman_proto::composer::{FlowPromptSuggestionRequest, FlowPromptSuggestionResponse};
use atman_rt::{InstanceActivity, InstanceState};
use atman_runtime::{
    flow_runtime::{FlowWorker, host::SessionHandle},
    flow_store::{FlowContent, FlowRef, RuntimeStore, SessionConfiguration},
    memory::goal::GoalStatus,
    prompt_suggestion::{FreshnessKey, generate_for_worker},
};
use serde_json::Value;

use super::{SessionService, execution, interactions, wire};
use crate::DaemonState;

pub(crate) async fn flow(
    state: &Arc<DaemonState>,
    request: FlowPromptSuggestionRequest,
) -> anyhow::Result<Value> {
    flow_for(state, request, false).await
}

pub(crate) async fn flow_for(
    state: &Arc<DaemonState>,
    request: FlowPromptSuggestionRequest,
    forwarded: bool,
) -> anyhow::Result<Value> {
    let suggestion = if state.is_stopping() {
        None
    } else {
        generate_for_flow(state, &request, forwarded).await
    };
    Ok(serde_json::to_value(FlowPromptSuggestionResponse {
        flow: request.flow,
        head: request.head,
        suggestion,
    })?)
}

async fn session_allows_suggestion(session: &SessionHandle, flow_ref: &FlowRef) -> bool {
    let Ok(snapshot) = session.snapshot().await else {
        return false;
    };
    let owner = snapshot.catalog;
    if !matches!(
        owner.descriptor.configuration,
        SessionConfiguration::Atman(_)
    ) || owner.archived_flows.contains(&flow_ref.instance_id)
        || !owner
            .flows
            .iter()
            .any(|row| row.id == flow_ref.instance_id && row.retention.is_none())
    {
        return false;
    }
    let Ok(config) = execution::config(&owner.descriptor) else {
        return false;
    };
    tokio::task::spawn_blocking(move || config.prompt_suggestion_enabled().unwrap_or(true))
        .await
        .ok()
        .unwrap_or(true)
}

async fn generate_for_flow(
    state: &Arc<DaemonState>,
    request: &FlowPromptSuggestionRequest,
    forwarded: bool,
) -> Option<String> {
    let freshness = FreshnessKey::Durable(wire::core_head(request.head.clone()));
    let flow_ref = super::core_address(request.flow.clone());

    if let Some(service) = state.session_service.get()
        && let Some((session, worker)) = interactions::loaded_flow(service, &request.flow)
    {
        return generate_for_loaded(state, service, &session, &worker, freshness).await;
    }

    if forwarded {
        // Forwarded device requests must never inspect disk or lazily initialize `session_service`.
        let service = state.session_service.get()?;
        let _host_operation = service.host.retain_host_operation().ok()?;
        let session = service.host.session(flow_ref.session_id.0).ok()?;
        let _owner = session.retain_operation().await.ok()?;
        if let Some(worker) = session.loaded_flow(&flow_ref.instance_id) {
            return generate_for_loaded(state, service, &session, &worker, freshness).await;
        }
        if !session_allows_suggestion(&session, &flow_ref).await {
            return None;
        }
        let observed = session
            .describe_flow(flow_ref.instance_id.clone())
            .await
            .ok()?;
        if observed.historical
            || !matches!(
                observed.state.state(),
                InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle)
            )
            || observed.pending_inputs > 0
        {
            return None;
        }
        let worker = service.host.flow(&flow_ref).await.ok()?;
        if worker.is_stopped() || worker.is_transient() {
            return None;
        }
        return generate_for_loaded(state, service, &session, &worker, freshness).await;
    }

    // Cold-flow read-only pre-check: inspect committed session + flow facts and config on disk
    // BEFORE creating any SessionService, SessionHandle, or FlowWorker so archived, historical,
    // HostProvided, retained, disabled, closed, busy, or missing flows never acquire execution
    // ownership or touch disk caches.
    let data_dir = state.data_dir().to_path_buf();
    let check_flow = flow_ref.clone();
    let precheck_ok = tokio::task::spawn_blocking(move || -> Option<bool> {
        let session = RuntimeStore::inspect_session(&data_dir, check_flow.session_id.0).ok()?;
        let projection = &session.projection;
        if !matches!(
            projection.descriptor.configuration,
            SessionConfiguration::Atman(_)
        ) || projection.archived_flows.contains(&check_flow.instance_id)
            || !projection
                .flows
                .iter()
                .any(|row| row.id == check_flow.instance_id && row.retention.is_none())
        {
            return Some(false);
        }
        let config = execution::config(&projection.descriptor).ok()?;
        if !config.prompt_suggestion_enabled().unwrap_or(true) {
            return Some(false);
        }
        let inspected = session.inspect_flow(&check_flow.instance_id).ok()?;
        let eligible = !inspected.archived
            && !matches!(inspected.descriptor.content, FlowContent::History(_))
            && matches!(
                inspected.state.state(),
                InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle)
            )
            && inspected.pending_inputs == 0
            && !inspected
                .goal
                .as_ref()
                .is_some_and(|goal| goal.status == GoalStatus::Active)
            && inspected.message_count >= 2;
        Some(eligible)
    })
    .await
    .ok()??;
    if !precheck_ok || state.is_stopping() {
        return None;
    }

    let service = super::service(state);
    let _host_operation = service.host.retain_host_operation().ok()?;
    let session = match service.host.session(flow_ref.session_id.0) {
        Ok(session) => session,
        Err(_) => service.attach(flow_ref.session_id.0, None).await.ok()?,
    };
    let _owner = session.retain_operation().await.ok()?;
    if !session_allows_suggestion(&session, &flow_ref).await {
        return None;
    }
    let worker = service.host.flow(&flow_ref).await.ok()?;
    if worker.is_stopped() || worker.is_transient() {
        return None;
    }
    generate_for_loaded(state, service, &session, &worker, freshness).await
}

pub(super) async fn generate_for_loaded(
    state: &Arc<DaemonState>,
    service: &SessionService,
    session: &SessionHandle,
    worker: &FlowWorker,
    freshness: FreshnessKey,
) -> Option<String> {
    if state.is_stopping() || worker.is_stopped() {
        return None;
    }
    let _host_operation = service.host.retain_host_operation().ok()?;
    let _owner = session.retain_operation().await.ok()?;
    let snapshot = session.snapshot().await.ok()?;
    let descriptor = &snapshot.catalog.descriptor;
    let config = execution::config(descriptor).ok()?;
    let project = worker.project().await.ok()?;
    let executor = service
        .executor(
            state,
            descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await
        .ok()?;
    let registries = interactions::registries(state, service, worker.context().forms());
    generate_for_worker(
        worker,
        &executor,
        &config,
        freshness,
        registries,
        state.shutdown_signal(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_proto::history::HistoryHead;
    use atman_rt::TurnOutcome;
    use atman_runtime::{
        config_hub::ConfigHub,
        flow_authority::EffectiveAuthority,
        flow_store::{
            EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, FlowTransition, RuntimeStore,
            SessionDescriptor,
            inbox::SenderIdentity,
            launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
            publication::MessagePublication,
        },
        message::{Message, MessageOrigin},
        source_program::RevisionBundle,
    };
    use axum::{Json, Router, routing::post};
    use uuid::Uuid;

    fn persist_completed_flow(
        data_dir: &std::path::Path,
        configuration: SessionConfiguration,
        archived: bool,
    ) -> (FlowRef, HistoryHead) {
        let session_id = Uuid::now_v7();
        let instance_id = FlowInstanceId::now();
        let flow_ref = FlowRef {
            session_id: session_id.into(),
            instance_id: instance_id.clone(),
        };
        let root_store = RuntimeStore::open(data_dir).unwrap();
        let mut session = root_store
            .create_session(SessionDescriptor {
                id: session_id,
                title: "Cold Flow".into(),
                project: None,
                configuration,
            })
            .unwrap();
        let mut store = session
            .create_flow(FlowDescriptor {
                address: flow_ref.clone(),
                creation_request: Uuid::now_v7(),
                created_by: None,
                content: EntrySnapshot {
                    name: "main".into(),
                    path: "main.at".into(),
                    bundle: RevisionBundle {
                        entry: "main.at".into(),
                        sources: [("main.at".into(), "flow main() {}".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .unwrap();
        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let run = atman_rt::RunId(Uuid::now_v7().into());
        store
            .activate_entry(
                LaunchInput {
                    name: None,
                    display_label: None,
                    scope: None,
                    workspace: None,
                    initial_goal: None,
                    request: EntryRequest {
                        request_id: store.descriptor().creation_request,
                        sender: SenderIdentity::User(Uuid::now_v7()),
                        recipient: flow_ref.clone(),
                        arguments: Default::default(),
                        invocation: Default::default(),
                        start: EntryStart::Waiting,
                    },
                    inherited_context: vec![],
                    inherited_outputs: vec![],
                    continued_from: None,
                    result_route: None,
                    execution: Some(EntryBinding {
                        user_routes: false,
                        session_start: false,
                        first_turn: turn.clone(),
                        first_run: run.clone(),
                        authority: EffectiveAuthority::root(&Default::default(), true, None),
                    }),
                },
                None,
                |_| Ok(()),
            )
            .unwrap();
        store
            .transition(
                store.state().revision(),
                FlowTransition::TurnStarted { turn, run },
            )
            .unwrap();
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
            store.state().state()
        else {
            panic!("expected active turn");
        };
        let lease = active.lease.clone();
        store
            .publish_message(MessagePublication {
                id: Uuid::now_v7(),
                lease: lease.clone(),
                run: lease.run.clone(),
                context_run: None,
                message: Message::user_text(
                    lease.turn.clone(),
                    "Finished refactoring the handler.",
                ),
                tool_artifacts: Vec::new(),
            })
            .unwrap();
        let mut reply = Message::assistant_text(
            lease.turn.clone(),
            "All changes are in place and compiling cleanly.",
        );
        reply.origin = MessageOrigin::FinalAnswer;
        store
            .publish_message(MessagePublication {
                id: Uuid::now_v7(),
                lease: lease.clone(),
                run: lease.run.clone(),
                context_run: None,
                message: reply,
                tool_artifacts: Vec::new(),
            })
            .unwrap();
        store
            .transition(
                store.state().revision(),
                FlowTransition::TurnFinished {
                    lease,
                    outcome: TurnOutcome::Completed,
                },
            )
            .unwrap();
        if archived {
            store
                .transition(store.state().revision(), FlowTransition::CloseRequested)
                .unwrap();
            store
                .transition(store.state().revision(), FlowTransition::Closed)
                .unwrap();
        }
        let head = store.history_head();
        drop(store);
        if archived {
            let expected = session.cursor().clone();
            session
                .set_flow_archived(&expected, instance_id, true)
                .unwrap();
        }
        (
            flow_ref,
            HistoryHead {
                branch: *head.branch.as_uuid(),
                version: head.version.get(),
            },
        )
    }

    #[tokio::test]
    async fn cold_flow_precheck_and_open_handles_missing_empty_archived_and_open_flows() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(DaemonState::new(dir.path().join("atman")));
        let missing = FlowPromptSuggestionRequest {
            flow: super::super::address(&FlowRef {
                session_id: Uuid::now_v7().into(),
                instance_id: FlowInstanceId::now(),
            }),
            head: HistoryHead {
                branch: Uuid::now_v7(),
                version: 1,
            },
        };
        let reply: FlowPromptSuggestionResponse =
            serde_json::from_value(flow(&state, missing).await.unwrap()).unwrap();
        assert_eq!(reply.suggestion, None);
        assert!(state.session_service.get().is_none());

        // Start a tiny local OpenAI-compatible mock server for the cold-flow generation check.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion",
                    "created": 1700000000,
                    "model": "vendor/cheap-model",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Run cargo test now" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg_dir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("config.toml"),
            format!(
                r#"
[providers.mock]
kind = "openai-compat"
api_key = "test-key"
base_url = "http://{addr}/v1"

[models.cheap_model]
provider = "mock"
model = "vendor/cheap-model"

[alias.cheap]
model = "cheap_model"
"#
            ),
        )
        .unwrap();
        let hub = ConfigHub::from_config_dir(cfg_dir);
        hub.reload().unwrap();

        // 1) Archived cold flow must return None and never initialize SessionService.
        let (archived_flow, archived_head) = persist_completed_flow(
            state.data_dir(),
            SessionConfiguration::Atman(hub.source()),
            true,
        );
        let reply: FlowPromptSuggestionResponse = serde_json::from_value(
            flow(
                &state,
                FlowPromptSuggestionRequest {
                    flow: super::super::address(&archived_flow),
                    head: archived_head,
                },
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(reply.suggestion, None);
        assert!(state.session_service.get().is_none());

        // 1b) HostProvided cold flow must return None before initializing SessionService or attaching.
        let (host_provided_flow, host_provided_head) =
            persist_completed_flow(state.data_dir(), SessionConfiguration::HostProvided, false);
        let reply: FlowPromptSuggestionResponse = serde_json::from_value(
            flow(
                &state,
                FlowPromptSuggestionRequest {
                    flow: super::super::address(&host_provided_flow),
                    head: host_provided_head,
                },
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(reply.suggestion, None);
        assert!(state.session_service.get().is_none());

        // 1c) Disabled prompt_suggestion config must return None before initializing SessionService or attaching.
        let disabled_cfg_dir = dir.path().join("cfg-disabled");
        std::fs::create_dir_all(&disabled_cfg_dir).unwrap();
        std::fs::write(
            disabled_cfg_dir.join("config.toml"),
            "[composer]\nprompt_suggestion = false\n",
        )
        .unwrap();
        let disabled_hub = ConfigHub::from_config_dir(disabled_cfg_dir);
        disabled_hub.reload().unwrap();
        let (disabled_flow, disabled_head) = persist_completed_flow(
            state.data_dir(),
            SessionConfiguration::Atman(disabled_hub.source()),
            false,
        );
        let reply: FlowPromptSuggestionResponse = serde_json::from_value(
            flow(
                &state,
                FlowPromptSuggestionRequest {
                    flow: super::super::address(&disabled_flow),
                    head: disabled_head,
                },
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(reply.suggestion, None);
        assert!(state.session_service.get().is_none());

        // 2) Cold open persistent flow with completed exchange:
        //    - forwarded=true does not inspect disk or initialize SessionService
        //    - forwarded=false attaches and generates a real suggestion without spawning turns
        let (cold_flow, cold_head) = persist_completed_flow(
            state.data_dir(),
            SessionConfiguration::Atman(hub.source()),
            false,
        );
        let forwarded_reply: FlowPromptSuggestionResponse = serde_json::from_value(
            flow_for(
                &state,
                FlowPromptSuggestionRequest {
                    flow: super::super::address(&cold_flow),
                    head: cold_head.clone(),
                },
                true,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(forwarded_reply.suggestion, None);
        assert!(state.session_service.get().is_none());

        let cold_reply: FlowPromptSuggestionResponse = serde_json::from_value(
            flow(
                &state,
                FlowPromptSuggestionRequest {
                    flow: super::super::address(&cold_flow),
                    head: cold_head,
                },
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(cold_reply.suggestion.as_deref(), Some("Run cargo test now"));

        server.abort();
        state.shutdown().await.unwrap();
    }
}

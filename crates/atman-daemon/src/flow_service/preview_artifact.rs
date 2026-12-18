//! Serve pushed `preview.push` artifacts over JSON-RPC without spawning an external HTTP viewer
//! or opening a Flow execution owner.

use std::{path::Path, sync::Arc};

use atman_proto::{JsonRpcError, preview_artifact::*};
use atman_runtime::{
    flow_store::inbox::{DeliveryMode, DeliveryRequest, InboxPayload, SenderIdentity},
    preview_store::{
        PreviewBlockRecord, PreviewInteractionDelivery, PreviewStore, PreviewStoreError,
        PreviewStoreErrorKind, build_preview_interaction_content, check_preview_rate_limit,
        derive_preview_interaction_request_id, extract_block_controls,
        issue_preview_interaction_token, valid_id, validate_preview_interaction,
        verify_preview_interaction_token,
    },
};
use serde_json::Value;

use super::{SessionService, core_address, overview};
use crate::DaemonState;

fn map_store_error(error: PreviewStoreError) -> JsonRpcError {
    match error.kind {
        PreviewStoreErrorKind::Invalid => JsonRpcError::invalid_params(error.message),
        PreviewStoreErrorKind::NotFound
        | PreviewStoreErrorKind::Conflict
        | PreviewStoreErrorKind::Internal => JsonRpcError::application(error.message),
    }
}

fn block_dto(block: PreviewBlockRecord) -> PreviewBlockDto {
    PreviewBlockDto {
        id: block.id,
        created_at: block.created_at,
        kind: block.kind,
        payload: block.payload,
    }
}

pub(crate) fn validate_block(request: &ReadFlowPreviewBlock) -> Result<(), JsonRpcError> {
    valid_id(&request.project_id).map_err(map_store_error)?;
    valid_id(&request.topic_id).map_err(map_store_error)?;
    valid_id(&request.block_id).map_err(map_store_error)?;
    Ok(())
}

pub(crate) fn validate_interact(request: &InteractFlowPreviewBlock) -> Result<(), JsonRpcError> {
    valid_id(&request.project_id).map_err(map_store_error)?;
    valid_id(&request.topic_id).map_err(map_store_error)?;
    valid_id(&request.block_id).map_err(map_store_error)?;
    if request.request_id.is_nil() {
        return Err(JsonRpcError::invalid_params("request_id must not be nil"));
    }
    if request.interaction_token.trim().is_empty() || request.interaction_token.len() > 256 {
        return Err(JsonRpcError::invalid_params("invalid interaction_token"));
    }
    if request.action.trim().is_empty() || request.action.len() > 64 {
        return Err(JsonRpcError::invalid_params("invalid preview action"));
    }
    Ok(())
}

/// Operator read of one preview block linked from a Flow's conversation.
pub(super) async fn read_block(
    state: &DaemonState,
    request: ReadFlowPreviewBlock,
) -> Result<Value, JsonRpcError> {
    validate_block(&request)?;
    let flow = core_address(request.flow.clone());
    overview::catalog(state)
        .inspect_flow(&flow, |_| Ok(()))
        .await
        .map_err(|_| JsonRpcError::application("Flow is unavailable"))?;
    load_block(state, request).await
}

/// Paired-device read of one preview block: verifies the target Flow's committed journal actually
/// emitted a `preview.push` tool result referencing `(project_id, topic_id, block_id)`.
pub(crate) async fn read_block_for_device(
    state: &DaemonState,
    request: ReadFlowPreviewBlock,
) -> Result<Value, JsonRpcError> {
    validate_block(&request)?;
    let flow = core_address(request.flow.clone());
    let referenced = overview::catalog(state)
        .flow_references_preview_block(
            &flow,
            request.project_id.clone(),
            request.topic_id.clone(),
            request.block_id.clone(),
        )
        .await
        .map_err(|_| JsonRpcError::application("Flow is unavailable"))?;
    if !referenced {
        return Err(JsonRpcError::application(
            "Preview block is outside the Flow scope",
        ));
    }
    load_block(state, request).await
}

async fn load_block(
    state: &DaemonState,
    request: ReadFlowPreviewBlock,
) -> Result<Value, JsonRpcError> {
    let data_dir = state.data_dir().to_path_buf();
    let project_id = request.project_id.clone();
    let topic_id = request.topic_id.clone();
    let block_id = request.block_id.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        let store = PreviewStore::from_data_dir(data_dir);
        let project = store.find_project(&project_id)?;
        let Some((topic, block)) = store.read_block(&project_id, &topic_id, &block_id)? else {
            return Err(PreviewStoreError::not_found("Preview block not found"));
        };
        Ok::<_, PreviewStoreError>((project, topic, block))
    })
    .await
    .map_err(|_| JsonRpcError::internal("Preview reader task failed"))?
    .map_err(map_store_error)?;

    let (project, topic, block) = loaded;
    let interaction_token = (!extract_block_controls(&block.payload).is_empty()).then(|| {
        issue_preview_interaction_token(
            state.daemon_generation(),
            request.flow.session_id.0,
            request.flow.instance_id,
            &project.id,
            &topic.id,
            &block.id,
        )
    });
    serde_json::to_value(FlowPreviewBlockResponse {
        flow: request.flow,
        project_id: project.id,
        project_name: project.name,
        topic_id: topic.id,
        topic_title: topic.title,
        block: block_dto(block),
        interaction_token,
    })
    .map_err(|_| JsonRpcError::internal("Preview block could not be encoded"))
}

pub(super) async fn interact_block(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: InteractFlowPreviewBlock,
) -> Result<Value, JsonRpcError> {
    validate_interact(&request)?;
    verify_preview_interaction_token(
        &request.interaction_token,
        state.daemon_generation(),
        request.flow.session_id.0,
        request.flow.instance_id,
        &request.project_id,
        &request.topic_id,
        &request.block_id,
    )
    .map_err(map_store_error)?;

    let flow = core_address(request.flow.clone());
    let referenced = overview::catalog(state)
        .flow_references_preview_block(
            &flow,
            request.project_id.clone(),
            request.topic_id.clone(),
            request.block_id.clone(),
        )
        .await
        .map_err(|_| JsonRpcError::application("Flow is unavailable"))?;
    if !referenced {
        return Err(JsonRpcError::application(
            "Preview block is outside the Flow scope",
        ));
    }

    check_preview_rate_limit(
        request.flow.session_id.0,
        request.flow.instance_id,
        &request.block_id,
    )
    .map_err(map_store_error)?;

    let data_dir = state.data_dir().to_path_buf();
    let project_id = request.project_id.clone();
    let topic_id = request.topic_id.clone();
    let block_id = request.block_id.clone();
    let (topic, block) = tokio::task::spawn_blocking(move || {
        let store = PreviewStore::from_data_dir(data_dir);
        store
            .read_block(&project_id, &topic_id, &block_id)?
            .ok_or_else(|| PreviewStoreError::not_found("Preview block not found"))
    })
    .await
    .map_err(|_| JsonRpcError::internal("Preview reader task failed"))?
    .map_err(map_store_error)?;

    let controls = extract_block_controls(&block.payload);
    let delivery_pref = validate_preview_interaction(&controls, &request.action, &request.payload)
        .map_err(map_store_error)?;

    let delivery_mode = match delivery_pref {
        PreviewInteractionDelivery::NextTurn => DeliveryMode::NextTurn,
        PreviewInteractionDelivery::AtBoundary => DeliveryMode::AtBoundary,
    };

    let _host_op = service
        .host
        .retain_host_operation()
        .map_err(|e| JsonRpcError::application(e.to_string()))?;
    service.ensure_target_waker(state);
    let session = service
        .host
        .open_session(state.data_dir(), flow.session_id.0)
        .await
        .map_err(|e| JsonRpcError::application(e.to_string()))?;
    let _session_op = session
        .retain_operation()
        .await
        .map_err(|e| JsonRpcError::application(e.to_string()))?;
    let worker = service
        .host
        .flow(&flow)
        .await
        .map_err(|e| JsonRpcError::application(e.to_string()))?;

    let delivery_request_id = derive_preview_interaction_request_id(
        flow.session_id.0,
        flow.instance_id.0.0,
        &request.block_id,
        request.request_id,
    );

    let delivery = DeliveryRequest {
        expected_head: None,
        request_id: delivery_request_id,
        sender: SenderIdentity::Host(service.host.generation()),
        recipient: flow.clone(),
        delivery: delivery_mode,
        cause: None,
        correlation: None,
        scope: None,
        payload: InboxPayload::Internal {
            kind: "preview_interaction".into(),
            content: build_preview_interaction_content(
                Some(&request.project_id),
                &request.topic_id,
                &topic.title,
                Some(&request.block_id),
                request.request_id,
                &request.action,
                request.payload,
            ),
        },
    };

    let acceptance = worker
        .accept_input(delivery, |_| Ok(()))
        .await
        .map_err(|e| JsonRpcError::application(e.to_string()))?;

    // Ensure an idle or freshly loaded Flow has a running scheduler so the accepted interaction
    // actually starts a turn instead of sitting stranded in pending_inputs.
    if let Err(err) = service.ensure_flow_scheduled(state, flow).await {
        eprintln!(
            "[atman-daemon] preview interaction accepted for {}/{} but scheduler wakeup failed: {err:#}",
            request.flow.session_id.0, request.flow.instance_id
        );
    }

    serde_json::to_value(FlowPreviewInteractResponse {
        flow: request.flow,
        request_id: request.request_id,
        accepted: true,
        delivery: delivery_pref.as_str().into(),
        message_id: acceptance.message_id,
    })
    .map_err(|_| JsonRpcError::internal("Preview interaction receipt could not be encoded"))
}

pub(crate) async fn interact_block_for_device(
    state: &Arc<DaemonState>,
    request: InteractFlowPreviewBlock,
) -> Result<Value, JsonRpcError> {
    let service = super::service(state);
    service.ensure_target_waker(state);
    interact_block(state, service, request).await
}

/// Operator-only query listing all preview topics stored for a project directory.
pub(crate) async fn list_project_topics(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<ProjectPreviewsResponse, JsonRpcError> {
    super::authorize_operator(principal)?;
    let request: ListProjectPreviews =
        serde_json::from_value(params).map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
    if request.project_root.is_empty()
        || request.project_root.len() > 4096
        || !Path::new(&request.project_root).is_absolute()
    {
        return Err(JsonRpcError::invalid_params(
            "project_root must be an absolute path",
        ));
    }
    let data_dir = state.data_dir().to_path_buf();
    let root = request.project_root;
    tokio::task::spawn_blocking(move || {
        let store = PreviewStore::from_data_dir(data_dir);
        let Some(project) = store.find_project_by_root(Path::new(&root))? else {
            return Ok::<_, PreviewStoreError>(ProjectPreviewsResponse {
                project_id: None,
                project_name: None,
                topics: Vec::new(),
            });
        };
        let topics = store
            .list_topics(&project.id)?
            .into_iter()
            .map(|topic| PreviewTopicSummaryDto {
                id: topic.id,
                title: topic.title,
                updated_at: topic.updated_at,
                block_count: topic.block_count,
            })
            .collect();
        Ok(ProjectPreviewsResponse {
            project_id: Some(project.id),
            project_name: Some(project.name),
            topics,
        })
    })
    .await
    .map_err(|_| JsonRpcError::internal("Preview reader task failed"))?
    .map_err(map_store_error)
}

/// Operator-only query reading all blocks of a single preview topic.
pub(crate) async fn read_project_topic(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<ProjectPreviewTopicResponse, JsonRpcError> {
    super::authorize_operator(principal)?;
    let request: ReadProjectPreviewTopic =
        serde_json::from_value(params).map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
    valid_id(&request.project_id).map_err(map_store_error)?;
    valid_id(&request.topic_id).map_err(map_store_error)?;
    let data_dir = state.data_dir().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = PreviewStore::from_data_dir(data_dir);
        let project = store.find_project(&request.project_id)?;
        let Some(topic) = store.read_topic(&request.project_id, &request.topic_id)? else {
            return Err(PreviewStoreError::not_found("Preview topic not found"));
        };
        Ok::<_, PreviewStoreError>(ProjectPreviewTopicResponse {
            project_id: project.id,
            project_name: project.name,
            id: topic.id,
            title: topic.title,
            created_at: topic.created_at,
            updated_at: topic.updated_at,
            blocks: topic.blocks.into_iter().map(block_dto).collect(),
        })
    })
    .await
    .map_err(|_| JsonRpcError::internal("Preview reader task failed"))?
    .map_err(map_store_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_proto::flows::FlowAddress;
    use atman_rt::FlowInstanceId;
    use atman_runtime::{
        config_hub::ConfigHub,
        flow_authority::EffectiveAuthority,
        flow_store::{
            EntrySnapshot, FlowDescriptor, FlowRef, FlowTransition, RuntimeStore,
            SessionConfiguration, SessionDescriptor,
            inbox::SenderIdentity,
            launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
            publication::MessagePublication,
        },
        message::{Message, MessagePart, MessageRole},
        source_program::RevisionBundle,
    };
    use serde_json::json;
    use uuid::Uuid;

    fn write_sample_flow(data_dir: &Path, tool_payload: Option<String>) -> FlowAddress {
        let cfg_dir = data_dir.join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let hub = ConfigHub::from_config_dir(cfg_dir);
        let store = RuntimeStore::open(data_dir).unwrap();
        let session_id = Uuid::now_v7();
        let instance_id = FlowInstanceId::now();
        let mut session = store
            .create_session(SessionDescriptor {
                id: session_id,
                title: "preview-test".into(),
                configuration: SessionConfiguration::Atman(hub.source()),
                project: None,
            })
            .unwrap();
        let flow_ref = FlowRef {
            session_id: session_id.into(),
            instance_id: instance_id.clone(),
        };
        let mut flow = session
            .create_flow(FlowDescriptor {
                address: flow_ref.clone(),
                creation_request: Uuid::now_v7(),
                created_by: None,
                content: EntrySnapshot {
                    name: "agent".into(),
                    path: "agent.at".into(),
                    bundle: RevisionBundle {
                        entry: "agent.at".into(),
                        sources: [("agent.at".into(), "flow agent() { }".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .unwrap();
        if let Some(content) = tool_payload {
            let turn = atman_rt::TurnId(Uuid::now_v7().into());
            let run = atman_rt::RunId(Uuid::now_v7().into());
            flow.activate_entry(
                LaunchInput {
                    name: None,
                    display_label: None,
                    scope: None,
                    workspace: None,
                    initial_goal: None,
                    request: EntryRequest {
                        request_id: flow.descriptor().creation_request,
                        sender: SenderIdentity::User(Uuid::now_v7()),
                        recipient: flow_ref,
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
            flow.transition(
                flow.state().revision(),
                FlowTransition::TurnStarted { turn, run },
            )
            .unwrap();
            let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
                flow.state().state()
            else {
                panic!("expected active turn");
            };
            let lease = active.lease.clone();
            flow.publish_message(MessagePublication {
                id: Uuid::now_v7(),
                lease: lease.clone(),
                run: lease.run.clone(),
                context_run: None,
                message: Message {
                    role: MessageRole::Tool,
                    parts: vec![MessagePart::ToolResult {
                        tool_use_id: "call_preview".into(),
                        content,
                        is_error: false,
                    }],
                    ..Message::user_text(lease.turn.clone(), "")
                },
                tool_artifacts: Vec::new(),
            })
            .unwrap();
        }
        FlowAddress {
            session_id: atman_proto::SessionId(session_id),
            instance_id: instance_id.0.0,
        }
    }

    #[tokio::test]
    async fn paired_device_can_only_read_preview_blocks_referenced_by_its_flow_journal() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = dir.path().join("demo-repo");
        std::fs::create_dir_all(&project_dir).unwrap();

        let store = PreviewStore::from_data_dir(dir.path());
        let project = store.register_project(&project_dir, Some("demo")).unwrap();
        store
            .register_topic(&project.id, "arch-notes", "Architecture Notes")
            .unwrap();
        let (allowed_block, _) = store
            .push_block(
                &project.id,
                "arch-notes",
                json!({ "kind": "markdown", "content": "# Hello $E=mc^2$" }),
            )
            .unwrap();
        let (unreferenced_block, _) = store
            .push_block(
                &project.id,
                "arch-notes",
                json!({ "kind": "markdown", "content": "# Secret Other Topic" }),
            )
            .unwrap();

        let flow = write_sample_flow(
            dir.path(),
            Some(
                json!({
                    "status": "ok",
                    "project_id": project.id,
                    "topic_id": "arch-notes",
                    "block_id": allowed_block.id,
                    "kind": "markdown",
                })
                .to_string(),
            ),
        );

        let state = DaemonState::new(dir.path().to_path_buf());

        let ok = read_block_for_device(
            &state,
            ReadFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "arch-notes".into(),
                block_id: allowed_block.id.clone(),
            },
        )
        .await
        .expect("referenced preview block should be readable by paired device");
        assert_eq!(ok["block"]["id"], allowed_block.id);
        assert_eq!(ok["topic_title"], "Architecture Notes");

        let denied = read_block_for_device(
            &state,
            ReadFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "arch-notes".into(),
                block_id: unreferenced_block.id.clone(),
            },
        )
        .await
        .expect_err("unreferenced preview block must be denied to paired device");
        assert!(denied.message.contains("outside the Flow scope"));

        // Operator can list project preview topics and read full topic directly.
        let topics = list_project_topics(
            &state,
            json!({ "project_root": project_dir.to_string_lossy() }),
            crate::state::LOCAL_OPERATOR,
        )
        .await
        .unwrap();
        assert_eq!(topics.project_id.as_deref(), Some(project.id.as_str()));
        assert_eq!(topics.topics.len(), 1);
        assert_eq!(topics.topics[0].block_count, 2);

        let topic = read_project_topic(
            &state,
            json!({ "project_id": project.id, "topic_id": "arch-notes" }),
            crate::state::LOCAL_OPERATOR,
        )
        .await
        .unwrap();
        assert_eq!(topic.blocks.len(), 2);
    }

    #[tokio::test]
    async fn preview_interact_validates_capability_token_and_delivers_untrusted_flow_event() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = dir.path().join("interactive-repo");
        std::fs::create_dir_all(&project_dir).unwrap();

        let store = PreviewStore::from_data_dir(dir.path());
        let project = store.register_project(&project_dir, Some("demo")).unwrap();
        store
            .register_topic(&project.id, "tuner", "Threshold Tuner")
            .unwrap();
        let (block, _) = store
            .push_block(
                &project.id,
                "tuner",
                json!({
                    "kind": "html",
                    "fragment": "<div>Tuner</div>",
                    "controls": [{
                        "action": "tune_threshold",
                        "label": "Apply Threshold",
                        "delivery": "at_boundary",
                        "fields": [{
                            "name": "threshold",
                            "kind": "number",
                            "min": 0.0,
                            "max": 1.0,
                            "required": true,
                        }]
                    }]
                }),
            )
            .unwrap();

        let flow = write_sample_flow(
            dir.path(),
            Some(
                json!({
                    "status": "ok",
                    "project_id": project.id,
                    "topic_id": "tuner",
                    "block_id": block.id,
                    "kind": "html",
                })
                .to_string(),
            ),
        );

        let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
        let service = crate::flow_service::service(&state);
        let loaded_raw = read_block(
            &state,
            ReadFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "tuner".into(),
                block_id: block.id.clone(),
            },
        )
        .await
        .expect("read_block should succeed");
        let loaded: FlowPreviewBlockResponse = serde_json::from_value(loaded_raw).unwrap();
        let token = loaded
            .interaction_token
            .expect("interactive block must carry capability interaction_token");

        // 1. Forged token is rejected.
        let forged = interact_block(
            &state,
            service,
            InteractFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "tuner".into(),
                block_id: block.id.clone(),
                interaction_token: "12345.forged_mac".into(),
                action: "tune_threshold".into(),
                payload: json!({ "threshold": 0.5 }),
                request_id: Uuid::now_v7(),
            },
        )
        .await
        .expect_err("forged token must fail");
        assert!(forged.message.contains("token"));

        // 2. Undeclared action is rejected.
        let bad_action = interact_block(
            &state,
            service,
            InteractFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "tuner".into(),
                block_id: block.id.clone(),
                interaction_token: token.clone(),
                action: "exec_shell".into(),
                payload: json!({}),
                request_id: Uuid::now_v7(),
            },
        )
        .await
        .expect_err("undeclared action must fail");
        assert!(bad_action.message.contains("not permitted"));

        // 3. Out-of-range typed field value is rejected.
        let out_of_bounds = interact_block(
            &state,
            service,
            InteractFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "tuner".into(),
                block_id: block.id.clone(),
                interaction_token: token.clone(),
                action: "tune_threshold".into(),
                payload: json!({ "threshold": 4.2 }),
                request_id: Uuid::now_v7(),
            },
        )
        .await
        .expect_err("out-of-range value must fail");
        assert!(out_of_bounds.message.contains("<="));

        // 4. Valid interaction is delivered into the Flow's Durable Inbox as untrusted Host FlowEvent.
        let req_id = Uuid::now_v7();
        let receipt_raw = interact_block(
            &state,
            service,
            InteractFlowPreviewBlock {
                flow: flow.clone(),
                project_id: project.id.clone(),
                topic_id: "tuner".into(),
                block_id: block.id.clone(),
                interaction_token: token,
                action: "tune_threshold".into(),
                payload: json!({ "threshold": 0.75 }),
                request_id: req_id,
            },
        )
        .await
        .expect("valid interaction should be accepted");
        let receipt: FlowPreviewInteractResponse = serde_json::from_value(receipt_raw).unwrap();
        assert!(receipt.accepted);
        assert_eq!(receipt.delivery, "at_boundary");
        assert_eq!(receipt.request_id, req_id);

        // Verify catalog::input_status reconciles the derived preview_interaction request_id
        // persisted under SenderIdentity::Host(host.generation()) for unknown-outcome recovery.
        let derived_request_id = derive_preview_interaction_request_id(
            flow.session_id.0,
            flow.instance_id,
            &block.id,
            req_id,
        );
        let status_raw = super::super::catalog::input_status(
            &state,
            atman_proto::flows::InputStatusRequest {
                flow: flow.clone(),
                request_id: derived_request_id,
            },
        )
        .await
        .expect("input_status should succeed for derived preview interaction request_id");
        let status: atman_proto::responses::InputStatusResponse =
            serde_json::from_value(status_raw).unwrap();
        assert_eq!(status.request_id, derived_request_id);
        let observation = status
            .observation
            .expect("input_status must observe the accepted preview_interaction");
        assert_eq!(observation.message_id, receipt.message_id);

        // Verify durable inbox sender is Host (untrusted data), never User.
        let _ = crate::flow_service::shutdown(&state).await;
        let inspection =
            RuntimeStore::inspect_session(dir.path(), flow.session_id.0).expect("inspect session");
        let flow_id = FlowInstanceId(flow.instance_id.into());
        let mut saw_preview_event = false;
        inspection
            .inspect_flow_updates(&flow_id, |_rev, facts| {
                for update in facts {
                    if let atman_runtime::flow_store::view::FlowUpdate::InputAccepted(accepted) =
                        update
                        && let atman_runtime::flow_store::view::AcceptedInput::Envelope(envelope) =
                            accepted.as_ref()
                        && envelope.id == receipt.message_id
                    {
                        assert!(
                            matches!(envelope.request.sender, SenderIdentity::Host(_)),
                            "preview interaction must never spoof SenderIdentity::User"
                        );
                        if let atman_runtime::flow_store::inbox::InboxPayload::Internal {
                            kind,
                            content,
                        } = &envelope.request.payload
                        {
                            assert_eq!(kind, "preview_interaction");
                            assert_eq!(
                                envelope.request.request_id,
                                derive_preview_interaction_request_id(
                                    flow.session_id.0,
                                    flow.instance_id,
                                    &block.id,
                                    req_id,
                                )
                            );
                            assert_eq!(
                                content.get("request_id").and_then(Value::as_str),
                                Some(req_id.to_string().as_str())
                            );
                            assert_eq!(
                                content.get("topic_title").and_then(Value::as_str),
                                Some("Threshold Tuner")
                            );
                            let content_str = content.to_string();
                            assert!(content_str.contains("\"tune_threshold\""));
                            assert!(content_str.contains("0.75"));
                            saw_preview_event = true;
                        }
                    }
                }
                Ok(())
            })
            .expect("inspect flow updates");
        assert!(
            saw_preview_event,
            "expected durable preview_interaction FlowEvent"
        );
    }
}

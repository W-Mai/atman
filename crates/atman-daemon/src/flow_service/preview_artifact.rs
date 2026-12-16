//! Serve pushed `preview.push` artifacts over JSON-RPC without spawning an external HTTP viewer
//! or opening a Flow execution owner.

use std::path::Path;

use atman_proto::{JsonRpcError, preview_artifact::*};
use atman_runtime::preview_store::{
    PreviewBlockRecord, PreviewStore, PreviewStoreError, PreviewStoreErrorKind, valid_id,
};
use serde_json::Value;

use super::{core_address, overview};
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

pub(super) fn validate_block(request: &ReadFlowPreviewBlock) -> Result<(), JsonRpcError> {
    valid_id(&request.project_id).map_err(map_store_error)?;
    valid_id(&request.topic_id).map_err(map_store_error)?;
    valid_id(&request.block_id).map_err(map_store_error)?;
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
    serde_json::to_value(FlowPreviewBlockResponse {
        flow: request.flow,
        project_id: project.id,
        project_name: project.name,
        topic_id: topic.id,
        topic_title: topic.title,
        block: block_dto(block),
    })
    .map_err(|_| JsonRpcError::internal("Preview block could not be encoded"))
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
}

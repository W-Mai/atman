use crate::error::RuntimeError;
use crate::message::{Message, MessageRole};
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::tool_schedule::{ResourceAccess, ResourceKey, SchedulingClaims};
use crate::value::{MessageProducer, Value};

pub struct SessionPush;

impl Tool for SessionPush {
    fn name(&self) -> &str {
        "session.push"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Push a Message value into the current session's message history. \
             Use after dispatch_all to persist tool results so the next \
             llm.call(context: \"session\") call can see them. The message role \
             (user/assistant/tool/system) is preserved. Returns unit.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "object",
                    "description": "The Message value to push (e.g. a tool_result from dispatch_all). Pass the value returned by dispatch_all directly."
                }
            },
            "required": ["message"]
        })
    }

    fn scheduling_claims(
        &self,
        _args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        Ok(session_scheduling_claim(ctx))
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let val = match args.named("message").or_else(|| args.positional(0).ok()) {
                Some(v) => v.clone(),
                None => {
                    return Err(RuntimeError::MissingArg("session.push: message".into()));
                }
            };
            let actual = val.kind_name();
            let msgs = match val {
                Value::Host(payload) => {
                    vec![payload.into_message_with_producer().ok_or_else(|| {
                        RuntimeError::TypeMismatch {
                            expected: "message or list of message".into(),
                            actual: actual.into(),
                        }
                    })?]
                }
                Value::List(items) => items
                    .into_iter()
                    .filter_map(|v| match v {
                        Value::Host(payload) => payload.into_message_with_producer(),
                        _ => None,
                    })
                    .collect(),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "message or list of message".into(),
                        actual: other.kind_name().into(),
                    });
                }
            };
            let Some(_handle) = &ctx.session_messages_handle else {
                return Err(RuntimeError::ToolFailed(
                    "session.push: no session messages handle available".into(),
                ));
            };
            let _compact_guard = match &ctx.compact_lock_handle {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            for (msg, producer) in msgs {
                let msg = crate::tools::tool_output::maybe_truncate_tool_message_with_budget(
                    &msg,
                    ctx.output_store.as_deref(),
                    ctx.tool_output_budget,
                );
                let preview =
                    producer.map_or(PublicationPreview::None, PublicationPreview::Produced);
                commit_observed_message(ctx, msg, preview).await?;
            }
            Ok(Value::Unit)
        })
    }
}

pub(crate) fn session_scheduling_claim(ctx: &ToolCtx) -> SchedulingClaims {
    if let Some(address) = ctx
        .flow_identity
        .as_ref()
        .and_then(|identity| identity.instance.as_ref())
    {
        return SchedulingClaims::declared([ResourceAccess::exclusive(ResourceKey::Flow(
            format!("{}:{}", address.session_id, address.instance_id),
        ))]);
    }
    let Some(session_id) = ctx.session_id.as_ref().filter(|id| !id.is_empty()) else {
        return SchedulingClaims::opaque();
    };
    SchedulingClaims::declared([ResourceAccess::exclusive(ResourceKey::Session(
        session_id.clone(),
    ))])
}

pub(crate) fn append_message_to_context(ctx: &ToolCtx, msg: Message) -> Result<(), RuntimeError> {
    if ctx.instance_publication.is_some() {
        return Err(RuntimeError::ToolFailed(
            "persistent context requires asynchronous message commit".into(),
        ));
    }
    if matches!(ctx.history_segment, crate::tool::HistorySegment::Root)
        && let Some(session) = ctx.session_runtime.as_ref()
    {
        let stream_flow_run_id = match msg.role {
            MessageRole::Assistant | MessageRole::Tool => ctx.flow_run_id.clone(),
            MessageRole::User | MessageRole::System => None,
        };
        session.append_message_with_stream_scope(
            msg.clone(),
            ctx.message_flow_run_id(),
            stream_flow_run_id,
        );
        ctx.publish_final_answer(&msg);
        return Ok(());
    }
    let Some(handle) = &ctx.session_messages_handle else {
        return Err(RuntimeError::ToolFailed(
            "session message context is unavailable".into(),
        ));
    };
    emit_message_event(ctx, &msg);
    let flow_run_id = match msg.role {
        MessageRole::Assistant | MessageRole::Tool => {
            ctx.flow_run_id.as_ref().map(|run_id| run_id.0.to_string())
        }
        MessageRole::User => ctx.message_flow_run_id().map(|run_id| run_id.0.to_string()),
        MessageRole::System => None,
    };
    if msg.origin != crate::message::MessageOrigin::Internal
        && msg.role != MessageRole::System
        && let Some(tx) = &ctx.stream_tx
    {
        let frame = match msg.role {
            MessageRole::Assistant => crate::stream::StreamFrame::AssistantMsg {
                flow_run_id,
                message: msg.clone(),
            },
            MessageRole::User | MessageRole::Tool => crate::stream::StreamFrame::ToolResultMsg {
                flow_run_id,
                message: msg.clone(),
            },
            MessageRole::System => unreachable!(),
        };
        let _ = tx.send(frame);
    }
    let mut messages = handle.lock().unwrap();
    messages.push(msg.clone());
    drop(messages);
    ctx.publish_final_answer(&msg);
    Ok(())
}

pub(crate) async fn commit_message_to_context(
    ctx: &ToolCtx,
    msg: Message,
) -> Result<(), RuntimeError> {
    commit_observed_message(ctx, msg, PublicationPreview::None).await
}

pub(crate) async fn commit_llm_response_to_context(
    ctx: &ToolCtx,
    msg: Message,
    live: Option<crate::flow_runtime::live::LiveCall>,
) -> Result<(), RuntimeError> {
    let preview = live.map_or(PublicationPreview::None, PublicationPreview::Provider);
    commit_observed_message(ctx, msg, preview).await
}

pub(crate) async fn commit_final_to_context(
    ctx: &ToolCtx,
    msg: Message,
    producer: Option<MessageProducer>,
) -> Result<(), RuntimeError> {
    let provider = match producer {
        Some(MessageProducer::Provider(draft)) => Some(draft),
        _ => None,
    };
    commit_observed_message(ctx, msg, PublicationPreview::Final(provider)).await
}

enum PublicationPreview {
    None,
    Provider(crate::flow_runtime::live::LiveCall),
    Produced(MessageProducer),
    Final(Option<crate::flow_runtime::live::DeferredProviderDraft>),
}

async fn commit_observed_message(
    ctx: &ToolCtx,
    msg: Message,
    preview: PublicationPreview,
) -> Result<(), RuntimeError> {
    let Some(binding) = &ctx.instance_publication else {
        return append_message_to_context(ctx, msg);
    };
    if ctx.session_messages_handle.is_none() {
        return Err(RuntimeError::ToolFailed(
            "session message context is unavailable".into(),
        ));
    }
    let run = ctx
        .flow_run_id
        .clone()
        .ok_or_else(|| RuntimeError::ToolFailed("message producer is unavailable".into()))?;
    let context_run =
        matches!(ctx.history_segment, crate::tool::HistorySegment::Spawned).then(|| run.clone());
    let tool_artifacts = match &preview {
        PublicationPreview::Produced(MessageProducer::Tool(produced))
            if produced.lease == binding.lease
                && produced.run == run
                && produced.artifact.matches_message(&msg) =>
        {
            vec![produced.artifact.clone()]
        }
        _ => Vec::new(),
    };
    let publication = crate::flow_store::publication::MessagePublication {
        id: uuid::Uuid::now_v7(),
        lease: binding.lease.clone(),
        run,
        context_run,
        message: msg,
        tool_artifacts,
    };
    let result = match preview {
        PublicationPreview::Provider(live) => {
            binding
                .worker
                .publish_with_live(publication, ctx.clone(), Some(live))
                .await
        }
        PublicationPreview::Final(provider) => {
            binding
                .worker
                .publish_final(publication, ctx.clone(), provider)
                .await
        }
        PublicationPreview::Produced(MessageProducer::Provider(producer)) => {
            binding
                .worker
                .publish_deferred(publication, ctx.clone(), producer)
                .await
        }
        PublicationPreview::Produced(MessageProducer::Tool(_)) | PublicationPreview::None => {
            binding.worker.publish(publication, ctx.clone()).await
        }
    };
    result.map_err(|error| RuntimeError::ToolFailed(format!("message commit failed: {error}")))?;
    Ok(())
}

fn emit_message_event(ctx: &ToolCtx, msg: &Message) {
    use crate::event::{Event, TurnId};
    let Some(sink) = &ctx.events else {
        return;
    };
    let turn_id = ctx.turn_id.clone().unwrap_or_else(TurnId::now);
    let flow_run_id = ctx.message_flow_run_id();
    let event = match msg.role {
        MessageRole::User => Event::UserMsg {
            turn_id,
            flow_run_id,
            message: msg.clone(),
            presentation: None,
            injection_id: None,
        },
        MessageRole::Assistant => Event::AssistantMsg {
            turn_id,
            flow_run_id,
            message: msg.clone(),
        },
        MessageRole::Tool => Event::ToolResultMsg {
            turn_id,
            flow_run_id,
            message: msg.clone(),
        },
        MessageRole::System => Event::SystemMsg {
            turn_id,
            flow_run_id: ctx.message_flow_run_id(),
            message: msg.clone(),
        },
    };
    sink.emit(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::AtmanPayload;

    #[test]
    fn session_push_claims_the_current_session_exclusively() {
        let ctx = ToolCtx::new().with_session_id("session-a");
        let claims = SessionPush
            .scheduling_claims(&ToolArgs::default(), &ctx)
            .unwrap();
        assert_eq!(
            claims.accesses,
            vec![ResourceAccess::exclusive(ResourceKey::Session(
                "session-a".into()
            ))]
        );
        assert!(
            SessionPush
                .scheduling_claims(&ToolArgs::default(), &ToolCtx::new())
                .unwrap()
                .is_opaque()
        );
    }

    #[test]
    fn spawned_context_does_not_rewrite_messages_outside_compaction() {
        let messages = std::sync::Arc::new(std::sync::Mutex::new(
            (0..100)
                .map(|index| {
                    Message::assistant_text(crate::event::TurnId::now(), format!("old-{index}"))
                })
                .collect(),
        ));
        let mut ctx = ToolCtx::new()
            .with_history_segment(crate::tool::HistorySegment::Spawned)
            .with_session_messages_handle(std::sync::Arc::clone(&messages));
        ctx.context_epoch_handle = Some(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)));

        append_message_to_context(
            &ctx,
            Message::assistant_text(crate::event::TurnId::now(), "new"),
        )
        .unwrap();

        assert_eq!(messages.lock().unwrap().len(), 101);
        assert_eq!(messages.lock().unwrap()[0].text_concat(), "old-0");
        assert_eq!(ctx.context_epoch_seed().as_deref(), Some("generation:0"));
    }

    #[test]
    fn session_push_name_and_tier() {
        let tool = SessionPush;
        assert_eq!(tool.name(), "session.push");
        assert_eq!(tool.tier(), Tier::Zero);
        assert!(tool.description().is_some());
    }

    #[tokio::test]
    async fn session_push_scopes_live_tool_result_without_scoping_session_history() {
        use crate::event::{Event, FlowRunId, TurnId};
        use crate::message::{MessageOrigin, MessagePart};

        let session = std::sync::Arc::new(crate::session::Session::open_ephemeral());
        let run_id = FlowRunId::now();
        let mut stream_rx = session.stream_subscribe();
        let ctx = ToolCtx::new()
            .with_anchors(Some(TurnId::now()), Some(run_id.clone()), None)
            .with_events(session.sink().clone())
            .with_session_messages_handle(session.messages_handle())
            .with_session_runtime(session.clone());
        let message = Message {
            role: MessageRole::Tool,
            parts: vec![MessagePart::ToolResult {
                tool_use_id: "tu_1".into(),
                content: "done".into(),
                is_error: false,
            }],
            turn_id: TurnId::now(),
            origin: MessageOrigin::User,
        };

        SessionPush
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Message(message))],
                    named: Vec::new(),
                },
                &ctx,
            )
            .await
            .unwrap();

        let crate::stream::StreamFrame::ToolResultMsg { flow_run_id, .. } =
            stream_rx.recv().await.unwrap()
        else {
            panic!("tool result frame");
        };
        assert_eq!(flow_run_id.as_deref(), Some(run_id.0.to_string().as_str()));
        assert!(session.sink().snapshot().iter().any(|event| {
            matches!(
                event,
                Event::ToolResultMsg {
                    flow_run_id: None,
                    ..
                }
            )
        }));
        assert!(
            session
                .messages()
                .iter()
                .any(|message| message.role == MessageRole::Tool)
        );
    }

    #[test]
    fn internal_child_system_message_is_audited_without_becoming_a_live_transcript_frame() {
        use crate::context_plan::{
            ContextRecord, ContextRecordAuthority, ContextRecordBody, ContextRecordRetention,
        };
        use crate::event::{Event, FlowRunId, TurnId};

        let session = std::sync::Arc::new(crate::session::Session::open_ephemeral());
        let run_id = FlowRunId::now();
        let (stream_tx, mut stream_rx) = tokio::sync::broadcast::channel(8);
        let messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = ToolCtx::new()
            .with_anchors(Some(TurnId::now()), Some(run_id.clone()), None)
            .with_history_segment(crate::tool::HistorySegment::Spawned)
            .with_events(session.sink().clone())
            .with_session_messages_handle(messages)
            .with_stream_tx(stream_tx);
        let message = Message::context_record(
            TurnId::now(),
            ContextRecord::new(
                "handoff.parent",
                1,
                ContextRecordAuthority::Runtime,
                ContextRecordRetention::Latest,
                ContextRecordBody::text("delegated"),
            ),
        );

        append_message_to_context(&ctx, message).unwrap();

        assert!(matches!(
            stream_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(session.sink().snapshot().iter().any(|event| {
            matches!(
                event,
                Event::SystemMsg {
                    flow_run_id: Some(owner),
                    ..
                } if owner == &run_id
            )
        }));
    }
}

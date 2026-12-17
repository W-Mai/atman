//! Persistent-instance routing for the shared flow tool surface.

use atman_rt::{InstanceActivity, InstanceState, TurnPhase};
use uuid::Uuid;

use super::{RuntimeError, ToolArgs, ToolCtx, ToolResult, Value, ValueJson};
use crate::flow_runtime::access::{FlowClient, PeerControl};
use crate::flow_store::FlowRef;
use crate::flow_store::inbox::DeliveryMode;

pub(in crate::tools) const HANDLE_DESCRIPTION: &str = "Flow handle. Persistent instances use an instance UUID in the current session or session UUID/instance UUID across sessions.";

fn request_id(args: &ToolArgs) -> Result<Uuid, RuntimeError> {
    match args.named("request_id") {
        None => Ok(Uuid::now_v7()),
        Some(Value::Str(id)) => Uuid::parse_str(id).map_err(failed),
        _ => Err(failed("request_id must be a UUID string")),
    }
}

pub(in crate::tools) struct Target<'a> {
    pub(in crate::tools) client: &'a FlowClient,
    pub(in crate::tools) address: FlowRef,
}

/// Resolve from invocation identity, never by probing a legacy registry after an instance error.
pub(in crate::tools) fn resolve<'a>(
    handle: &str,
    ctx: &'a ToolCtx,
) -> Result<Option<Target<'a>>, RuntimeError> {
    let Some(client) = ctx.instance_client()? else {
        return Ok(None);
    };
    let address = client.resolve_address(handle).map_err(failed)?;
    Ok(Some(Target { client, address }))
}

impl Target<'_> {
    pub fn resource_key(&self) -> String {
        format!("{}:{}", self.address.session_id, self.address.instance_id)
    }

    pub async fn status(self, handle: String, request_id: Option<Uuid>) -> ToolResult {
        let snapshot = self
            .client
            .observe(self.address.clone())
            .await
            .map_err(failed)?;
        let mut value = status_value(&snapshot.state, &handle);
        value["name"] = snapshot.display_title.into();
        value["naming"] = serde_json::to_value(snapshot.naming).map_err(failed)?;
        let receipt = snapshot.observation.receipt.clone();
        value["observation"] = serde_json::to_value(snapshot.observation).map_err(failed)?;
        if let Some(request_id) = request_id {
            value["request"] = self
                .client
                .observe_request(self.address.clone(), request_id)
                .await
                .map_err(failed)?;
        }
        if self
            .client
            .can_inspect_controls(&self.address)
            .map_err(failed)?
        {
            value["control"] = serde_json::json!({ "pending_input_count": snapshot.pending_inputs, "receipt": receipt });
        }
        Ok(Value::from_json(value))
    }

    pub async fn output(self) -> Result<String, RuntimeError> {
        Ok(self
            .client
            .read_output(self.address)
            .await
            .map_err(failed)?
            .iter()
            .map(|record| record.publication.message.text_concat())
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub async fn result(self, turn: Option<crate::event::TurnId>) -> ToolResult {
        let record = self
            .client
            .read_result(self.address, turn)
            .await
            .map_err(failed)?;
        Ok(Value::from_json(
            serde_json::json!({ "completion": record }),
        ))
    }

    pub async fn cancel(self, args: &ToolArgs) -> ToolResult {
        self.control(args, PeerControl::CancelTurn).await
    }

    pub async fn close(self, args: &ToolArgs) -> ToolResult {
        self.control(args, PeerControl::Close).await
    }

    async fn control(self, args: &ToolArgs, action: PeerControl) -> ToolResult {
        let revision = match args.named("expected_revision") {
            Some(Value::Int(n)) if *n >= 0 => *n as u64,
            _ => {
                return Err(failed(
                    "expected_revision from flow.status is required for instance control",
                ));
            }
        };
        let request_id = request_id(args)?;
        let receipt = self
            .client
            .control(request_id, self.address, revision, action)
            .await
            .map_err(failed)?;
        Ok(Value::from_json(
            serde_json::json!({ "request_id": request_id, "receipt": receipt }),
        ))
    }

    pub async fn interject(self, args: &ToolArgs, ctx: &ToolCtx, text: String) -> ToolResult {
        let scope = crate::tools::task_scope::reference(args)?;
        match args.named("level") {
            None => (),
            Some(Value::Str(level)) if level == "l1_nudge" => (),
            Some(Value::Str(level)) if level == "l4_hard_stop" => {
                if scope.is_some() {
                    return Err(failed(
                        "scope applies to messages, not execution cancellation",
                    ));
                }
                return self.cancel(args).await;
            }
            _ => {
                return Err(failed(
                    "persistent interjection requires l1_nudge; execution cancellation uses flow.kill",
                ));
            }
        }
        if args.named("redirect_target").is_some() {
            return Err(failed(
                "persistent interjection does not redirect an instance entry",
            ));
        }
        let delivery = crate::remote_host::parse_delivery_mode(
            args,
            DeliveryMode::AtBoundary,
            "flow instance",
        )?;
        let explicit_watch_reply = match args.named("watch_reply") {
            None => None,
            Some(Value::Bool(enabled)) => Some(*enabled),
            Some(_) => return Err(failed("watch_reply must be a boolean")),
        };
        let request_id = crate::remote_host::parse_request_id(args, "flow instance")?;
        let is_other_flow = self.address != *self.client.source();
        let watch_allowed = self.client.allows_scope(
            &crate::flow_store::access::AccessTarget::Flow(self.address.clone()),
            crate::flow_store::access::FlowAction::Watch,
        );
        let should_watch = match explicit_watch_reply {
            Some(false) => false,
            Some(true) => is_other_flow,
            None => is_other_flow && watch_allowed,
        };
        // Register the one-shot final_answer watcher BEFORE sending so a fast target cannot
        // publish its reply before the observation anchor is recorded.
        let reply_watcher_id = if should_watch {
            let watch_id = crate::remote_host::derive_deterministic_uuid(
                b"atman:interject-final-answer-watch:v1:",
                &[request_id.as_bytes()],
            );
            self.client
                .watch_interject_reply(watch_id, self.address.clone(), delivery)
                .await
                .map_err(failed)?;
            Some(format!("w_{}", watch_id.simple()))
        } else {
            None
        };
        let target_sid = self.address.session_id.0;
        let target_handle = format!("{target_sid}/{}", self.address.instance_id.0.0);
        let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
        let (target_title, target_project_root) =
            self.client.peek_session_metadata(target_sid, data_hint);
        let attempt = self
            .client
            .send(self.address, request_id, text, delivery, scope)
            .await
            .map_err(failed)?;
        Ok(Value::from_json(serde_json::json!({
            "handle": target_handle,
            "session_id": target_sid,
            "title": target_title,
            "project_root": target_project_root,
            "request_id": request_id,
            "delivery": attempt.record.status,
            "scope": attempt.record.intent.request.scope,
            "pending_reason": attempt.pending_reason.map(|error| error.to_string()),
            "reply_watcher_id": reply_watcher_id,
        })))
    }
}

pub(in crate::tools) fn status_value(
    snapshot: &atman_rt::FlowInstance<crate::event::AtmanUuid>,
    handle: &str,
) -> serde_json::Value {
    let status = match snapshot.state() {
        InstanceState::Prepared => "prepared",
        InstanceState::Open(InstanceActivity::Idle) => "idle",
        InstanceState::Open(InstanceActivity::Interrupted { .. }) => "interrupted",
        InstanceState::Open(InstanceActivity::Active(active)) => match active.phase {
            TurnPhase::Running => "running",
            TurnPhase::Waiting(_) => "waiting",
            TurnPhase::Finishing => "finishing",
            TurnPhase::Cancelling => "cancelling",
        },
        InstanceState::Closing { .. } => "closing",
        InstanceState::Closed => "closed",
    };
    // Pause causes are separate from execution phase and Goal automation.
    serde_json::json!({
        "handle": handle,
        "address": snapshot.address(),
        "status": status,
        "state": snapshot.state(),
        "revision": snapshot.revision(),
        "paused": !snapshot.pauses().is_empty(),
    })
}

fn failed(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::ToolFailed(format!("flow instance: {error}"))
}

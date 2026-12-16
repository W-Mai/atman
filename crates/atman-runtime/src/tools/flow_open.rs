//! Unified local & remote project session opener/dispatcher (`flow.open`).
//!
//! Opens an existing session for a target project directory — or creates and bootstraps a new
//! persistent session bound to that directory if none exists (or when `create_new: true`) —
//! identically on the local machine (`host` omitted) or any configured remote Host (`host: "comp"`).
//! When `prompt` is provided, immediately dispatches the message and automatically registers a
//! one-shot `final_answer` reply watcher so the result comes back into the caller's inbox.

use std::path::Path;

use uuid::Uuid;

use crate::{
    config_hub::ConfigHub,
    error::RuntimeError,
    flow_runtime::host::SessionHandle,
    flow_store::{
        FlowDescriptor, FlowRef, RuntimeStore, SessionConfiguration, SessionDescriptor,
        access::{AccessTarget, FlowAction, FlowGrant},
        inbox::{DeliveryMode, SenderIdentity},
        launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
        subscription::{FlowEventFilter, FlowSubscription, SubscriptionPurpose},
    },
    remote_host::{
        RemoteHostClient, load_host_entry_at, resolve_hosts_path, spawn_remote_reply_watcher,
    },
    storage::ProjectContext,
    tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    trust::RiskKind,
    user_input::prepare_conversation_entry,
    value::{Value, ValueJson},
};

pub struct FlowOpen;

fn optional_str(args: &ToolArgs, name: &str) -> Option<String> {
    args.named(name).and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    })
}

fn remote_host_arg(args: &ToolArgs) -> Option<String> {
    optional_str(args, "host").filter(|h| !h.eq_ignore_ascii_case("local"))
}

fn normalize_local_path(raw: &str) -> String {
    let p = Path::new(raw);
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn find_local_session_for_project(data_dir: &Path, project_path: &str) -> Option<(Uuid, Option<crate::flow_store::FlowInstanceId>, String)> {
    let target_norm = normalize_local_path(project_path);
    let mut ids = RuntimeStore::session_ids(data_dir).ok()?;
    // Descending UUIDv7 order = newest session first.
    ids.sort_by(|a, b| b.cmp(a));
    for id in ids {
        let Ok(read) = RuntimeStore::inspect_session(data_dir, id) else {
            continue;
        };
        let proj = read
            .projection
            .project
            .as_ref()
            .or(read.projection.descriptor.project.as_ref());
        let Some(proj) = proj else {
            continue;
        };
        if normalize_local_path(&proj.root().to_string_lossy()) == target_norm {
            let flow_id = read
                .projection
                .default_flow
                .clone()
                .or_else(|| read.projection.flows.first().map(|f| f.id.clone()));
            let title = read
                .projection
                .title
                .clone()
                .unwrap_or_else(|| read.projection.descriptor.title.clone());
            return Some((id, flow_id, title));
        }
    }
    None
}

fn derived_reply_watch_id(request_id: Uuid) -> Uuid {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"atman:flow-open-final-answer-watch:v1:");
    hasher.update(request_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

impl Tool for FlowOpen {
    fn name(&self) -> &str {
        "flow.open"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        ApprovalLevel::Approve
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Open an existing session for a target project directory — or create and bootstrap a \
             new persistent session bound to that directory if none exists (or when create_new is \
             true) — identically on the local machine (omit host) or a configured remote Host \
             (pass host alias from hosts.toml). When prompt is provided, immediately sends it and \
             auto-registers a one-shot final_answer reply watcher so the reply returns to your inbox.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "project_path": {
                    "type": "string",
                    "description": "Absolute path to the target project directory on the local machine or remote host."
                },
                "host": {
                    "type": "string",
                    "description": "Optional remote Host alias from hosts.toml (omit or 'local' for this machine)."
                },
                "title": {
                    "type": "string",
                    "description": "Optional display title if creating a new session."
                },
                "create_new": {
                    "type": "boolean",
                    "default": false,
                    "description": "When false (default), reuses the latest existing session for project_path if available; when true, always creates a new session."
                },
                "prompt": {
                    "type": "string",
                    "description": "Optional initial message/task to send immediately after opening/creating the session."
                },
                "watch_reply": {
                    "type": "boolean",
                    "default": true,
                    "description": "When prompt is provided, automatically watch for the target's next final_answer and deliver it back to your inbox."
                },
                "delivery": {
                    "type": "string",
                    "enum": ["at_boundary", "next_turn"],
                    "default": "at_boundary"
                },
                "request_id": {
                    "type": "string",
                    "description": "Optional stable UUID for idempotent prompt submission."
                }
            },
            "required": ["project_path"]
        })
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        _ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let project_path = optional_str(args, "project_path")?;
            let host = remote_host_arg(args);
            let prompt = optional_str(args, "prompt");
            let mut summary = match host {
                Some(h) => format!("[{h}] {project_path}"),
                None => project_path,
            };
            if let Some(p) = prompt {
                let snippet: String = p.chars().take(280).collect();
                summary.push_str(&format!(" — {snippet}"));
                if p.chars().count() > 280 {
                    summary.push('…');
                }
            }
            Some(summary)
        })
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        let project_path = optional_str(args, "project_path").unwrap_or_default();
        let has_prompt = optional_str(args, "prompt").is_some();
        let watch_reply = !matches!(args.named("watch_reply"), Some(Value::Bool(false)));
        let actions: Vec<FlowAction> = if has_prompt && watch_reply {
            vec![FlowAction::Discover, FlowAction::Send, FlowAction::Watch]
        } else if has_prompt {
            vec![FlowAction::Discover, FlowAction::Send]
        } else {
            vec![FlowAction::Discover]
        };

        if let Some(host) = remote_host_arg(args) {
            return super::flow_access_gate::provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("Remote host {host}")),
                (!project_path.is_empty()).then_some(project_path),
                &actions,
            );
        }

        let Some(client) = ctx.instance_client()? else {
            return Ok(crate::permission::ResourceProvenance::none());
        };
        let create_new = matches!(args.named("create_new"), Some(Value::Bool(true)));
        let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
        let data_dir = client.resolve_data_dir(data_hint);
        if !create_new
            && let Some(dir) = data_dir.as_deref()
            && let Some((existing_sid, _, _)) = find_local_session_for_project(dir, &project_path)
        {
            if existing_sid == client.source().session_id.0 {
                return Ok(crate::permission::ResourceProvenance::none());
            }
            return super::flow_access_gate::provenance_for_target(
                ctx,
                AccessTarget::Session(existing_sid),
                &actions,
            );
        }

        // Creating a new local session in a target project directory.
        let source = client.source().clone();
        let (_, source_project_from_session) =
            client.peek_session_metadata(source.session_id.0, data_hint);
        let source_project_root = ctx
            .project()
            .map(|p| p.root().to_string_lossy().into_owned())
            .or(source_project_from_session)
            .or_else(|| {
                ctx.fs_access
                    .workspace
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
            });
        let same_project = source_project_root
            .as_deref()
            .is_some_and(|src| normalize_local_path(src) == normalize_local_path(&project_path));
        let risk = if same_project {
            RiskKind::CrossSession
        } else {
            RiskKind::CrossProject
        };
        let intent = crate::permission::FlowAccessIntent {
            source,
            target: AccessTarget::AllSessions,
            actions: actions.into_iter().collect(),
            source_project_root,
            target_session_title: Some(format!("Open/create session in {project_path}")),
            target_project_root: (!project_path.is_empty()).then_some(project_path),
            cross_project: !same_project,
        };
        Ok(crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_risk(risk)
            .with_flow_access(intent))
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let failed = |msg: String| RuntimeError::ToolFailed(format!("flow.open: {msg}"));
            let project_path = optional_str(&args, "project_path")
                .ok_or_else(|| failed("missing required parameter `project_path`".into()))?;
            let title = optional_str(&args, "title");
            let create_new = matches!(args.named("create_new"), Some(Value::Bool(true)));
            let prompt = optional_str(&args, "prompt");
            let watch_reply = !matches!(args.named("watch_reply"), Some(Value::Bool(false)));
            let delivery = match args.named("delivery") {
                Some(Value::Str(s)) if s == "next_turn" => DeliveryMode::NextTurn,
                Some(Value::Str(s)) if s == "at_boundary" => DeliveryMode::AtBoundary,
                None => DeliveryMode::AtBoundary,
                _ => return Err(failed("delivery must be at_boundary or next_turn".into())),
            };
            let request_id = match args.named("request_id") {
                Some(Value::Str(raw)) => Uuid::parse_str(raw.trim())
                    .map_err(|_| failed("request_id must be a valid UUID".into()))?,
                None => Uuid::now_v7(),
                _ => return Err(failed("request_id must be a UUID string".into())),
            };

            // --- Remote Host branch ---
            if let Some(host_alias) = remote_host_arg(&args) {
                let local_client = ctx.instance_client()?;
                if let Some(client) = local_client.as_ref() {
                    let required = if prompt.is_some() {
                        FlowAction::Send
                    } else {
                        FlowAction::Discover
                    };
                    if !client.allows_scope(&AccessTarget::RemoteHost(host_alias.clone()), required)
                    {
                        return Err(failed(format!(
                            "permission denied: remote host `{host_alias}` is not authorized"
                        )));
                    }
                }
                let hosts_path = resolve_hosts_path(ctx.remote_hosts_path.as_deref())
                    .map_err(|e| failed(format!("{e:#}")))?;
                let alias_for_load = host_alias.clone();
                let entry = tokio::task::spawn_blocking(move || {
                    load_host_entry_at(&hosts_path, &alias_for_load)
                })
                .await
                .map_err(|e| failed(e.to_string()))?
                .map_err(|e| failed(format!("{e:#}")))?;

                let remote = RemoteHostClient::connect(&entry)
                    .await
                    .map_err(|e| failed(format!("{e:#}")))?;
                let opened = remote
                    .open_or_create_session(&project_path, title.as_deref(), create_new)
                    .await
                    .map_err(|e| failed(format!("{e:#}")))?;

                let mut prompt_sent = false;
                let mut delivery_status: Option<String> = None;
                let mut reply_watcher_id: Option<String> = None;

                if let Some(text) = prompt {
                    let receipt = remote
                        .interject(
                            opened.session_id,
                            opened.instance_id,
                            &text,
                            delivery,
                            request_id,
                        )
                        .await
                        .map_err(|e| failed(format!("{e:#}")))?;
                    prompt_sent = receipt.accepted;
                    delivery_status = Some(receipt.status);
                    if watch_reply
                        && let Some(client) = local_client.as_ref()
                    {
                        let watch_id = derived_reply_watch_id(request_id);
                        spawn_remote_reply_watcher(
                            client.weak_host(),
                            client.source().clone(),
                            entry,
                            opened.session_id,
                            opened.instance_id,
                            receipt.baseline_publication_id,
                            watch_id,
                        );
                        reply_watcher_id = Some(format!("w_{}", watch_id.simple()));
                    }
                }

                return Ok(Value::from_json(serde_json::json!({
                    "host": opened.host,
                    "session_id": opened.session_id,
                    "instance_id": opened.instance_id,
                    "handle": opened.handle,
                    "title": opened.title,
                    "project_root": opened.project_root,
                    "created": opened.created,
                    "prompt_sent": prompt_sent,
                    "delivery": delivery_status,
                    "request_id": prompt_sent.then_some(request_id),
                    "reply_watcher_id": reply_watcher_id,
                })));
            }

            // --- Local Host branch ---
            let client = ctx
                .instance_client()?
                .ok_or_else(|| failed("local flow.open requires a persistent flow invocation".into()))?;
            let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
            let data_dir = client
                .resolve_data_dir(data_hint)
                .ok_or_else(|| failed("runtime data directory is unavailable".into()))?;

            let target_path = Path::new(&project_path);
            if !target_path.is_dir() {
                return Err(failed(format!(
                    "project_path `{project_path}` does not exist or is not a directory"
                )));
            }

            let host = client.runtime_host().clone();
            let existing = if create_new {
                None
            } else {
                let d = data_dir.clone();
                let p = project_path.clone();
                tokio::task::spawn_blocking(move || find_local_session_for_project(&d, &p))
                    .await
                    .map_err(|e| failed(e.to_string()))?
            };

            let (session_id, instance_id, session_title, resolved_root, created) =
                if let Some((sid, maybe_flow, existing_title)) = existing {
                    let session_handle = host
                        .open_session(&data_dir, sid)
                        .await
                        .map_err(|e| failed(format!("open existing session {sid}: {e}")))?;
                    let iid = if let Some(fid) = maybe_flow {
                        fid
                    } else {
                        bootstrap_local_session_flow(&host, &session_handle, sid)
                            .await
                            .map_err(|e| failed(format!("bootstrap session {sid}: {e:#}")))?
                    };
                    let snap = session_handle
                        .snapshot()
                        .await
                        .map_err(|e| failed(e.to_string()))?;
                    let root = snap
                        .catalog
                        .project
                        .as_ref()
                        .or(snap.catalog.descriptor.project.as_ref())
                        .map(|p| p.root().to_string_lossy().into_owned())
                        .unwrap_or_else(|| normalize_local_path(&project_path));
                    (sid, iid, existing_title, root, false)
                } else {
                    let new_sid = Uuid::now_v7();
                    let default_title = title.clone().unwrap_or_else(|| {
                        target_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "Session".into())
                    });
                    let caller_hub = if let Ok(caller_session) =
                        host.session(client.source().session_id.0)
                    {
                        match caller_session.snapshot().await {
                            Ok(snap) => match &snap.catalog.descriptor.configuration {
                                SessionConfiguration::Atman(source) => {
                                    ConfigHub::from_source(source).ok()
                                }
                                SessionConfiguration::HostProvided => None,
                            },
                            Err(_) => None,
                        }
                    } else {
                        None
                    };
                    let config_hub = match caller_hub {
                        Some(hub) => hub,
                        None => ConfigHub::global()
                            .map_err(|e| failed(format!("load config hub: {e}")))?,
                    };
                    let project_ctx = ProjectContext::resolve(&config_hub, target_path, &data_dir)
                        .map_err(|e| failed(format!("resolve project `{project_path}`: {e}")))?;
                    let root_str = project_ctx.root().to_string_lossy().into_owned();
                    let configuration = SessionConfiguration::Atman(config_hub.source());
                    let descriptor = SessionDescriptor {
                        id: new_sid,
                        title: default_title.clone(),
                        project: Some(project_ctx),
                        configuration,
                    };
                    let session_handle = host
                        .create_session(&data_dir, descriptor)
                        .await
                        .map_err(|e| failed(format!("create session: {e}")))?;
                    let iid = bootstrap_local_session_flow(&host, &session_handle, new_sid)
                        .await
                        .map_err(|e| failed(format!("bootstrap new session {new_sid}: {e:#}")))?;

                    // Caller explicitly created this session after passing approval: grant
                    // collaborative access so immediate watch + send + follow-ups work seamlessly.
                    if let Ok(caller_session) = host.session(client.source().session_id.0) {
                        let cursor = caller_session
                            .snapshot()
                            .await
                            .map_err(|e| failed(e.to_string()))?
                            .cursor;
                        let _ = caller_session
                            .grant_access(
                                cursor,
                                FlowGrant {
                                    id: Uuid::now_v7(),
                                    grantee: client.source().clone(),
                                    target: AccessTarget::Session(new_sid),
                                    actions: [
                                        FlowAction::Discover,
                                        FlowAction::ReadOutput,
                                        FlowAction::Send,
                                        FlowAction::Watch,
                                    ]
                                    .into_iter()
                                    .collect(),
                                },
                            )
                            .await;
                    }
                    (new_sid, iid, default_title, root_str, true)
                };

            let target_ref = FlowRef {
                session_id: session_id.into(),
                instance_id: instance_id.clone(),
            };
            let handle = format!("{session_id}/{}", instance_id.0.0);

            let mut prompt_sent = false;
            let mut delivery_status: Option<serde_json::Value> = None;
            let mut reply_watcher_id: Option<String> = None;

            if let Some(text) = prompt {
                let is_other_flow = target_ref != *client.source();
                let should_watch = watch_reply
                    && is_other_flow
                    && client.allows_scope(
                        &AccessTarget::Flow(target_ref.clone()),
                        FlowAction::Watch,
                    );
                if should_watch {
                    let watch_id = derived_reply_watch_id(request_id);
                    client
                        .watch_events(FlowSubscription {
                            id: watch_id,
                            source: target_ref.clone(),
                            filter: FlowEventFilter::FinalAnswers,
                            once: true,
                            expires_at: None,
                            purpose: SubscriptionPurpose::Watcher,
                            reply: None,
                        })
                        .await
                        .map_err(|e| failed(e.to_string()))?;
                    reply_watcher_id = Some(format!("w_{}", watch_id.simple()));
                }
                let attempt = client
                    .send(target_ref, request_id, text, delivery, None)
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                prompt_sent = true;
                delivery_status = serde_json::to_value(attempt.record.status).ok();
            }

            Ok(Value::from_json(serde_json::json!({
                "host": "local",
                "session_id": session_id,
                "instance_id": instance_id.0.0,
                "handle": handle,
                "title": session_title,
                "project_root": resolved_root,
                "created": created,
                "prompt_sent": prompt_sent,
                "delivery": delivery_status,
                "request_id": prompt_sent.then_some(request_id),
                "reply_watcher_id": reply_watcher_id,
            })))
        })
    }
}

async fn bootstrap_local_session_flow(
    host: &crate::flow_runtime::host::RuntimeHost,
    session: &SessionHandle,
    session_id: Uuid,
) -> anyhow::Result<crate::flow_store::FlowInstanceId> {
    let snapshot = session.snapshot().await?;
    let flow_id = atman_rt::FlowInstanceId(session_id.into());
    let flow_ref = FlowRef {
        session_id: session_id.into(),
        instance_id: flow_id.clone(),
    };
    let descriptor_meta = snapshot.catalog.descriptor.clone();
    let project = snapshot
        .catalog
        .project
        .clone()
        .or_else(|| descriptor_meta.project.clone());
    let config = match &descriptor_meta.configuration {
        SessionConfiguration::Atman(source) => ConfigHub::from_source(source)?,
        SessionConfiguration::HostProvided => ConfigHub::global()?,
    };
    let prepared = tokio::task::spawn_blocking(move || {
        prepare_conversation_entry(
            &config,
            &descriptor_meta,
            project.as_ref(),
            None,
            false,
            None,
        )
    })
    .await??;

    let flow_descriptor = FlowDescriptor {
        address: flow_ref.clone(),
        creation_request: session_id,
        created_by: None,
        content: prepared.entry.into(),
    };
    let input = LaunchInput {
        name: None,
        display_label: None,
        scope: None,
        workspace: None,
        initial_goal: None,
        execution: Some(EntryBinding {
            user_routes: true,
            session_start: false,
            first_turn: atman_rt::TurnId(session_id.into()),
            first_run: atman_rt::RunId(session_id.into()),
            authority: prepared.authority,
        }),
        request: EntryRequest {
            request_id: session_id,
            sender: SenderIdentity::Host(host.generation()),
            recipient: flow_ref,
            arguments: Default::default(),
            invocation: Default::default(),
            start: EntryStart::Waiting,
        },
        inherited_outputs: Vec::new(),
        continued_from: None,
        inherited_context: Vec::new(),
        result_route: None,
    };
    host.launch_flow_at(flow_descriptor, input, snapshot.cursor, |_, _| Ok(()))
        .await?;
    Ok(flow_id)
}

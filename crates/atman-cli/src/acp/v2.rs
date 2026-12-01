use std::{path::Path, sync::Arc};

use agent_client_protocol::{
    Agent, Client, ConnectTo, Error,
    v2::{ConnectionTo, schema},
};
use atman_rt::instance::TurnOutcome;
use atman_runtime::mcp::McpServerConfig;
use uuid::Uuid;

use super::{
    Binding, Prompt, State, approval_tool_id,
    interactions::{ApprovalChoice, PendingApproval},
    invalid,
    observation::{TextKind, ToolStatus, Update},
    replay, request_id, runtime_error, session_id,
};

pub(super) fn handlers(state: Arc<State>) -> impl ConnectTo<Client> {
    let initialization = state.clone();
    Agent
        .v2()
        .name("atman-acp-v2")
        .on_receive_request(
            async move |request: schema::InitializeRequest, responder, _| {
                initialization.forms_enabled.store(
                    super::elicitation::supports_v2(&request.capabilities),
                    std::sync::atomic::Ordering::Relaxed,
                );
                responder.respond(
                    schema::InitializeResponse::new(
                        agent_client_protocol::schema::ProtocolVersion::V2,
                        schema::Implementation::new("atman", env!("CARGO_PKG_VERSION"))
                            .title("Atman"),
                    )
                    .capabilities(
                        schema::AgentCapabilities::new().session(
                            schema::SessionCapabilities::new()
                                .delete(schema::SessionDeleteCapabilities::new())
                                .prompt(
                                    schema::PromptCapabilities::new()
                                        .image(schema::PromptImageCapabilities::new()),
                                )
                                .mcp(
                                    schema::McpCapabilities::new()
                                        .stdio(schema::McpStdioCapabilities::new())
                                        .http(schema::McpHttpCapabilities::new()),
                                ),
                        ),
                    ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::NewSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = attach(
                            &state,
                            None,
                            request.cwd.as_ref(),
                            request.mcp_servers,
                            false,
                            &connection,
                        )
                        .await;
                        match result {
                            Ok(binding) => {
                                let id = schema::SessionId::new(binding.session.id.to_string());
                                responder.respond(schema::NewSessionResponse::new(id.clone()))?;
                                send(&connection, &id, idle(None))
                            }
                            Err(error) => responder.respond_with_error(error),
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::ListSessionsRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            if request.cursor.is_some() {
                                return Err(invalid("unknown session list cursor"));
                            }
                            let rows = state
                                .host
                                .list(request.cwd.as_ref().map(AsRef::as_ref))
                                .await
                                .map_err(runtime_error)?;
                            Ok(schema::ListSessionsResponse::new(
                                rows.into_iter()
                                    .map(|row| {
                                        schema::SessionInfo::new(row.id.to_string(), row.cwd)
                                            .title(row.title)
                                    })
                                    .collect(),
                            ))
                        }
                        .await;
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::ResumeSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let history = match request.replay_from {
                                None => false,
                                Some(schema::ReplayFrom::Start(_)) => true,
                                Some(_) => return Err(invalid("unknown history replay cursor")),
                            };
                            let id = session_id(&request.session_id.0)?;
                            attach(
                                &state,
                                Some(id),
                                request.cwd.as_ref(),
                                request.mcp_servers,
                                history,
                                &connection,
                            )
                            .await?;
                            send(&connection, &request.session_id, idle(None))?;
                            Ok(schema::ResumeSessionResponse::new())
                        }
                        .await;
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::CloseSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            state.close(session_id(&request.session_id.0)?).await?;
                            Ok(schema::CloseSessionResponse::new())
                        }
                        .await;
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::DeleteSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            state.delete(session_id(&request.session_id.0)?).await?;
                            Ok(schema::DeleteSessionResponse::new())
                        }
                        .await;
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::PromptRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let mut responder = Some(responder);
                        let result = async {
                            let id = session_id(&request.session_id.0)?;
                            let binding = state.binding(id).await?;
                            let authored = request.prompt;
                            let content = content(authored.clone())?;
                            let request_id = request_id(
                                id,
                                request
                                    .idempotency_key
                                    .as_ref()
                                    .map(schema::IdempotencyKey::as_str),
                            );
                            binding
                                .prompt(binding.prompt_scope(), request_id, content, false, |id| {
                                    let message_id = schema::MessageId::new(id.to_string());
                                    send(
                                        &connection,
                                        &request.session_id,
                                        schema::SessionUpdate::UserMessage(
                                            schema::UserMessage::new(message_id.clone())
                                                .content(authored),
                                        ),
                                    )?;
                                    responder
                                        .take()
                                        .unwrap()
                                        .respond(schema::PromptResponse::new(message_id))
                                })
                                .await?;
                            Ok(())
                        }
                        .await;
                        match (result, responder) {
                            (Err(error), Some(responder)) => responder.respond_with_error(error),
                            (result, _) => result,
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: schema::CancelSessionNotification, connection| {
                let state = state.clone();
                connection.spawn(async move {
                    state
                        .binding(session_id(&notification.session_id.0)?)
                        .await?
                        .cancel()
                        .await
                })
            },
            agent_client_protocol::on_receive_notification!(),
        )
}

async fn attach(
    state: &State,
    id: Option<Uuid>,
    cwd: &Path,
    servers: Vec<schema::McpServer>,
    history: bool,
    connection: &ConnectionTo<Client>,
) -> Result<Arc<Binding>, Error> {
    let (binding, mut observation) = state.attach(id, cwd, mcp(servers)?, history).await?;
    let session_id = schema::SessionId::new(binding.session.id.to_string());
    let approval_connection = connection.clone();
    let approval_session = session_id.clone();
    binding.start_approvals(move |approval, _| {
        let connection = approval_connection.clone();
        let id = approval_session.clone();
        async move { ask_permission(connection, id, approval).await }
    });
    let form_connection = connection.clone();
    let form_session = session_id.clone();
    binding.start_forms(
        state
            .forms_enabled
            .load(std::sync::atomic::Ordering::Relaxed),
        move |schema| {
            super::elicitation::ask_v2(form_connection.clone(), form_session.clone(), schema)
        },
    );
    let connection = connection.clone();
    let mut emit = move |update, history| {
        if let Some(update) = update_message(update, history) {
            send(&connection, &session_id, update)?;
        }
        Ok(())
    };
    if history && let Err(error) = replay(&mut observation, &mut emit).await {
        state.close(binding.session.id).await?;
        return Err(error);
    }
    binding.ready();
    let observer_binding = binding.clone();
    tokio::spawn(async move {
        if let Err(error) = observer_binding.observe(observation, emit).await {
            eprintln!("Atman ACP observation stopped: {error}");
        }
    });
    Ok(binding)
}

async fn ask_permission(
    connection: ConnectionTo<Client>,
    id: schema::SessionId,
    approval: PendingApproval,
) -> Result<(PendingApproval, ApprovalChoice), Error> {
    use schema::{PermissionOption, PermissionOptionKind, RequestPermissionOutcome};
    let mut options = Vec::new();
    if approval.can_allow {
        options.push(PermissionOption::new(
            "allow",
            "Allow once",
            PermissionOptionKind::AllowOnce,
        ));
    }
    options.push(PermissionOption::new(
        "reject",
        "Reject",
        PermissionOptionKind::RejectOnce,
    ));
    let tool = schema::ToolCallUpdate::new(approval_tool_id(&approval))
        .title(approval.title.clone())
        .status(schema::ToolCallStatus::Pending)
        .locations(
            approval
                .paths
                .iter()
                .cloned()
                .map(schema::ToolCallLocation::new)
                .collect::<Vec<_>>(),
        );
    let request = schema::RequestPermissionRequest::new(id, approval.title.clone(), options)
        .description(approval.description())
        .subject(schema::RequestPermissionSubject::from(tool));
    let response = connection.send_request(request).block_task().await?;
    let choice = match response.outcome {
        RequestPermissionOutcome::Selected(selected)
            if approval.can_allow && selected.option_id.0.as_ref() == "allow" =>
        {
            ApprovalChoice::AllowOnce
        }
        _ => ApprovalChoice::RejectOnce,
    };
    Ok((approval, choice))
}

fn send(
    connection: &ConnectionTo<Client>,
    id: &schema::SessionId,
    update: schema::SessionUpdate,
) -> Result<(), Error> {
    connection.send_notification(schema::UpdateSessionNotification::new(id.clone(), update))
}

fn idle(reason: Option<schema::StopReason>) -> schema::SessionUpdate {
    schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
        schema::IdleStateUpdate::new().stop_reason(reason),
    ))
}

fn update_message(update: Update, replay: bool) -> Option<schema::SessionUpdate> {
    use schema::{ContentBlock, ContentChunk, SessionUpdate};
    Some(match update {
        Update::User { id, text } if replay => SessionUpdate::UserMessage(
            schema::UserMessage::new(id).content(vec![ContentBlock::from(text)]),
        ),
        Update::Text {
            id,
            kind,
            text,
            replace,
        } => {
            let content = ContentBlock::from(text);
            match (kind, replace) {
                (TextKind::Answer, false) => {
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(content, id))
                }
                (TextKind::Thought, false) => {
                    SessionUpdate::AgentThoughtChunk(ContentChunk::new(content, id))
                }
                (TextKind::Answer, true) => SessionUpdate::AgentMessage(
                    schema::AgentMessage::new(id).content(vec![content]),
                ),
                (TextKind::Thought, true) => SessionUpdate::AgentThought(
                    schema::AgentThought::new(id).content(vec![content]),
                ),
            }
        }
        Update::Tool(tool) => {
            let status = match tool.status {
                ToolStatus::Pending => schema::ToolCallStatus::Pending,
                ToolStatus::InProgress => schema::ToolCallStatus::InProgress,
                ToolStatus::Completed => schema::ToolCallStatus::Completed,
                ToolStatus::Failed => schema::ToolCallStatus::Failed,
            };
            let mut update = schema::ToolCallUpdate::new(tool.id).status(status);
            if let Some(title) = tool.name {
                update = update.title(title);
            }
            if let Some(input) = tool.input {
                update = update.raw_input(input);
            }
            let mut content = Vec::new();
            if let Some(output) = tool.output {
                content.push(schema::ToolCallContent::from(ContentBlock::from(output)));
            }
            if let Some(diff) = tool.diff {
                let change = if diff.old.is_some() {
                    schema::DiffChange::modify(diff.path.clone())
                } else {
                    schema::DiffChange::add(diff.path.clone())
                };
                let patch = similar::TextDiff::from_lines(
                    diff.old.as_deref().unwrap_or_default(),
                    &diff.new,
                )
                .unified_diff()
                .header(&diff.path.to_string_lossy(), &diff.path.to_string_lossy())
                .to_string();
                content.push(schema::ToolCallContent::from(schema::Diff::patch(
                    patch,
                    vec![change],
                )));
            }
            if !content.is_empty() {
                update = update.content(content);
            }
            SessionUpdate::ToolCallUpdate(update)
        }
        Update::Plan(plan) => SessionUpdate::PlanUpdate(schema::PlanUpdate::new(
            schema::PlanUpdateContent::Items(schema::PlanItems::new(
                plan.id,
                plan.steps
                    .into_iter()
                    .map(|step| {
                        schema::PlanEntry::new(
                            step.text,
                            schema::PlanEntryPriority::Medium,
                            if step.done {
                                schema::PlanEntryStatus::Completed
                            } else {
                                schema::PlanEntryStatus::Pending
                            },
                        )
                    })
                    .collect(),
            )),
        )),
        Update::Started(_) if !replay => SessionUpdate::StateUpdate(schema::StateUpdate::Running(
            schema::RunningStateUpdate::new(),
        )),
        Update::Completed(completion) if !replay => idle(Some(match completion.outcome {
            TurnOutcome::Completed => schema::StopReason::EndTurn,
            outcome if super::was_cancelled(outcome) => schema::StopReason::Cancelled,
            _ => schema::StopReason::Error(schema::ErrorStopReason::new()),
        })),
        Update::ReplayComplete => SessionUpdate::ReplayComplete(schema::ReplayComplete::new()),
        _ => return None,
    })
}

fn content(
    blocks: Vec<schema::ContentBlock>,
) -> Result<atman_runtime::flow_store::inbox::UserContent, Error> {
    let mut prompt = Prompt::default();
    for block in blocks {
        match block {
            schema::ContentBlock::Text(text) => prompt.text.push(text.text),
            schema::ContentBlock::Image(image) => {
                prompt.image(image.mime_type.to_string(), image.data)
            }
            schema::ContentBlock::ResourceLink(link) => prompt.text.push(link.uri),
            _ => return Err(invalid("unsupported prompt content block")),
        }
    }
    prompt.finish()
}

fn mcp(servers: Vec<schema::McpServer>) -> Result<Vec<McpServerConfig>, Error> {
    servers
        .into_iter()
        .map(|server| match server {
            schema::McpServer::Stdio(server) => super::stdio_mcp(
                server.name,
                server.command.into_inner(),
                server.args,
                server
                    .env
                    .into_iter()
                    .map(|entry| (entry.name, entry.value))
                    .collect(),
            ),
            schema::McpServer::Http(server) => Ok(super::http_mcp(
                server.name,
                server.url,
                server
                    .headers
                    .into_iter()
                    .map(|entry| (entry.name, entry.value))
                    .collect(),
            )),
            _ => Err(invalid("unsupported MCP transport")),
        })
        .collect()
}

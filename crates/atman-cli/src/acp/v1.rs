use std::{collections::HashSet, path::Path, sync::Arc};

use agent_client_protocol::{
    Agent, Client, ConnectTo, Error,
    v1::{ConnectionTo, schema},
};
use atman_rt::instance::TurnOutcome;
use atman_runtime::mcp::McpServerConfig;
use uuid::Uuid;

use super::{
    Binding, Observation, Prompt, State, approval_tool_id,
    interactions::{ApprovalChoice, PendingApproval},
    invalid,
    observation::{TextKind, ToolStatus, Update},
    replay, runtime_error, session_id,
};

pub(super) fn handlers(state: Arc<State>) -> impl ConnectTo<Client> {
    let initialization = state.clone();
    Agent
        .v1()
        .name("atman-acp-v1")
        .on_receive_request(
            async move |request: schema::InitializeRequest, responder, _| {
                initialization.forms_enabled.store(
                    super::elicitation::supports_v1(&request.client_capabilities),
                    std::sync::atomic::Ordering::Relaxed,
                );
                responder.respond(
                    schema::InitializeResponse::new(
                        agent_client_protocol::schema::ProtocolVersion::V1,
                    )
                    .agent_info(
                        schema::Implementation::new("atman", env!("CARGO_PKG_VERSION"))
                            .title("Atman"),
                    )
                    .agent_capabilities(
                        schema::AgentCapabilities::new()
                            .load_session(true)
                            .mcp_capabilities(schema::McpCapabilities::new().http(true))
                            .prompt_capabilities(schema::PromptCapabilities::new().image(true))
                            .session_capabilities(
                                schema::SessionCapabilities::new()
                                    .list(schema::SessionListCapabilities::new())
                                    .delete(schema::SessionDeleteCapabilities::new())
                                    .resume(schema::SessionResumeCapabilities::new())
                                    .close(schema::SessionCloseCapabilities::new()),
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
                            &request.cwd,
                            request.mcp_servers,
                            false,
                            &connection,
                        )
                        .await
                        .map(|binding| {
                            schema::NewSessionResponse::new(binding.session.id.to_string())
                        });
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::LoadSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let id = session_id(&request.session_id.0)?;
                            attach(
                                &state,
                                Some(id),
                                &request.cwd,
                                request.mcp_servers,
                                true,
                                &connection,
                            )
                            .await?;
                            Ok(schema::LoadSessionResponse::new())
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
                            let id = session_id(&request.session_id.0)?;
                            attach(
                                &state,
                                Some(id),
                                &request.cwd,
                                request.mcp_servers,
                                false,
                                &connection,
                            )
                            .await?;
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
                async move |request: schema::ListSessionsRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            if request.cursor.is_some() {
                                return Err(invalid("unknown session list cursor"));
                            }
                            let rows = state
                                .host
                                .list(request.cwd.as_deref())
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
                    connection.spawn(async move {
                        let result = async {
                            let binding = state.binding(session_id(&request.session_id.0)?).await?;
                            let content = content(request.prompt)?;
                            let outcome = binding
                                .prompt(
                                    binding.prompt_scope(),
                                    Uuid::now_v7(),
                                    content,
                                    true,
                                    |_| Ok(()),
                                )
                                .await;
                            let stop = match outcome {
                                Ok(TurnOutcome::Completed) => schema::StopReason::EndTurn,
                                Ok(outcome) if super::was_cancelled(outcome) => {
                                    schema::StopReason::Cancelled
                                }
                                Err(error) if error.code == super::prompt_cancelled().code => {
                                    schema::StopReason::Cancelled
                                }
                                Err(error) => return Err(error),
                                _ => return Err(runtime_error("Atman turn interrupted")),
                            };
                            Ok(schema::PromptResponse::new(stop))
                        }
                        .await;
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: schema::CancelNotification, connection| {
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
            super::elicitation::ask_v1(form_connection.clone(), form_session.clone(), schema)
        },
    );
    let connection = connection.clone();
    let mut tools = HashSet::new();
    let mut emit = move |update, history| {
        if let Some(update) = update_message(update, history, &mut tools) {
            connection
                .send_notification(schema::SessionNotification::new(session_id.clone(), update))?;
        }
        Ok(())
    };
    if history && let Err(error) = replay(&mut observation, &mut emit).await {
        state.close(binding.session.id).await?;
        return Err(error);
    }
    binding.ready();
    Ok(start_observation(binding, observation, emit))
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
    let mut fields = schema::ToolCallUpdateFields::new()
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
    fields = fields.content(vec![schema::ToolCallContent::from(approval.description())]);
    let tool = schema::ToolCallUpdate::new(approval_tool_id(&approval), fields);
    let response = connection
        .send_request(schema::RequestPermissionRequest::new(id, tool, options))
        .block_task()
        .await?;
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

fn start_observation(
    binding: Arc<Binding>,
    observation: Observation,
    emit: impl FnMut(Update, bool) -> Result<(), Error> + Send + 'static,
) -> Arc<Binding> {
    let observer_binding = binding.clone();
    tokio::spawn(async move {
        if let Err(error) = observer_binding.observe(observation, emit).await {
            eprintln!("Atman ACP observation stopped: {error}");
        }
    });
    binding
}

fn update_message(
    update: Update,
    replay: bool,
    tools: &mut HashSet<String>,
) -> Option<schema::SessionUpdate> {
    use schema::{ContentBlock, ContentChunk, SessionUpdate};
    Some(match update {
        Update::User { text, .. } if replay => {
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(text)))
        }
        Update::Text { kind, text, .. } => {
            let chunk = ContentChunk::new(ContentBlock::from(text));
            match kind {
                TextKind::Answer => SessionUpdate::AgentMessageChunk(chunk),
                TextKind::Thought => SessionUpdate::AgentThoughtChunk(chunk),
            }
        }
        Update::Tool(tool) => {
            let status = match tool.status {
                ToolStatus::Pending => schema::ToolCallStatus::Pending,
                ToolStatus::InProgress => schema::ToolCallStatus::InProgress,
                ToolStatus::Completed => schema::ToolCallStatus::Completed,
                ToolStatus::Failed => schema::ToolCallStatus::Failed,
            };
            let mut content = Vec::new();
            if let Some(output) = tool.output {
                content.push(schema::ToolCallContent::from(ContentBlock::from(output)));
            }
            if let Some(diff) = tool.diff {
                content.push(schema::ToolCallContent::from(
                    schema::Diff::new(diff.path, diff.new).old_text(diff.old),
                ));
            }
            if tools.insert(tool.id.clone()) {
                SessionUpdate::ToolCall(
                    schema::ToolCall::new(tool.id, tool.name.unwrap_or_else(|| "Tool".into()))
                        .status(status)
                        .raw_input(tool.input)
                        .content(content),
                )
            } else {
                let fields = schema::ToolCallUpdateFields::new()
                    .title(tool.name)
                    .status(status)
                    .raw_input(tool.input);
                let fields = if content.is_empty() {
                    fields
                } else {
                    fields.content(content)
                };
                SessionUpdate::ToolCallUpdate(schema::ToolCallUpdate::new(tool.id, fields))
            }
        }
        Update::Plan(plan) if plan.current => SessionUpdate::Plan(schema::Plan::new(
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
            schema::ContentBlock::Image(image) => prompt.image(image.mime_type, image.data),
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
                server.command,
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

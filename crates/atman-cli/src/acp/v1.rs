use std::{collections::HashSet, path::Path, sync::Arc};

use agent_client_protocol::{
    Agent, Client, ConnectTo, Error,
    v1::{ConnectionTo, schema},
};
use atman_rt::instance::TurnOutcome;
use atman_runtime::mcp::McpServerConfig;
use uuid::Uuid;

use crate::peer_repl::acp_host::provider_routes::Protocol;

use super::{
    Binding, Observation, Prompt, State, approval_tool_id,
    interactions::{ApprovalChoice, PendingApproval},
    invalid,
    observation::{ImageRole, TextKind, ToolStatus, Update},
    replay, runtime_error, session_id,
    settings::v1::{self as config, legacy},
};

pub(super) fn handlers(state: Arc<State>) -> impl ConnectTo<Client> {
    let initialization = state.clone();
    Agent
        .v1()
        .name("atman-acp-v1")
        .with_handler(super::owner::Router::new(state.clone()))
        .on_receive_request(
            async move |request: schema::InitializeRequest, responder, _| {
                initialization.forms_enabled.store(
                    super::elicitation::supports_v1(&request.client_capabilities),
                    std::sync::atomic::Ordering::Relaxed,
                );
                initialization.subagents_enabled.store(
                    request.client_capabilities.subagents.is_some(),
                    std::sync::atomic::Ordering::Release,
                );
                initialization.cursors_enabled.store(
                    !initialization.host.is_native()
                        && request
                            .client_capabilities
                            .session
                            .as_ref()
                            .is_some_and(|capabilities| capabilities.cursors.is_some()),
                    std::sync::atomic::Ordering::Release,
                );
                *initialization.editor_capabilities.lock().unwrap() =
                    Some(request.client_capabilities.clone());
                let native = initialization.host.is_native();
                let mut session = schema::SessionCapabilities::new()
                    .list(schema::SessionListCapabilities::new())
                    .resume(schema::SessionResumeCapabilities::new())
                    .close(schema::SessionCloseCapabilities::new());
                if !native {
                    session = session
                        .fork(schema::SessionForkCapabilities::new())
                        .delete(schema::SessionDeleteCapabilities::new());
                }
                responder.respond(
                    schema::InitializeResponse::new(
                        agent_client_protocol::schema::ProtocolVersion::V1,
                    )
                    .agent_info(
                        schema::Implementation::new("atman", env!("CARGO_PKG_VERSION"))
                            .title("Atman"),
                    )
                    .auth_methods(vec![config::auth_method()])
                    .agent_capabilities(
                        schema::AgentCapabilities::new()
                            .providers(Some(schema::ProvidersCapabilities::new()))
                            .load_session(true)
                            .mcp_capabilities(schema::McpCapabilities::new().http(!native))
                            .prompt_capabilities(
                                schema::PromptCapabilities::new().image(true).audio(true),
                            )
                            .session_capabilities(session),
                    ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |_: schema::ListProvidersRequest, responder, _| {
                    responder.respond_with_result(state.list_providers().await.map(|providers| {
                        schema::ListProvidersResponse::new(
                            providers
                                .into_iter()
                                .map(|row| {
                                    let api = match row.protocol {
                                        Protocol::OpenAi => schema::LlmProtocol::OpenAi,
                                        Protocol::Anthropic => schema::LlmProtocol::Anthropic,
                                    };
                                    let current = row.base_url.map(|url| {
                                        schema::ProviderCurrentConfig::new(api.clone(), url)
                                    });
                                    schema::ProviderInfo::new(row.id, vec![api], false, current)
                                })
                                .collect(),
                        )
                    }))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::SetProviderRequest, responder, _| {
                    let api = match request.api_type {
                        schema::LlmProtocol::OpenAi => Protocol::OpenAi,
                        schema::LlmProtocol::Anthropic => Protocol::Anthropic,
                        _ => {
                            return responder
                                .respond_with_error(invalid("unsupported provider protocol"));
                        }
                    };
                    responder.respond_with_result(
                        state
                            .set_provider(
                                request.provider_id.0.to_string(),
                                api,
                                request.base_url,
                                request.headers.into_iter().collect(),
                            )
                            .await
                            .map(|()| schema::SetProviderResponse::new()),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::DisableProviderRequest, responder, _| {
                    responder.respond_with_result(
                        state
                            .disable_provider(request.provider_id.0.to_string())
                            .await
                            .map(|()| schema::DisableProviderResponse::new()),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::AuthenticateRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        responder.respond_with_result(
                            state
                                .login(&request.method_id.0)
                                .await
                                .map(|()| schema::AuthenticateResponse::new()),
                        )
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |legacy::NewSessionRequest(request): legacy::NewSessionRequest,
                            responder,
                            connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let binding = match attach(
                            &state,
                            None,
                            &request.cwd,
                            request.mcp_servers,
                            false,
                            &connection,
                        )
                        .await
                        {
                            Ok(binding) => binding,
                            Err(error) => return responder.respond_with_error(error),
                        };
                        let snapshot = match binding.settings.snapshot(&binding.session).await {
                            Ok(snapshot) => snapshot,
                            Err(error) => return responder.respond_with_error(error),
                        };
                        responder.respond(legacy::with_models(
                            schema::NewSessionResponse::new(binding.session.id.to_string())
                                .modes(config::modes(&snapshot))
                                .config_options(config::options(&snapshot)),
                            snapshot,
                        ))?;
                        binding.ready();
                        send_commands(&connection, &binding).await
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |legacy::LoadSessionRequest(request): legacy::LoadSessionRequest,
                            responder,
                            connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let id = session_id(&request.session_id.0)?;
                            let binding = attach(
                                &state,
                                Some(id),
                                &request.cwd,
                                request.mcp_servers,
                                true,
                                &connection,
                            )
                            .await?;
                            let snapshot = binding.settings.snapshot(&binding.session).await?;
                            send_commands(&connection, &binding).await?;
                            Ok((
                                binding,
                                legacy::with_models(
                                    schema::LoadSessionResponse::new()
                                        .modes(config::modes(&snapshot))
                                        .config_options(config::options(&snapshot)),
                                    snapshot,
                                ),
                            ))
                        }
                        .await;
                        match result {
                            Ok((binding, response)) => {
                                responder.respond(response)?;
                                binding.ready();
                                Ok(())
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
                async move |legacy::ResumeSessionRequest(request): legacy::ResumeSessionRequest,
                            responder,
                            connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let id = session_id(&request.session_id.0)?;
                            let binding = attach(
                                &state,
                                Some(id),
                                &request.cwd,
                                request.mcp_servers,
                                false,
                                &connection,
                            )
                            .await?;
                            let snapshot = binding.settings.snapshot(&binding.session).await?;
                            send_commands(&connection, &binding).await?;
                            Ok((
                                binding,
                                legacy::with_models(
                                    schema::ResumeSessionResponse::new()
                                        .modes(config::modes(&snapshot))
                                        .config_options(config::options(&snapshot)),
                                    snapshot,
                                ),
                            ))
                        }
                        .await;
                        match result {
                            Ok((binding, response)) => {
                                responder.respond(response)?;
                                binding.ready();
                                Ok(())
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
                async move |legacy::ForkSessionRequest(request): legacy::ForkSessionRequest,
                            responder,
                            connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let (binding, observation) = state
                                .fork(
                                    session_id(&request.session_id.0)?,
                                    &request.cwd,
                                    mcp(request.mcp_servers)?,
                                    request.cursor_id.as_ref().map(|cursor| cursor.0.as_ref()),
                                )
                                .await?;
                            let binding =
                                attach_view(&state, binding, observation, false, &connection)
                                    .await?;
                            let snapshot = binding.settings.snapshot(&binding.session).await?;
                            let response = legacy::with_models(
                                schema::ForkSessionResponse::new(binding.session.id.to_string())
                                    .modes(config::modes(&snapshot))
                                    .config_options(config::options(&snapshot)),
                                snapshot,
                            );
                            Ok((binding, response))
                        }
                        .await;
                        match result {
                            Ok((binding, response)) => {
                                responder.respond(response)?;
                                binding.ready();
                                send_commands(&connection, &binding).await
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
                            state.check_auth()?;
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
                    let id = match session_id(&request.session_id.0) {
                        Ok(id) => id,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    state.stop_accepting(id).await;
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            state.close(id).await?;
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
                async move |request: schema::SetSessionConfigOptionRequest,
                            responder,
                            connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let binding = state.binding(session_id(&request.session_id.0)?).await?;
                            let (option, selected) = config::selection(&request)?;
                            let snapshot = binding
                                .settings
                                .set(&binding.session, option, selected)
                                .await?;
                            if option == "mode" {
                                connection.send_notification(schema::SessionNotification::new(
                                    request.session_id.clone(),
                                    schema::SessionUpdate::CurrentModeUpdate(
                                        schema::CurrentModeUpdate::new(selected.to_owned()),
                                    ),
                                ))?;
                            }
                            Ok(schema::SetSessionConfigOptionResponse::new(
                                config::options(&snapshot),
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
                async move |request: schema::SetSessionModeRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = set_legacy_selection(
                            &state,
                            &connection,
                            request.session_id,
                            "mode",
                            &request.mode_id.0,
                        )
                        .await
                        .map(|()| schema::SetSessionModeResponse::new());
                        responder.respond_with_result(result)
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: legacy::SetModelRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = set_legacy_selection(
                            &state,
                            &connection,
                            request.session_id,
                            "model",
                            &request.model_id,
                        )
                        .await
                        .map(|()| legacy::SetModelResponse {});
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
                    let id = match session_id(&request.session_id.0) {
                        Ok(id) => id,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let binding = match state.binding(id).await {
                        Ok(binding) => binding,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let super::QueuedPrompt::New(slot) =
                        binding.queue_prompt(None, responder.cancellation())
                    else {
                        unreachable!("v1 prompts do not carry idempotency keys");
                    };
                    let effort = binding.settings.prompt_effort().await;
                    connection.spawn(async move {
                        let result = async {
                            let content = content(request.prompt)?;
                            let outcome = binding
                                .prompt(&slot, Uuid::now_v7(), content, effort, |_, _| Ok(()))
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
                let id = &notification.session_id.0;
                if id.starts_with("atman-child-") {
                    let state = state.clone();
                    return connection.spawn(async move {
                        state.cancel_child(&notification.session_id.0).await
                    });
                }
                let Ok(binding) = state.binding(session_id(id)?).await else {
                    return Ok(());
                };
                let run = binding.cancel_received();
                connection.spawn(async move { binding.cancel_run(run).await })
            },
            agent_client_protocol::on_receive_notification!(),
        )
}

async fn set_legacy_selection(
    state: &State,
    connection: &ConnectionTo<Client>,
    id: schema::SessionId,
    option: &str,
    value: &str,
) -> Result<(), Error> {
    let binding = state.binding(session_id(&id.0)?).await?;
    let snapshot = binding
        .settings
        .set(&binding.session, option, value)
        .await?;
    connection.send_notification(schema::SessionNotification::new(
        id,
        schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(
            config::options(&snapshot),
        )),
    ))
}

async fn send_commands(connection: &ConnectionTo<Client>, binding: &Binding) -> Result<(), Error> {
    let commands = config::commands(&binding.session).await?;
    connection.send_notification(schema::SessionNotification::new(
        binding.session.id.to_string(),
        schema::SessionUpdate::AvailableCommandsUpdate(schema::AvailableCommandsUpdate::new(
            commands,
        )),
    ))
}

async fn attach(
    state: &State,
    id: Option<Uuid>,
    cwd: &Path,
    servers: Vec<schema::McpServer>,
    history: bool,
    connection: &ConnectionTo<Client>,
) -> Result<Arc<Binding>, Error> {
    // Only an explicit native session/new opens an existing view implicitly.
    let history = history || (id.is_none() && state.host.is_native());
    let (binding, observation) = state.attach(id, cwd, mcp(servers)?, history).await?;
    attach_view(state, binding, observation, history, connection).await
}

async fn attach_view(
    state: &State,
    binding: Arc<Binding>,
    mut observation: Observation,
    history: bool,
    connection: &ConnectionTo<Client>,
) -> Result<Arc<Binding>, Error> {
    let session_id = schema::SessionId::new(binding.session.id.to_string());
    if let Some(capabilities) = state.editor_capabilities.lock().unwrap().as_ref() {
        binding.session.set_editor_resources(
            super::editor_resources::ResourceBridge::for_capabilities(
                connection.clone(),
                session_id.clone(),
                binding.session.cwd.clone(),
                capabilities,
            ),
        );
    }
    let approval_connection = connection.clone();
    let approval_session = session_id.clone();
    binding.start_approvals(move |approval, _| {
        let connection = approval_connection.clone();
        let id = approval_session.clone();
        async move { ask_permission(connection, id, approval).await }
    });
    let form_connection = connection.clone();
    let form_session = session_id.clone();
    let forms_enabled = state
        .forms_enabled
        .load(std::sync::atomic::Ordering::Relaxed);
    binding.start_forms(forms_enabled, move |schema| {
        super::elicitation::ask_v1(form_connection.clone(), form_session.clone(), schema)
    });
    if let Some(children) = &binding.children {
        let approval = connection.clone();
        let form = connection.clone();
        children.configure_requests(super::child_requests::ChildRequests::new(
            forms_enabled,
            move |id, request| {
                ask_permission(approval.clone(), schema::SessionId::new(id), request)
            },
            move |id, request| {
                super::elicitation::ask_v1(form.clone(), schema::SessionId::new(id), request)
            },
        ));
    }
    let connection = connection.clone();
    let mut tools = HashSet::new();
    let cursors = state
        .cursors_enabled
        .load(std::sync::atomic::Ordering::Acquire);
    let output_binding = binding.clone();
    let mut emit = move |update, history| {
        if let Update::ForkCursor { anchor, cutoff } = update {
            if cursors && history {
                let id = output_binding.fork_cursor(&anchor, cutoff);
                let report = schema::CursorUpdate::new(id)
                    .capabilities(
                        schema::CursorCapabilities::new()
                            .fork(schema::CursorForkCapabilities::new()),
                    )
                    .anchor(schema::CursorAnchor::UserMessage(
                        schema::CursorMessageAnchor::new(
                            anchor,
                            schema::CursorAnchorPosition::Before,
                        ),
                    ));
                connection.send_notification(schema::SessionNotification::new(
                    session_id.clone(),
                    schema::SessionUpdate::CursorUpdate(report),
                ))?;
            }
            return Ok(());
        }
        send_observed(
            &connection,
            &session_id,
            update,
            history,
            &mut tools,
            output_binding.children.as_ref(),
        )
    };
    if history && let Err(error) = replay(&mut observation, &mut emit).await {
        state.close(binding.session.id).await?;
        return Err(error);
    }
    Ok(start_observation(binding, observation, emit))
}

fn send_observed(
    connection: &ConnectionTo<Client>,
    root: &schema::SessionId,
    update: Update,
    history: bool,
    tools: &mut HashSet<String>,
    children: Option<&super::subagents::SubagentControls>,
) -> Result<(), Error> {
    use super::subagents::ChildState;
    let (id, update) = match update {
        Update::Subagent(child) => {
            let capabilities = schema::SubagentSessionCapabilities::new().cancel(
                child
                    .can_cancel
                    .then(schema::SessionCancelCapabilities::new),
            );
            let mut report = schema::SubagentUpdate::new(child.id.clone())
                .title(child.title)
                .capabilities(capabilities);
            let state = match child.state {
                ChildState::Unknown => None,
                ChildState::Running => Some(schema::StateUpdate::Running(
                    schema::RunningStateUpdate::new(),
                )),
                ChildState::RequiresAction => Some(schema::StateUpdate::RequiresAction(
                    schema::RequiresActionStateUpdate::new(),
                )),
                ChildState::Idle(outcome) => Some(schema::StateUpdate::Idle(
                    schema::IdleStateUpdate::new().stop_reason(outcome.map(
                        |outcome| match outcome {
                            TurnOutcome::Completed => schema::IdleStopReason::EndTurn,
                            outcome if super::was_cancelled(outcome) => {
                                schema::IdleStopReason::Cancelled
                            }
                            _ => schema::IdleStopReason::Error(schema::ErrorStopReason::new()),
                        },
                    )),
                )),
            };
            if let Some(state) = state {
                report = report.state(state);
            }
            let parent = child
                .parent_id
                .map_or_else(|| root.clone(), schema::SessionId::new);
            connection.send_notification(schema::SessionNotification::new(
                parent,
                schema::SessionUpdate::SubagentUpdate(report),
            ))?;
            if let Some(children) = children {
                children.announced(&child.id);
            }
            return Ok(());
        }
        Update::SubagentEvent { id, update } => (
            schema::SessionId::new(id),
            update_message(*update, false, tools),
        ),
        update => (root.clone(), update_message(update, history, tools)),
    };
    if let Some(update) = update {
        connection.send_notification(schema::SessionNotification::new(id, update))?;
    }
    Ok(())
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
    let request = connection.send_request(schema::RequestPermissionRequest::new(id, tool, options));
    let _cancel = super::CancelPendingRequest(request.cancellation_handle());
    let response = request.block_task().await?;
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
        Update::User { id, text } if replay => SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::from(text)).message_id(schema::MessageId::new(id)),
        ),
        Update::Audio { id, source } if replay => SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::Audio(schema::AudioContent::new(
                source.data(),
                source.format().mime_type(),
            )))
            .message_id(schema::MessageId::new(id)),
        ),
        Update::Image {
            role,
            mime_type,
            data,
            ..
        } => {
            let chunk = ContentChunk::new(ContentBlock::Image(schema::ImageContent::new(
                data, mime_type,
            )));
            match role {
                ImageRole::User if replay => SessionUpdate::UserMessageChunk(chunk),
                ImageRole::Answer => SessionUpdate::AgentMessageChunk(chunk),
                _ => return None,
            }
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
            schema::ContentBlock::Audio(audio) => {
                prompt.audio(audio.mime_type.as_ref(), audio.data)?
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

use std::{path::Path, sync::Arc};

use agent_client_protocol::{
    Agent, Client, ConnectTo, Error,
    v2::{ConnectionTo, schema},
};
use atman_rt::instance::TurnOutcome;
use atman_runtime::mcp::McpServerConfig;
use uuid::Uuid;

use crate::peer_repl::acp_host::provider_routes::Protocol;

use super::{
    Binding, Prompt, State, approval_tool_id,
    interactions::{ApprovalChoice, PendingApproval},
    invalid,
    observation::{ImageRole, TextKind, ToolStatus, Update},
    replay, request_id, runtime_error, session_id,
    settings::v2 as config,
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
                initialization
                    .subagents_enabled
                    .store(true, std::sync::atomic::Ordering::Release);
                initialization.cursors_enabled.store(
                    !initialization.host.is_native(),
                    std::sync::atomic::Ordering::Release,
                );
                let mut session = schema::SessionCapabilities::new().prompt(
                    schema::PromptCapabilities::new()
                        .image(schema::PromptImageCapabilities::new())
                        .audio(schema::PromptAudioCapabilities::new()),
                );
                if !initialization.host.is_native() {
                    session = session
                        .delete(schema::SessionDeleteCapabilities::new())
                        .fork(schema::SessionForkCapabilities::new())
                        .mcp(
                            schema::McpCapabilities::new()
                                .stdio(schema::McpStdioCapabilities::new())
                                .http(schema::McpHttpCapabilities::new()),
                        );
                }
                responder.respond(
                    schema::InitializeResponse::new(
                        agent_client_protocol::schema::ProtocolVersion::V2,
                        schema::Implementation::new("atman", env!("CARGO_PKG_VERSION"))
                            .title("Atman"),
                    )
                    .capabilities(
                        schema::AgentCapabilities::new()
                            .providers(
                                initialization
                                    .supports_provider_routes()
                                    .then(schema::ProvidersCapabilities::new),
                            )
                            .session(session),
                    )
                    .auth_methods(vec![config::auth_method()]),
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
                async move |request: schema::LoginAuthRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        responder.respond_with_result(
                            state
                                .login(&request.method_id.0)
                                .await
                                .map(|()| schema::LoginAuthResponse::new()),
                        )
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |_: schema::LogoutAuthRequest, responder, connection| {
                    state
                        .auth_locked
                        .store(true, std::sync::atomic::Ordering::Release);
                    let state = state.clone();
                    connection.spawn(async move {
                        responder.respond_with_result(
                            state
                                .logout()
                                .await
                                .map(|()| schema::LogoutAuthResponse::new()),
                        )
                    })
                }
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
                                let snapshot =
                                    match binding.settings.snapshot(&binding.session).await {
                                        Ok(snapshot) => snapshot,
                                        Err(error) => return responder.respond_with_error(error),
                                    };
                                let commands = match config::commands(&binding.session).await {
                                    Ok(commands) => commands,
                                    Err(error) => return responder.respond_with_error(error),
                                };
                                responder.respond(
                                    schema::NewSessionResponse::new(id.clone())
                                        .config_options(config::options(&snapshot))
                                        .available_commands(commands),
                                )?;
                                send(&connection, &id, idle(None, binding.terminals.background()))?;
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
                async move |request: schema::ForkSessionRequest, responder, connection| {
                    let state = state.clone();
                    connection.clone().spawn(async move {
                        let result = async {
                            let (binding, observation) = state
                                .fork(
                                    session_id(&request.session_id.0)?,
                                    request.cwd.as_ref(),
                                    mcp(request.mcp_servers)?,
                                    request.cursor_id.as_ref().map(|cursor| cursor.0.as_ref()),
                                )
                                .await?;
                            let binding =
                                attach_view(&state, binding, observation, false, &connection)
                                    .await?;
                            let snapshot = binding.settings.snapshot(&binding.session).await?;
                            let commands = config::commands(&binding.session).await?;
                            let id = schema::SessionId::new(binding.session.id.to_string());
                            let response = schema::ForkSessionResponse::new(id.clone())
                                .config_options(config::options(&snapshot))
                                .available_commands(commands);
                            Ok((binding, id, response))
                        }
                        .await;
                        match result {
                            Ok((binding, id, response)) => {
                                responder.respond(response)?;
                                send(&connection, &id, idle(None, binding.terminals.background()))?;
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
                            let binding = attach(
                                &state,
                                Some(id),
                                request.cwd.as_ref(),
                                request.mcp_servers,
                                history,
                                &connection,
                            )
                            .await?;
                            let snapshot = binding.settings.snapshot(&binding.session).await?;
                            let commands = config::commands(&binding.session).await?;
                            send(
                                &connection,
                                &request.session_id,
                                idle(None, binding.terminals.background()),
                            )?;
                            Ok((
                                binding,
                                schema::ResumeSessionResponse::new()
                                    .config_options(config::options(&snapshot))
                                    .available_commands(commands),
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
                    let id = match session_id(&request.session_id.0) {
                        Ok(id) => id,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    state.stop_accepting(id).await;
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            state.delete(id).await?;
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
                    connection.spawn(async move {
                        let result = async {
                            let binding = state.binding(session_id(&request.session_id.0)?).await?;
                            let (option, selected) = config::selection(&request)?;
                            let snapshot = binding
                                .settings
                                .set(&binding.session, option, selected)
                                .await?;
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
                async move |request: schema::CancelTerminalRequest, responder, connection| {
                    let state = state.clone();
                    connection.spawn(async move {
                        let result = async {
                            let id = &request.session_id;
                            let child = super::child_session_owner(&id.0);
                            let root = child.map_or_else(|| session_id(&id.0), Ok)?;
                            let binding = state.binding(root).await?;
                            let _owner = binding
                                .session
                                .owner()
                                .retain_operation()
                                .await
                                .map_err(runtime_error)?;
                            let lifetime = binding.lifetime.clone();
                            let (terminals, child_lifetime) = if child.is_some() {
                                let route = binding
                                    .child_terminals
                                    .get(id)
                                    .ok_or_else(|| super::session_not_found(&id.0))?;
                                let (_, owner) = binding
                                    .children
                                    .as_ref()
                                    .and_then(|children| children.observe_worker(&id.0))
                                    .filter(|(worker, _)| {
                                        worker.address().session_id.0 == root && route.owns(worker)
                                    })
                                    .ok_or_else(|| super::session_not_found(&id.0))?;
                                (route.terminals.clone(), Some(owner))
                            } else {
                                (binding.terminals.clone(), None)
                            };
                            terminals
                                .cancel(&request.terminal_id, move || {
                                    !lifetime.is_cancelled()
                                        && child_lifetime.is_none_or(|owner| !owner.is_cancelled())
                                })
                                .await?;
                            Ok(schema::CancelTerminalResponse::new())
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
                    let id = match session_id(&request.session_id.0) {
                        Ok(id) => id,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let binding = match state.binding(id).await {
                        Ok(binding) => binding,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let key = request
                        .idempotency_key
                        .as_ref()
                        .map(schema::IdempotencyKey::as_str);
                    let request_id = request_id(id, key);
                    let slot = match binding
                        .queue_prompt(key.map(|_| request_id), responder.cancellation())
                    {
                        super::QueuedPrompt::New(slot) => slot,
                        super::QueuedPrompt::Retry(retry) => {
                            return connection.spawn(async move {
                                responder.respond_with_result(
                                    retry
                                        .result()
                                        .await
                                        .map(|id| schema::PromptResponse::new(id.to_string())),
                                )
                            });
                        }
                    };
                    let effort = binding.settings.prompt_effort().await;
                    connection.clone().spawn(async move {
                        let mut responder = Some(responder);
                        let result: Result<(), Error> = async {
                            let authored = request.prompt;
                            let content = content(authored.clone())?;
                            binding
                                .prompt(
                                    &slot,
                                    request_id,
                                    content,
                                    effort,
                                    |id, first_insertion| {
                                        let message_id = schema::MessageId::new(id.to_string());
                                        if first_insertion {
                                            send(
                                                &connection,
                                                &request.session_id,
                                                schema::SessionUpdate::UserMessage(
                                                    schema::UserMessage::new(message_id.clone())
                                                        .content(authored),
                                                ),
                                            )?;
                                        }
                                        responder
                                            .take()
                                            .unwrap()
                                            .respond(schema::PromptResponse::new(message_id))
                                    },
                                )
                                .await?;
                            Ok(())
                        }
                        .await;
                        if let Err(error) = &result {
                            slot.fail(error.clone());
                        }
                        match (result, responder) {
                            (Err(error), Some(responder)) => responder.respond_with_error(error),
                            (Err(_), None) if binding.lifetime.is_cancelled() => Ok(()),
                            (result, _) => result,
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: schema::CancelSessionNotification, connection| {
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

async fn attach(
    state: &State,
    id: Option<Uuid>,
    cwd: &Path,
    servers: Vec<schema::McpServer>,
    history: bool,
    connection: &ConnectionTo<Client>,
) -> Result<Arc<Binding>, Error> {
    let history = history || state.host.is_native();
    let (binding, observation) = state.attach(id, cwd, mcp(servers)?, history).await?;
    attach_view(state, binding, observation, history, connection).await
}

async fn attach_view(
    state: &State,
    binding: Arc<Binding>,
    mut observation: super::Observation,
    history: bool,
    connection: &ConnectionTo<Client>,
) -> Result<Arc<Binding>, Error> {
    let session_id = schema::SessionId::new(binding.session.id.to_string());
    let activity_connection = connection.clone();
    let activity_session = session_id.clone();
    let terminals = binding.terminals.clone();
    binding.foreground.report_to(move |activity| {
        let _ = send(
            &activity_connection,
            &activity_session,
            state_update(Some(activity), terminals.background()),
        );
    });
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
        super::elicitation::ask_v2(form_connection.clone(), form_session.clone(), schema)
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
                super::elicitation::ask_v2(form.clone(), schema::SessionId::new(id), request)
            },
        ));
    }
    let output_connection = connection.clone();
    let output_session = session_id.clone();
    let output_binding = binding.clone();
    let mut emit = move |update, history| {
        if let Update::ForkCursor { anchor, cutoff } = update {
            if output_binding.session.is_native() {
                return Ok(());
            }
            let id = output_binding.fork_cursor(&anchor, cutoff);
            let report = schema::CursorUpdate::new(id)
                .capabilities(
                    schema::CursorCapabilities::new().fork(schema::CursorForkCapabilities::new()),
                )
                .anchor(schema::CursorAnchor::UserMessage(
                    schema::CursorMessageAnchor::new(anchor, schema::CursorAnchorPosition::Before),
                ));
            return send(
                &output_connection,
                &output_session,
                schema::SessionUpdate::CursorUpdate(report),
            );
        }
        send_observed(
            &output_connection,
            &output_session,
            update,
            history,
            &output_binding,
        )
    };
    if history && let Err(error) = replay(&mut observation, &mut emit).await {
        state.close(binding.session.id).await?;
        return Err(error);
    }
    let observer_binding = binding.clone();
    tokio::spawn(async move {
        if let Err(error) = observer_binding.observe(observation, emit).await {
            eprintln!("Atman ACP observation stopped: {error}");
        }
    });
    let terminal_binding = binding.clone();
    let connection = connection.clone();
    tokio::spawn(async move {
        use super::terminals::TerminalEvent;
        if terminal_binding.wait_ready().await {
            let terminals = &terminal_binding.terminals;
            let result = terminals
                .observe(
                    terminal_binding.lifetime.clone(),
                    None,
                    |event| match event {
                        TerminalEvent::Update(update) => send(&connection, &session_id, *update),
                        TerminalEvent::BackgroundChanged => {
                            terminal_binding.foreground.with_activity(|activity| {
                                send(
                                    &connection,
                                    &session_id,
                                    state_update(activity, terminals.background()),
                                )
                            })
                        }
                    },
                )
                .await;
            if let Err(error) = result {
                eprintln!("Atman ACP terminal observation stopped: {error}");
            }
        }
    });
    Ok(binding)
}

fn observe_child_terminals(
    connection: &ConnectionTo<Client>,
    binding: &Binding,
    id: &schema::SessionId,
    initial: Option<schema::StateUpdate>,
) -> Option<Arc<super::terminals::ChildTerminalRoute>> {
    use super::terminals::TerminalEvent;

    let (worker, owner) = binding.children.as_ref()?.observe_worker(&id.0)?;
    let directory = &binding.child_terminals;
    if let Some(route) = directory.attach(id, &worker, owner, initial) {
        let directory = directory.clone();
        let connection = connection.clone();
        let lifetime = binding.lifetime.clone();
        let mut ready = binding.ready.subscribe();
        let id = id.clone();
        tokio::spawn(async move {
            let ready = tokio::select! {
                _ = lifetime.cancelled() => false,
                result = ready.wait_for(|ready| *ready) => result.is_ok(),
            };
            if ready {
                let result = route
                    .terminals
                    .observe(lifetime, Some(route.owner.clone()), |event| match event {
                        TerminalEvent::Update(update) => {
                            directory.with_current(&id, &route, || send(&connection, &id, *update))
                        }
                        TerminalEvent::BackgroundChanged => {
                            directory.with_current(&id, &route, || {
                                route.report_background(|state| {
                                    send(
                                        &connection,
                                        &id,
                                        schema::SessionUpdate::StateUpdate(state),
                                    )
                                })
                            })
                        }
                    })
                    .await;
                if let Err(error) = result {
                    eprintln!("Atman ACP child {id} terminal observation stopped: {error}");
                }
            }
            directory.retire(&id, &route);
        });
    }
    directory.get(id)
}

fn send_observed(
    connection: &ConnectionTo<Client>,
    root: &schema::SessionId,
    update: Update,
    history: bool,
    binding: &Binding,
) -> Result<(), Error> {
    use super::subagents::ChildState;
    match update {
        Update::Subagent(child) => {
            let id = schema::SessionId::new(child.id.clone());
            let parent = child
                .parent_id
                .map_or_else(|| root.clone(), schema::SessionId::new);
            let report = schema::SubagentUpdate::new(id.clone())
                .title(child.title)
                .capabilities(
                    schema::SubagentSessionCapabilities::new().cancel(
                        child
                            .can_cancel
                            .then(schema::SessionCancelCapabilities::new),
                    ),
                );
            let state = match child.state {
                ChildState::Unknown => None,
                ChildState::Running => Some(schema::StateUpdate::Running(
                    schema::RunningStateUpdate::new().background(Vec::new()),
                )),
                ChildState::RequiresAction => Some(schema::StateUpdate::RequiresAction(
                    schema::RequiresActionStateUpdate::new().background(Vec::new()),
                )),
                ChildState::Idle(outcome) => Some(schema::StateUpdate::Idle(
                    schema::IdleStateUpdate::new()
                        .stop_reason(outcome.map(stop_reason))
                        .background(Vec::new()),
                )),
            };
            let emit = |state: Option<schema::StateUpdate>| {
                let report = if let Some(state) = &state {
                    report.state(state.clone())
                } else {
                    report
                };
                send(
                    connection,
                    &parent,
                    schema::SessionUpdate::SubagentUpdate(report),
                )?;
                if let Some(state) = state {
                    send(connection, &id, schema::SessionUpdate::StateUpdate(state))?;
                }
                Ok(())
            };
            let route = observe_child_terminals(connection, binding, &id, state.clone());
            if let Some(route) = &route {
                route.report_state(state.clone(), emit)?;
            } else {
                emit(state.clone())?;
            }
            if let Some(children) = &binding.children {
                children.announced(&child.id);
                if route.is_none() {
                    observe_child_terminals(connection, binding, &id, state);
                }
            }
        }
        Update::SubagentEvent { id, update } => {
            if !matches!(*update, Update::Completed(_))
                && let Some(update) = update_message(*update, false)
            {
                let id = schema::SessionId::new(id);
                match (
                    observe_child_terminals(connection, binding, &id, None),
                    update,
                ) {
                    (Some(route), schema::SessionUpdate::ToolCallUpdate(update)) => route
                        .terminals
                        .report_tool_update(update, |wire| send(connection, &id, wire))?,
                    (_, update) => send(connection, &id, update)?,
                }
            }
        }
        Update::Completed(completion) if !history => send(
            connection,
            root,
            schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
                schema::IdleStateUpdate::new()
                    .stop_reason(stop_reason(completion.outcome))
                    .background(binding.terminals.background()),
            )),
        )?,
        update => match update_message(update, history) {
            Some(schema::SessionUpdate::ToolCallUpdate(update)) => binding
                .terminals
                .report_tool_update(update, |wire| send(connection, root, wire))?,
            Some(update) => send(connection, root, update)?,
            None => {}
        },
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
    let request = connection.send_request(request);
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

fn send(
    connection: &ConnectionTo<Client>,
    id: &schema::SessionId,
    update: schema::SessionUpdate,
) -> Result<(), Error> {
    connection.send_notification(schema::UpdateSessionNotification::new(id.clone(), update))
}

fn idle(
    reason: Option<schema::StopReason>,
    background: Vec<schema::BackgroundWork>,
) -> schema::SessionUpdate {
    schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
        schema::IdleStateUpdate::new()
            .stop_reason(reason)
            .background(background),
    ))
}

fn state_update(
    activity: Option<super::foreground::Activity>,
    background: Vec<schema::BackgroundWork>,
) -> schema::SessionUpdate {
    use super::foreground::Activity;
    schema::SessionUpdate::StateUpdate(match activity {
        Some(Activity::Running) => {
            schema::StateUpdate::Running(schema::RunningStateUpdate::new().background(background))
        }
        Some(Activity::RequiresAction) => schema::StateUpdate::RequiresAction(
            schema::RequiresActionStateUpdate::new().background(background),
        ),
        None => schema::StateUpdate::Idle(schema::IdleStateUpdate::new().background(background)),
    })
}

fn stop_reason(outcome: TurnOutcome) -> schema::StopReason {
    match outcome {
        TurnOutcome::Completed => schema::StopReason::EndTurn,
        outcome if super::was_cancelled(outcome) => schema::StopReason::Cancelled,
        _ => schema::StopReason::Error(schema::ErrorStopReason::new()),
    }
}

fn update_message(update: Update, replay: bool) -> Option<schema::SessionUpdate> {
    use schema::{ContentBlock, ContentChunk, SessionUpdate};
    Some(match update {
        Update::User { id, text } if replay => SessionUpdate::UserMessage(
            schema::UserMessage::new(id).content(vec![ContentBlock::from(text)]),
        ),
        Update::Audio { id, source } if replay => {
            SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::Audio(schema::AudioContent::new(
                    source.data(),
                    source.format().mime_type(),
                )),
                id,
            ))
        }
        Update::Image {
            id,
            role,
            mime_type,
            data,
        } => {
            let chunk = ContentChunk::new(
                ContentBlock::Image(schema::ImageContent::new(data, mime_type)),
                id,
            );
            match role {
                ImageRole::User if replay => SessionUpdate::UserMessageChunk(chunk),
                ImageRole::Answer => SessionUpdate::AgentMessageChunk(chunk),
                _ => return None,
            }
        }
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

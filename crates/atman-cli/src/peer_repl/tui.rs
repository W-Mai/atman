//! Interactive controls for a persistent view. Durable acceptance precedes every input ACK.

use super::*;
pub(super) mod browse;
mod controls;
mod conversation_history;
use atman_runtime::user_input::preferences::PreferenceEdit;
use controls::spawn_navigation;
pub(crate) mod directory;
mod interactions;
mod new_session;
mod project_picker;
mod question;
mod session_choices;
pub(crate) mod workspaces;
use atman_tui::{
    TuiCommand, TuiControl, TuiHandle, TuiSubmission,
    control::{BoundControl, ControlReplies, ViewAddress, ViewBinding},
};

impl Attachment {
    pub(super) async fn continued_session(
        &self,
    ) -> Result<Option<atman_runtime::flow_store::FlowRef>> {
        let Some(source) = self.session.historical_origin().await? else {
            return Ok(None);
        };
        // Indexed recovery retains no original Session directory to delete.
        let root = self
            .data_root
            .canonicalize()
            .unwrap_or_else(|_| self.data_root.clone());
        if source
            .source
            .path
            .starts_with(root.join("runtime-v1/.index-recovery"))
        {
            return Ok(None);
        }
        let id = self.session.id();
        Ok(Some(atman_runtime::flow_store::FlowRef {
            session_id: id.into(),
            instance_id: atman_rt::FlowInstanceId(id.into()),
        }))
    }

    pub(super) async fn interact_tui(
        mut self,
        scopes: Arc<scopes::Scopes>,
        terminal: atman_tui::InheritedTerminal,
        notifications: Vec<atman_runtime::notify::Notification>,
    ) -> Result<Option<ExitSession>> {
        let catalog = self.session.snapshot().await?;
        let worker = self
            .session
            .open_flow(
                catalog
                    .catalog
                    .default_flow
                    .context("session has no default flow")?,
            )
            .await?;
        self = self.for_worker(&worker).await?;
        let forms = scopes
            .prompts
            .tui_forms()
            .context("TUI forms are unavailable")?;
        self.executor.tool_ctx.prompt_resolver = Some(Arc::new(
            atman_runtime::rendezvous::FormPromptResolver::new(forms.clone()),
        ));
        let (controls, input) = mpsc::unbounded_channel();
        let (mut handle, service, _) = self
            .prepare_tui_view(&worker, controls.clone(), &forms)
            .await?;
        handle.onboarding_recommended =
            self.config.models().is_first_run(&self.config.load_auth()?);
        scopes.welcome(&self, &mut handle).await;
        Workspace {
            scopes,
            controls,
            input,
            handle,
            service: Some(service),
        }
        .run(Some(terminal), notifications)
        .await
    }

    async fn prepare_tui_view(
        &self,
        worker: &FlowWorker,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: &Arc<atman_runtime::session::FormRegistry>,
    ) -> Result<(TuiHandle, ViewServices, mpsc::UnboundedSender<TuiCommand>)> {
        ensure!(
            worker.address().session_id == self.session.id().into(),
            "view and Session scope differ"
        );
        ensure!(
            worker.project().await? == self.project,
            "view and execution project differ"
        );
        worker
            .context()
            .bind_model_registry(self.config.models().clone())?;
        let binding = ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: worker.address().clone().into(),
        };
        let mut handle =
            TuiHandle::from_flow(worker, binding.clone(), controls, self.config.clone()).await?;
        let question = question::restore(self, worker).await?;
        handle.quick_ask = question.as_ref().map(|service| service.question.clone());
        if question.is_none() {
            self.session.refresh_input_preferences().await?;
            let preferences = self.session.subscribe_input_preferences();
            handle.trust = preferences.borrow().trust.clone();
            handle.input_preferences = Some(preferences);
        } else {
            handle.trust = worker.context().trust_config();
        }
        handle.session_id = self.session.id().to_string();
        let mut names = self.session.subscribe_title();
        handle.session_name = names.borrow_and_update().clone();
        handle.session_name_rx = Some(names);
        let continuation = self.continued_session().await;
        handle.project_root = self
            .project
            .as_ref()
            .map(|project| project.root().display().to_string());
        handle.observe_native_forms(worker, forms);
        let (commands, command_rx) = mpsc::unbounded_channel();
        handle.cmd_rx = Some(command_rx);
        match continuation {
            Ok(owner) => handle.continued_session = owner,
            Err(error) => {
                let _ = commands.send(TuiCommand::Toast {
                    message: format!("Old session cleanup unavailable: {error:#}"),
                    level: atman_tui::app::NoteLevel::Warn,
                });
            }
        }
        let panels = crate::tui_panels::PanelServices::for_scope(
            worker.context(),
            self.executor.clone(),
            commands.clone(),
            vec![],
            self.config.clone(),
            self.project.clone(),
        )?;
        // Main and floating conversations attach the same retained session schedulers.
        // Subscribe the view first so any newly admitted work is observed normally.
        for message in self.restore_scheduling().await? {
            let _ = commands.send(TuiCommand::Toast {
                message,
                level: atman_tui::app::NoteLevel::Error,
            });
        }
        Ok((
            handle,
            ViewServices {
                question,
                new_session: None,
                planning: None,
                historical_directory: None,
                binding,
                project: self
                    .project
                    .as_ref()
                    .map(|project| project.root().to_owned()),
                commands: commands.clone(),
                execution: Some(ExecutionServices {
                    scope: self.clone(),
                    worker: worker.clone(),
                    controls: controls::Controls::start(
                        self.clone(),
                        worker.clone(),
                        panels,
                        forms.clone(),
                        commands.clone(),
                    ),
                }),
            },
            commands,
        ))
    }

    async fn submit_tui(
        &self,
        worker: &FlowWorker,
        request: Uuid,
        mut submission: TuiSubmission,
        expected_head: Option<atman_runtime::flow_store::branches::HistoryHead>,
    ) -> Result<()> {
        let authored = submission
            .presentation
            .as_ref()
            .map_or(submission.text.as_str(), |value| value.prompt.as_str());
        let (delivery, body) = submission
            .intervention()
            .unwrap_or((DeliveryMode::NextTurn, ""));
        if delivery != DeliveryMode::NextTurn {
            anyhow::ensure!(
                !body.trim().is_empty()
                    || (delivery == DeliveryMode::AtBoundary
                        && (!submission.images.is_empty()
                            || submission
                                .presentation
                                .as_ref()
                                .is_some_and(|value| value.quote.is_some()))),
                "enter the interjection text"
            );
            let skipped = authored.len() - body.len();
            let body = body.to_owned();
            if let Some(presentation) = &mut submission.presentation {
                presentation.prompt = body;
                for offset in &mut presentation.image_offsets {
                    *offset = offset.and_then(|offset| offset.checked_sub(skipped));
                }
                submission.text = presentation.model_text();
            } else {
                submission.text = body;
            }
        }
        let mut invocation = BTreeMap::new();
        if delivery == DeliveryMode::NextTurn
            && let Some(reasoning) = submission.reasoning
        {
            invocation.insert("effort".into(), reasoning.to_string().into());
        }
        self.human_input_service(worker)
            .submit(
                LocalOperator::NATIVE,
                atman_runtime::user_input::HumanInputRequest {
                    request_id: request,
                    content: UserContent {
                        audio: Vec::new(),
                        text: submission.text,
                        images: submission.images,
                        presentation: submission.presentation,
                    },
                    invocation,
                    delivery,
                    expected_head,
                },
            )
            .await
            .map(|_| ())
    }

    async fn preview_interact_tui(
        &self,
        worker: &FlowWorker,
        request: Uuid,
        interaction: atman_tui::TuiPreviewInteraction,
    ) -> Result<()> {
        use atman_runtime::preview_store::{
            MAX_PREVIEW_INTERACTION_PAYLOAD_BYTES, PreviewInteractionDelivery, PreviewStore,
            PreviewStoreErrorKind, build_preview_interaction_content,
            derive_preview_interaction_request_id, extract_block_controls,
            validate_preview_interaction,
        };

        let action = interaction.action.trim();
        ensure!(
            !action.is_empty() && action.len() <= 64,
            "invalid preview action"
        );
        ensure!(
            interaction.payload.is_object(),
            "Preview interaction payload must be a JSON object"
        );
        let encoded_len = serde_json::to_vec(&interaction.payload)?.len();
        ensure!(
            encoded_len <= MAX_PREVIEW_INTERACTION_PAYLOAD_BYTES,
            "Preview interaction payload exceeds 64 KiB limit"
        );

        let project_id = interaction
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let block_id = interaction
            .block_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let stored = if let (Some(pid), Some(bid)) = (project_id.clone(), block_id.clone()) {
            let data_root = self.data_root.clone();
            let topic_id = interaction.topic_id.clone();
            tokio::task::spawn_blocking(move || {
                match PreviewStore::from_data_dir(data_root).read_block(&pid, &topic_id, &bid) {
                    Ok(found) => Ok(found),
                    Err(err) if err.kind == PreviewStoreErrorKind::NotFound => Ok(None),
                    Err(err) => Err(anyhow::anyhow!(err.message)),
                }
            })
            .await
            .map_err(|error| anyhow::anyhow!("preview store task failed: {error}"))??
        } else {
            None
        };

        let (topic_title, delivery_pref) = if let Some((topic, block)) = stored {
            let controls = extract_block_controls(&block.payload);
            let delivery_pref =
                validate_preview_interaction(&controls, action, &interaction.payload)
                    .map_err(|error| anyhow::anyhow!(error.message))?;
            (topic.title, delivery_pref)
        } else {
            let title = if interaction.title.trim().is_empty() {
                interaction.topic_id.clone()
            } else {
                interaction.title.clone()
            };
            (title, interaction.delivery)
        };

        let flow = worker.address();
        let scope_id = block_id.as_deref().unwrap_or(interaction.topic_id.as_str());
        let delivery_request_id = derive_preview_interaction_request_id(
            flow.session_id.0,
            flow.instance_id.0.0,
            scope_id,
            request,
        );
        let delivery_mode = match delivery_pref {
            PreviewInteractionDelivery::NextTurn => DeliveryMode::NextTurn,
            PreviewInteractionDelivery::AtBoundary => DeliveryMode::AtBoundary,
        };
        let content = build_preview_interaction_content(
            project_id.as_deref(),
            &interaction.topic_id,
            &topic_title,
            block_id.as_deref(),
            request,
            action,
            interaction.payload,
        );
        let delivery = atman_runtime::flow_store::inbox::DeliveryRequest {
            expected_head: None,
            request_id: delivery_request_id,
            sender: SenderIdentity::Host(self.host.generation()),
            recipient: flow.clone(),
            delivery: delivery_mode,
            cause: None,
            correlation: None,
            scope: None,
            payload: InboxPayload::Internal {
                kind: "preview_interaction".into(),
                content,
            },
        };
        worker.accept_input(delivery, |_| Ok(())).await?;

        // Wakeup is best-effort after durable acceptance: failures here must not turn an
        // already-accepted preview interaction into an error receipt.
        let _: Result<()> = async {
            if matches!(
                worker.state().await?.state(),
                atman_rt::InstanceState::Open(_)
            ) {
                let snapshot = self.session.snapshot().await?;
                let dormant_retained = snapshot
                    .catalog
                    .flows
                    .iter()
                    .find(|row| row.id == worker.address().instance_id)
                    .is_some_and(|row| row.retention.is_some() && row.retention_resume.is_none());
                if !dormant_retained {
                    let _ = self.bind(worker).await;
                }
            }
            Ok(())
        }
        .await;
        Ok(())
    }

    async fn switch_input_model(
        &self,
        context: &atman_runtime::Session,
        model: &str,
    ) -> Result<String, String> {
        let model =
            crate::resolve_smart_model(&self.config, &self.executor.providers, context, model)?;
        self.session
            .set_input_preference(PreferenceEdit::Model(model.clone()))
            .await
            .map_err(|error| error.to_string())?;
        context.set_current_model(model.clone());
        Ok(model)
    }

    async fn tui_control(
        &self,
        worker: &FlowWorker,
        request: Uuid,
        command: TuiControl,
        replies: &ControlReplies,
        forms: &Arc<atman_runtime::session::FormRegistry>,
    ) -> Result<()> {
        let context = worker.context();
        let expected_head = replies.history_head().cloned();
        match command {
            TuiControl::ConversationHistory(command) => {
                conversation_history::dispatch(worker, command, replies).await;
            }
            TuiControl::Submit(submission) => {
                if let Some(command) = submission.control_command()
                    && let Some(command) =
                        atman_runtime::meta_commands::AttachmentCommand::from_line(command)
                {
                    let result = async {
                        let command = command.map_err(anyhow::Error::msg)?;
                        let atman_runtime::meta_commands::AttachmentCommand::Add(path) = command
                        else {
                            bail!(
                                "attachment lists and clearing belong to the requesting composer"
                            );
                        };
                        let record = worker.launch_record().await?;
                        self.import_image(worker, record.as_ref(), Path::new(path))
                    }
                    .await;
                    let _ = replies.send(TuiCommand::AttachmentImported {
                        result: result.map_err(|error| format!("{error:#}")),
                    });
                    return Ok(());
                }
                let result = if let Some(command) = submission.control_command() {
                    let command = command.trim();
                    let (name, argument) = command
                        .split_once(char::is_whitespace)
                        .unwrap_or((command, ""));
                    let result = match name {
                        ":sidebar" => crate::sidebar_mode(argument).map(|mode| {
                            if let Some(mode) = mode {
                                let _ = replies.send(TuiCommand::SetSidebar(mode));
                                "Sidebar updated".into()
                            } else {
                                "Use :sidebar on | off".into()
                            }
                        }),
                        ":copy" => {
                            crate::copy_payload(argument, &context.messages_full()).map(|text| {
                                if let Some(text) = text {
                                    let _ = replies.send(TuiCommand::CopyText(text));
                                    String::new()
                                } else {
                                    "Nothing to copy".into()
                                }
                            })
                        }
                        _ => {
                            self.command_with_request(worker, command, request, expected_head)
                                .await
                        }
                    };
                    result.map(|message| {
                        if !message.is_empty() {
                            let _ = replies.send(TuiCommand::Toast {
                                message,
                                level: atman_tui::app::NoteLevel::Info,
                            });
                        }
                    })
                } else {
                    self.submit_tui(worker, request, submission, expected_head)
                        .await
                };
                let _ = replies.send(TuiCommand::SubmissionResult {
                    result: result.map_err(|error| format!("{error:#}")),
                });
            }
            TuiControl::PreviewInteract(interaction) => {
                let result = self
                    .preview_interact_tui(worker, request, *interaction)
                    .await;
                let _ = replies.send(TuiCommand::SubmissionResult {
                    result: result.map_err(|error| format!("{error:#}")),
                });
            }
            TuiControl::EditInbox(edit) => {
                let request_id = edit.id;
                let result = worker
                    .edit_input(*edit, |edit| {
                        if edit.sender == SenderIdentity::User(USER) {
                            Ok(())
                        } else {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "input belongs to another user",
                            ))
                        }
                    })
                    .await
                    .map_err(|error| error.to_string());
                let _ = replies.send(TuiCommand::InboxEdited { request_id, result });
            }
            TuiControl::GoalControl {
                request_id,
                target,
                goal_id,
                revision,
                action,
            } => {
                let result = async {
                    ensure!(
                        target.is_none(),
                        "select the destination flow before changing its goal"
                    );
                    let expected = match (goal_id, revision) {
                        (Some(id), Some(revision)) => Some(GoalVersion { id, revision }),
                        (None, None) => None,
                        _ => bail!("incomplete goal revision"),
                    };
                    use atman_runtime::goal::GoalAction;
                    let edit = match action {
                        GoalAction::Pause => GoalEdit::Pause {
                            actor: GoalActor::User,
                            reason: GoalPauseReason::UserRequested,
                            summary: String::new(),
                        },
                        GoalAction::Resume => GoalEdit::Resume {
                            actor: GoalActor::User,
                        },
                        GoalAction::Set { text } => GoalEdit::Set {
                            text,
                            replace_completed: false,
                        },
                        GoalAction::Create { text } => GoalEdit::Create { text },
                        GoalAction::Clear => GoalEdit::Clear,
                    };
                    let start_turn = matches!(edit, GoalEdit::Resume { .. });
                    if start_turn {
                        self.bind(worker).await?;
                    }
                    worker
                        .edit_operator_goal(
                            LocalOperator::NATIVE,
                            GoalRequest {
                                expected_head,
                                id: request,
                                sender: SenderIdentity::User(USER),
                                expected,
                                edit,
                                start_turn,
                            },
                            |_| Ok(()),
                        )
                        .await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await
                .map_err(|error| format!("{error:#}"));
                if let Some(request_id) = request_id {
                    let _ = replies.send(TuiCommand::GoalSaved { request_id, result });
                } else {
                    result.map_err(anyhow::Error::msg)?;
                }
            }
            TuiControl::CancelFlow | TuiControl::HardStop => {
                worker
                    .control(
                        atman_runtime::flow_store::control::ControlRequest {
                            id: request,
                            sender: SenderIdentity::User(USER),
                            target: worker.address().clone(),
                            expected_revision: worker.state().await?.revision(),
                            pause_key: Uuid::from_bytes(*b"atman-user-pause").into(),
                            action: PeerControl::CancelTurn,
                        },
                        |_| Ok(()),
                    )
                    .await?;
            }
            TuiControl::FormSubmit {
                request_id,
                form_id,
                submission,
            } => {
                let result = if forms.owns_form(&form_id, &context.deferred_form_inbox()) {
                    forms
                        .submit(&form_id, submission)
                        .await
                        .map_err(|error| error.to_string())
                } else {
                    Err("Form is no longer pending in this flow".into())
                };
                let _ = replies.send(TuiCommand::FormSubmissionResult {
                    request_id,
                    form_id,
                    result,
                });
            }
            TuiControl::CancelOwnWatcher { id } => {
                let cancelled_mesh = if let Some(session_dir) = worker.session_storage_dir() {
                    atman_runtime::remote_host::cancel_remote_mesh_watcher_async(
                        session_dir,
                        worker.address().instance_id.0.0,
                        id,
                    )
                    .await
                } else {
                    false
                };
                let result = if cancelled_mesh {
                    Ok(())
                } else {
                    worker
                        .unwatch(id, |_| Ok(()))
                        .await
                        .map(drop)
                        .map_err(|error| error.to_string())
                };
                let _ = replies.send(TuiCommand::TimerCancelResult { id, result });
            }
            TuiControl::CancelTimer { id } => {
                // Timers belong to the viewing flow; the operator needs no turn lease to cancel one.
                let result = worker
                    .cancel_timer(id, |_| Ok(()))
                    .await
                    .map(drop)
                    .map_err(|error| error.to_string());
                let _ = replies.send(TuiCommand::TimerCancelResult { id, result });
            }
            TuiControl::ResolvePermission(request) => {
                let id = request.id;
                let retained = context.clone();
                let command = context
                    .apply_instance_effect(move || {
                        crate::tui_panels::resolve_permission(
                            &retained,
                            request,
                            Some(USER.to_string()),
                        )
                    })
                    .await
                    .unwrap_or_else(|error| TuiCommand::PermissionDecisionResult {
                        id,
                        result: Err(error.to_string()),
                    });
                let _ = replies.send(command);
            }
            TuiControl::SwitchModel { request_id, model } => {
                let result = self.switch_input_model(&context, &model).await;
                let _ = replies.send(TuiCommand::ModelSwitchResult {
                    request_id,
                    model,
                    result,
                });
            }
            TuiControl::SetInputPreference(edit) => {
                let result = match edit {
                    PreferenceEdit::Model(model) => {
                        self.switch_input_model(&context, &model).await.map(drop)
                    }
                    edit => self
                        .session
                        .set_input_preference(edit)
                        .await
                        .map_err(|error| error.to_string()),
                };
                let _ = replies.send(TuiCommand::InputPreferenceResult(result));
            }
            TuiControl::RefreshInputPreferences => {
                let result = self
                    .session
                    .refresh_input_preferences()
                    .await
                    .map_err(|error| error.to_string());
                let _ = replies.send(TuiCommand::InputPreferenceResult(result));
            }
            TuiControl::UpdateTrust(mut trust) => {
                trust.theme = context.trust_config().theme;
                let result = context
                    .update_trust(trust, |trust| {
                        self.config
                            .set_trust_config(trust)
                            .map_err(std::io::Error::other)
                    })
                    .map(|_| context.trust_config())
                    .map_err(|error| error.to_string());
                let _ = replies.send(TuiCommand::TrustUpdateResult(result));
            }
            TuiControl::TermResize { handle, rows, cols } => {
                use atman_rt::Value;
                use atman_runtime::tool::{Tool, ToolArgs, ToolCtx};
                ensure!(rows > 0 && cols > 0, "terminal dimensions must be positive");
                let ctx = ToolCtx::new()
                    .with_session_id(context.id().to_string())
                    .with_term_registry(worker.resources().terminals().clone());
                atman_runtime::tools::term::TermResize
                    .call(
                        ToolArgs {
                            positional: vec![],
                            named: vec![
                                ("handle".into(), Value::Str(handle)),
                                ("rows".into(), Value::Int(i64::from(rows))),
                                ("cols".into(), Value::Int(i64::from(cols))),
                                ("wait_ms".into(), Value::Int(0)),
                            ],
                        },
                        &ctx,
                    )
                    .await?;
            }
            TuiControl::CompactReviewAccept { review_id, edited } => {
                context.compact_reviews().decide(
                    &review_id,
                    edited.map_or(
                        atman_runtime::CompactReviewDecision::AcceptAsIs,
                        |summary| atman_runtime::CompactReviewDecision::AcceptEdited { summary },
                    ),
                );
            }
            TuiControl::CompactReviewReject { review_id } => {
                context
                    .compact_reviews()
                    .decide(&review_id, atman_runtime::CompactReviewDecision::Reject);
            }
            _ => bail!("This control is not available for persistent flows"),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ExitSession {
    Local(Uuid),
    Remote { alias: String, session: Uuid },
}

pub(super) async fn interact_remote(
    scopes: Arc<scopes::Scopes>,
    alias: &str,
    requested: Option<Uuid>,
) -> Result<Option<ExitSession>> {
    let (controls, input) = mpsc::unbounded_channel();
    let (updates, receiver) = mpsc::unbounded_channel();
    let (mut handle, service) = match crate::remote_tui::attach(
        alias,
        requested,
        None,
        None,
        controls.clone(),
    )
    .await
    {
        Ok(handle) => {
            crate::remote_tui::discover_projects(updates.clone());
            (handle, None)
        }
        Err(error) => {
            let handle = TuiHandle::from_projects(alias, controls.clone());
            let binding = handle
                .control_tx
                .as_ref()
                .and_then(|tx| tx.binding())
                .expect("Projects binding")
                .clone();
            let rendered = format!("{error:#}");
            let (message, level) = if rendered.contains("No Sessions are available on ") {
                (
                    format!(
                        "Connected to {alias} — no Sessions yet; use '+ New session on {alias}' in the sidebar"
                    ),
                    atman_tui::app::NoteLevel::Info,
                )
            } else {
                (
                    format!("{alias}: {rendered}"),
                    atman_tui::app::NoteLevel::Error,
                )
            };
            let _ = updates.send(TuiCommand::Toast { message, level });
            crate::remote_tui::discover_projects(updates.clone());
            (
                handle,
                Some(ViewServices {
                    question: None,
                    new_session: None,
                    planning: None,
                    historical_directory: None,
                    binding,
                    project: None,
                    commands: updates,
                    execution: None,
                }),
            )
        }
    };
    handle.cmd_rx = Some(receiver);
    Workspace {
        scopes,
        controls,
        input,
        handle,
        service,
    }
    .run(None, Vec::new())
    .await
}

pub(super) async fn interact_archive(
    archive: ArchivedSelection,
    scopes: Arc<scopes::Scopes>,
    terminal: atman_tui::InheritedTerminal,
    notifications: Vec<atman_runtime::notify::Notification>,
) -> Result<Option<ExitSession>> {
    let (controls, input) = mpsc::unbounded_channel();
    let (handle, service) = archive_attachment(archive, controls.clone())?;
    Workspace {
        scopes,
        controls,
        input,
        handle,
        service: Some(service),
    }
    .run(Some(terminal), notifications)
    .await
}

fn archive_attachment(
    archive: ArchivedSelection,
    controls: mpsc::UnboundedSender<BoundControl>,
) -> Result<(TuiHandle, ViewServices)> {
    let ArchivedSelection {
        view,
        title,
        project,
    } = archive;
    let binding = ViewBinding {
        view_id: Uuid::now_v7(),
        revision: 1,
        flow: view.transcript().flow().clone().into(),
    };
    let mut handle = TuiHandle::from_archive(
        view,
        binding.clone(),
        controls,
        title,
        project
            .as_ref()
            .map(|project| project.root().display().to_string()),
    )?;
    let (commands, rx) = mpsc::unbounded_channel();
    handle.cmd_rx = Some(rx);
    Ok((
        handle,
        ViewServices {
            question: None,
            new_session: None,
            planning: None,
            historical_directory: project.as_ref().map(|project| project.root().to_owned()),
            binding,
            project: project.as_ref().map(|project| project.root().to_owned()),
            commands,
            execution: None,
        },
    ))
}

pub(super) async fn interact_legacy(
    view: LegacyFlowView,
    meta: Option<atman_runtime::session_meta::SessionMeta>,
    scopes: Arc<scopes::Scopes>,
    terminal: atman_tui::InheritedTerminal,
    notifications: Vec<atman_runtime::notify::Notification>,
) -> Result<Option<ExitSession>> {
    let (controls, input) = mpsc::unbounded_channel();
    let (handle, service) = legacy_attachment(view, meta, controls.clone())?;
    Workspace {
        scopes,
        controls,
        input,
        handle,
        service: Some(service),
    }
    .run(Some(terminal), notifications)
    .await
}

fn legacy_attachment(
    view: LegacyFlowView,
    meta: Option<atman_runtime::session_meta::SessionMeta>,
    controls: mpsc::UnboundedSender<BoundControl>,
) -> Result<(TuiHandle, ViewServices)> {
    let project = meta.as_ref().and_then(|meta| meta.project_root.clone());
    let historical_directory = meta
        .as_ref()
        .and_then(|meta| meta.start_path.clone())
        .or_else(|| project.clone());
    let binding = ViewBinding {
        view_id: Uuid::now_v7(),
        revision: 1,
        flow: ViewAddress::Legacy {
            session: view.session_id(),
            owner: view.owner().clone(),
        },
    };
    let mut handle = TuiHandle::from_legacy(
        view,
        binding.clone(),
        controls,
        meta.and_then(|meta| meta.title),
        project.as_ref().map(|path| path.display().to_string()),
    )?;
    let (commands, rx) = mpsc::unbounded_channel();
    handle.cmd_rx = Some(rx);
    Ok((
        handle,
        ViewServices {
            question: None,
            new_session: None,
            planning: None,
            historical_directory,
            binding,
            project,
            commands,
            execution: None,
        },
    ))
}

struct Workspace {
    scopes: Arc<scopes::Scopes>,
    controls: mpsc::UnboundedSender<BoundControl>,
    input: mpsc::UnboundedReceiver<BoundControl>,
    handle: TuiHandle,
    service: Option<ViewServices>,
}

impl Workspace {
    async fn run(
        self,
        terminal: Option<atman_tui::InheritedTerminal>,
        notifications: Vec<atman_runtime::notify::Notification>,
    ) -> Result<Option<ExitSession>> {
        let Self {
            scopes,
            controls,
            mut input,
            mut handle,
            service,
        } = self;
        let forms = scopes
            .prompts
            .tui_forms()
            .context("TUI forms are unavailable")?;
        handle
            .boot_toasts
            .extend(atman_tui::boot_animation::toasts(notifications));
        let mut views = HashMap::new();
        if let Some(service) = service {
            crate::remote_tui::discover_projects(service.commands.clone());
            views.insert(service.binding.view_id, service);
        }
        let mut question_handoffs = HashMap::<Uuid, PendingQuestionHandoff>::new();
        let mut folder_reads =
            HashMap::<(Uuid, Uuid), (Uuid, tokio_util::sync::CancellationToken)>::new();
        let searches = atman_runtime::history_search::SearchService::default();
        let mut navigation = tokio::task::JoinSet::new();
        let mut operations = operations::Operations::new();
        let mut external_shutdown = handle.shutdown_rx.take();
        let mut host_retirement = crate::host_process::worker().map(|worker| worker.retirement());
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let mut shutdown = Some(shutdown);
        handle.shutdown_rx = Some(stop);
        let (exit_view, mut exited) = oneshot::channel();
        handle.exit_view = Some(exit_view);
        let mut failure: Option<anyhow::Error> = None;
        let ui = atman_tui::run_tui_ex(handle, terminal);
        let (retire, mut retirement) = oneshot::channel::<oneshot::Sender<Option<anyhow::Error>>>();
        let (mut owner, retain) = scopes.background.prepare();
        let mut interactions = interactions::Observations::new(&scopes.prompts, &forms);
        let retained_scopes = scopes.clone();
        let task = tokio::spawn(async move {
            let scopes = retained_scopes;
            let mut detached = false;
            loop {
                for execution in views.values().filter_map(|view| view.execution.as_ref()) {
                    interactions.observe(&execution.worker);
                }
                interactions.update();
                // Drain controls already submitted by a closed view before releasing its services.
                if !detached && input.is_empty() {
                    views.retain(|id, view| {
                        question_handoffs.contains_key(id) || !view.can_detach()
                    });
                    folder_reads.retain(|(view, _), (_, cancellation)| {
                        let attached = views.contains_key(view);
                        if !attached {
                            cancellation.cancel();
                        }
                        attached
                    });
                }
                question_handoffs.retain(|_, pending| {
                    pending
                        .destination
                        .question
                        .as_ref()
                        .is_some_and(|question| !question.discarded())
                });
                owner.pending(
                    !navigation.is_empty()
                        || !operations.is_empty()
                        || !input.is_empty()
                        || !question_handoffs.is_empty()
                        || views.values().any(|view| !view.can_detach()),
                );
                tokio::select! {
                    _ = owner.stopped() => return failure.map_or(Ok(()), Err),
                    _ = interactions.changed() => {}
                    _ = async {
                        let Some(retirement) = &mut host_retirement else { return std::future::pending::<()>().await; };
                        while !*retirement.borrow_and_update() {
                            if retirement.changed().await.is_err() { break; }
                        }
                    }, if host_retirement.is_some() && shutdown.is_some() => {
                        if let Some(shutdown) = shutdown.take() { let _ = shutdown.send(()); }
                    }
                    retired = &mut retirement, if !detached => {
                        detached = true;
                        for (_, (_, cancellation)) in folder_reads.drain() {
                            cancellation.cancel();
                        }
                        for (_, pending) in std::mem::take(&mut question_handoffs) {
                            install_retired_question(pending, &mut views, &mut navigation, controls.clone(), forms.clone());
                        }
                        if let Ok(reply) = retired { let _ = reply.send(failure.take()); }
                    }
                    _ = async {
                        match external_shutdown.as_mut() { Some(shutdown) => { let _ = shutdown.await; }, None => std::future::pending().await }
                    }, if shutdown.is_some() => { external_shutdown = None; if let Some(shutdown) = shutdown.take() { let _ = shutdown.send(()); } }
                    result = operations.next() => {
                        let ((replies, submitted), result): ((ControlReplies, bool), Result<String>) = result;
                        let (message, level) = match &result {
                            Ok(message) => (message.clone(), atman_tui::app::NoteLevel::Info),
                            Err(error) => (format!("{error:#}"), atman_tui::app::NoteLevel::Error),
                        };
                        let _ = replies.send(TuiCommand::Toast { message, level });
                        if submitted {
                            let _ = replies.send(TuiCommand::SubmissionResult { result: result.map(|_| ()).map_err(|error| format!("{error:#}")) });
                        }
                    }
                    Some(result) = navigation.join_next() => {
                        let (replies, result): (ControlReplies, Result<Navigation>) = match result {
                            Ok(result) => result,
                            Err(error) => {
                                failure.get_or_insert(error.into());
                                if let Some(shutdown) = shutdown.take() { let _ = shutdown.send(()); }
                                continue;
                            }
                        };
                        match result {
                            Ok(Navigation::Locations { binding, plan }) => {
                                if let Some(view) = views.get_mut(&binding.view_id).filter(|view| view.binding == binding && view.planning == Some(plan.locations.id)) {
                                    let _ = replies.send(TuiCommand::NewSessionLocations(plan.locations.clone()));
                                    view.new_session = Some(plan);
                                }
                            }
                            Ok(Navigation::Applied) => {}
                            Ok(Navigation::ProjectFolders { key, request, command }) => {
                                if folder_reads.get(&key).is_some_and(|(current, _)| *current == request) {
                                    folder_reads.remove(&key);
                                    let _ = replies.send(*command);
                                }
                            }
                            Ok(Navigation::Question { request, kind, handle, service, source, delivery }) => {
                                if service.question.as_ref().is_some_and(question::Services::discarded) { continue; }
                                if let Some(kind) = kind {
                                    let Some(source) = source else { continue; };
                                    if !views.get(&source.view_id).is_some_and(|current| current.binding == source) { continue; }
                                    let pending = PendingQuestionHandoff { source, kind, request, destination: service, replies: delivery.as_ref().unwrap_or(&replies).clone() };
                                    if detached {
                                        install_retired_question(pending, &mut views, &mut navigation, controls.clone(), forms.clone());
                                        continue;
                                    }
                                    question_handoffs.insert(pending.source.view_id, pending);
                                } else {
                                    views.insert(service.binding.view_id, *service);
                                }
                                let command = match kind {
                                    None => TuiCommand::QuestionOpened { request_id: request, attachment: handle },
                                    Some(kind) => TuiCommand::QuestionHandoff { request_id: request, kind, attachment: handle },
                                };
                                let _ = delivery.as_ref().unwrap_or(&replies).send(command);
                            }
                            Ok(Navigation::Catalog(page)) => { let _ = replies.send(TuiCommand::FlowCatalog { result: Ok(page) }); }
                            Ok(Navigation::Resolved(flow)) => { let _ = replies.send(TuiCommand::FlowResolved { flow }); }
                            Ok(Navigation::Reply(command)) => { let _ = replies.send(*command); }
                            Ok(Navigation::Created { flow, handle, service }) => {
                                views.insert(service.binding.view_id, *service);
                                let _ = replies.send(TuiCommand::SessionCreated { flow, attachment: handle });
                            }
                            Ok(Navigation::Focus { flow, placement, mut handle, mut service }) => {
                                if let Some(question) = views.values().find(|view| view.binding.flow == flow).and_then(|view| view.question.clone()) {
                                    handle.quick_ask = Some(question.question.clone());
                                    service.question = Some(question);
                                }
                                views.insert(service.binding.view_id, *service);
                                let _ = replies.send(TuiCommand::FocusFlow { flow, placement, attachment: Some(handle) });
                            }
                            Ok(Navigation::Continued { flow, handle, service }) => {
                                views.insert(service.binding.view_id, *service);
                                let _ = replies.send(TuiCommand::SubmissionContinued { flow, attachment: handle });
                            }
                            Err(error) => { let _ = replies.send(TuiCommand::Toast { message: format!("{error:#}"), level: atman_tui::app::NoteLevel::Error }); }
                        }
                    }
                    result = next_panel_completion(&mut views) => {
                        if let Err(error) = result {
                            failure.get_or_insert(error);
                            if let Some(shutdown) = shutdown.take() { let _ = shutdown.send(()); }
                        }
                    }
                    Some(control) = input.recv() => {
                        let BoundControl { ticket, command, replies } = control;
                        if let TuiControl::Question(atman_tui::quick_ask::Command::Installed { kind, request_id }) = &command
                            && question_handoffs.get(&ticket.binding.view_id).is_some_and(|pending| pending.accepts(&ticket.binding, *kind, *request_id))
                        {
                            let pending = question_handoffs.remove(&ticket.binding.view_id).expect("validated question handoff");
                            if views.get(&pending.source.view_id).is_some_and(|source| source.binding == pending.source) {
                                views.insert(ticket.binding.view_id, *pending.destination);
                            }
                        }
                        let attached = views.get(&ticket.binding.view_id).is_some_and(|view| view.binding == ticket.binding);
                        // Only remote actors with the original in-process ViewBinding forward
                        // these workspace operations. Execution controls still require a native view.
                        let delegated = matches!(ticket.binding.flow, ViewAddress::Remote { .. } | ViewAddress::QuestionDraft { .. })
                            && crate::remote_tui::local_navigation(&command);
                        let command = if attached || delegated {
                            match command {
                                TuiControl::Projects(request) => {
                                    let current = ticket.binding.flow.session_target();
                                    let origin = views.get(&ticket.binding.view_id);
                                    let project = origin.and_then(|view| view.project.clone());
                                    let config = origin.and_then(|view| view.execution.as_ref()).map(|execution| execution.scope.config.clone());
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let command = crate::tui_projects::request(
                                            scopes.root.clone(), current, project,
                                            config, Some(&scopes.catalog), request, Some(replies.clone()),
                                        ).await;
                                        (replies, Ok(Navigation::Reply(Box::new(command))))
                                    });
                                    continue;
                                }
                                TuiControl::SaveHostRegistration(change) => {
                                    spawn_navigation(&mut navigation, async move {
                                        let publication = replies.clone();
                                        let result = tokio::task::spawn_blocking(move || {
                                            let _publication = publication.begin_publication().context("Host registration save cancelled during shutdown")?;
                                            crate::host_catalog::HostCatalog::save(*change)
                                        }).await;
                                        let result = result
                                            .map_err(anyhow::Error::from)
                                            .and_then(|result| result)
                                            .map_err(|error| format!("{error:#}"));
                                        if result.is_ok() {
                                            crate::remote_tui::notify_host_catalog_changed();
                                        }
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::HostRegistrationSaved(result)))))
                                    });
                                    continue;
                                }
                                TuiControl::ReadHostRegistrations => {
                                    spawn_navigation(&mut navigation, async move {
                                        let result = crate::tui_panels::read_only(crate::host_catalog::HostCatalog::load)
                                            .await
                                            .and_then(|catalog| catalog)
                                            .map(|catalog| catalog.registrations())
                                            .map_err(|error| format!("{error:#}"));
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::HostRegistrationsRead(result)))))
                                    });
                                    continue;
                                }
                                TuiControl::SearchSelectedHistory { query, hidden, cancellation } => {
                                    let root = scopes.root.clone();
                                    let searches = searches.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        crate::remote_tui::history::search_selected(root, searches, query, hidden, cancellation, &replies).await;
                                        (replies, Ok(Navigation::Applied))
                                    });
                                    continue;
                                }
                                TuiControl::BrowseFlows(read) if read.streams_hosts() => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        crate::remote_tui::read_selected_catalog(read, Some((&scopes.catalog, &scopes.root)), &replies).await;
                                        (replies, Ok(Navigation::Applied))
                                    });
                                    continue;
                                }
                                TuiControl::SubmitControls(request) => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.submit_controls(*request).await.map(Navigation::Catalog);
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::RetryControls(id) => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.retry_controls(id).await.map(Navigation::Catalog);
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::BrowseFlows(read @ (atman_tui::flow_hub::HubRequest::SelectedControlResults(_)
                                    | atman_tui::flow_hub::HubRequest::ControlBatch { .. }
                                    | atman_tui::flow_hub::HubRequest::ControlHistory { .. })) => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.browse(read).await.map(Navigation::Catalog);
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::NewProjectSession { fingerprint } => {
                                    let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                    spawn_navigation(&mut navigation, async move {
                                        let root = scopes.root.clone();
                                        let result = async {
                                            let seed = tokio::task::spawn_blocking(move || new_session::project_seed(&root, &fingerprint, ConfigHub::global()?)).await??;
                                            scopes.create_tui_session(seed, ticket.request_id, controls, forms).await
                                        }.await.or_else(|error: anyhow::Error| Ok(Navigation::Reply(Box::new(TuiCommand::NewSessionFailed { request: ticket.request_id, error: format!("{error:#}") }))));
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::OpenProjectDirectory { creation, path } => {
                                    let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.open_project_directory(path, creation, controls, forms, &replies).await
                                            .or_else(|error| Ok(Navigation::Reply(Box::new(TuiCommand::NewSessionFailed { request: ticket.request_id, error: format!("{error:#}") }))));
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::OpenRemoteProjectDirectory { host, creation, path } => {
                                    let native = controls.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let command = crate::remote_tui::projects::open_picker_directory(host, path, creation, native)
                                            .await
                                            .unwrap_or_else(|error| TuiCommand::NewSessionFailed {
                                                request: ticket.request_id,
                                                error: format!("{error:#}"),
                                            });
                                        (replies, Ok(Navigation::Reply(Box::new(command))))
                                    });
                                    continue;
                                }
                                TuiControl::ListSessionChoices => {
                                    let scopes = scopes.clone();
                                    let current = ticket.binding.flow.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.session_choices(current).await.map_err(|error| format!("{error:#}"));
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::SessionChoices { result }))))
                                    });
                                    continue;
                                }
                                TuiControl::LoadSessionDetails { source, sessions } => {
                                    use futures::StreamExt;
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let mut reads = futures::stream::iter(sessions).map(|session| {
                                            let scopes = scopes.clone();
                                            async move { (session, scopes.browse_details(session).await) }
                                        }).buffer_unordered(2);
                                        while let Some((session, result)) = reads.next().await {
                                            if replies.send(TuiCommand::SessionBrowseDetails { source, session, result }).is_err() { break; }
                                        }
                                        (replies, Ok(Navigation::Applied))
                                    });
                                    continue;
                                }
                                TuiControl::LoadIndexedSessions { source } => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.browse_indexed().await;
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::IndexedSessions { source, result }))))
                                    });
                                    continue;
                                }
                                TuiControl::OpenLegacySession(session) => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.resolve_legacy_session(session).await.map(Navigation::Resolved);
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::OpenSession(session) => {
                                    let scopes = scopes.clone();
                                    spawn_navigation(&mut navigation, async move {
                                        let result = scopes.resolve_default_session(session).await.map(Navigation::Resolved);
                                        (replies, result)
                                    });
                                    continue;
                                }
                                TuiControl::FocusFlow { flow, placement, reuse } => {
                                    let reuse = reuse.map(|binding| {
                                        views.get(&binding.view_id)
                                            .filter(|view| view.binding == binding && binding.flow == flow)
                                    });
                                    match reuse {
                                        Some(None) => {
                                            let _ = replies.send(TuiCommand::Toast { message: "View binding is no longer attached".into(), level: atman_tui::app::NoteLevel::Error });
                                        }
                                        Some(Some(selected)) if selected.can_reuse() => {
                                            let session = selected.execution.as_ref()
                                                .filter(|_| selected.question.is_none())
                                                .map(|execution| execution.scope.session.clone());
                                            spawn_navigation(&mut navigation, async move {
                                                let result = async {
                                                    if let Some(session) = session {
                                                        session.refresh_input_preferences().await?;
                                                    }
                                                    Ok(Navigation::Reply(Box::new(TuiCommand::FocusFlow { flow, placement, attachment: None })))
                                                }.await;
                                                (replies, result)
                                            });
                                        }
                                        _ => {
                                            let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                            spawn_navigation(&mut navigation, async move { let result = scopes.focus(flow, placement, controls, forms).await; (replies, result) });
                                        }
                                    }
                                    continue;
                                }
                                TuiControl::ResolveHandoffConflict { flow, placement, settle_stale } => {
                                    let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                    spawn_navigation(&mut navigation, async move {
                                        let result = async {
                                            if settle_stale
                                                && let Some(session) = flow.session_id()
                                            {
                                                scopes.settle_stale_handoffs(session).await?;
                                            }
                                            scopes.focus(flow, placement, controls, forms).await
                                        }.await;
                                        (replies, result)
                                    });
                                    continue;
                                }
                                command => command,
                            }
                        } else {
                            command
                        };
                        let Some(view) = views.get_mut(&ticket.binding.view_id).filter(|view| view.binding == ticket.binding) else {
                            let _ = replies.send(TuiCommand::SubmissionResult { result: Err("view is no longer attached to this flow".into()) });
                            continue;
                        };
                        if let TuiControl::Question(atman_tui::quick_ask::Command::Open(question)) = command {
                            let scope = view.execution.as_ref().map(|execution| execution.scope.clone()).or_else(|| view.question.as_ref().map(|question| question.scope.clone()));
                            let (controls, forms) = (controls.clone(), forms.clone());
                            spawn_navigation(&mut navigation, async move {
                                let result = match scope {
                                    Some(scope) => question::open(scope, question, ticket.request_id, controls, forms).await,
                                    None => Err(anyhow::anyhow!("Open an executable source before asking")),
                                }.or_else(|error| Ok(Navigation::Reply(Box::new(TuiCommand::QuestionOpenFailed { request_id: ticket.request_id, error: format!("{error:#}") }))));
                                (replies, result)
                            });
                            continue;
                        }
                        if let TuiControl::RequestPromptSuggestion {
                            freshness,
                            cancellation,
                        } = command
                        {
                            let forms = forms.clone();
                            if let Some(question) = view.question.clone() {
                                tokio::spawn(async move {
                                    let suggestion = question
                                        .prompt_suggestion(freshness.clone(), forms, cancellation)
                                        .await;
                                    let _ = replies.send(TuiCommand::PromptSuggestion {
                                        freshness,
                                        suggestion,
                                    });
                                });
                            } else if let Some(execution) = view.execution.as_ref() {
                                let scope = execution.scope.clone();
                                let worker = execution.worker.clone();
                                tokio::spawn(async move {
                                    let suggestion =
                                        atman_runtime::prompt_suggestion::generate_for_worker(
                                            &worker,
                                            &scope.executor,
                                            &scope.config,
                                            freshness.clone(),
                                            vec![forms],
                                            cancellation,
                                        )
                                        .await;
                                    let _ = replies.send(TuiCommand::PromptSuggestion {
                                        freshness,
                                        suggestion,
                                    });
                                });
                            } else {
                                let _ = replies.send(TuiCommand::PromptSuggestion {
                                    freshness,
                                    suggestion: None,
                                });
                            }
                            continue;
                        }
                        if let Some(question) = view.question.clone()
                            && (question::handles(&command) || (view.execution.is_none() && matches!(command, TuiControl::CancelFlow | TuiControl::HardStop)))
                        {
                            let (controls, forms) = (controls.clone(), forms.clone());
                            spawn_navigation(&mut navigation, async move {
                                let result = question::dispatch(question, ticket, replies.clone(), command, controls, forms).await;
                                (replies, result)
                            });
                            continue;
                        }
                        let result = match command {
                            TuiControl::Submit(_) | TuiControl::PreviewInteract(_) if matches!(view.binding.flow, ViewAddress::QuestionDraft { .. }) => {
                                let _ = replies.send(TuiCommand::SubmissionResult { result: Err("Question draft execution is not attached".into()) });
                                continue;
                            }
                            TuiControl::Submit(submission) if view.execution.is_none() && submission.control_command().is_none() => {
                                let address = view.binding.flow.clone();
                                let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.continue_tui(address, ticket.request_id, submission, controls, forms).await;
                                    let result = result.or_else(|error| Ok(Navigation::Reply(Box::new(TuiCommand::SubmissionResult { result: Err(format!("{error:#}")) }))));
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::ArchiveFlow(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.archive_flow(*change).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::SelectDefaultFlow(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.select_default_flow(*change).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::CreateRemoteFlow { host, session, expected } => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::create_flow(host, session, expected, ticket.request_id)
                                        .await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::BrowseProjectFolders { picker, path } => {
                                if detached { continue; }
                                let key = (ticket.binding.view_id, picker);
                                let request = ticket.request_id;
                                let cancellation = tokio_util::sync::CancellationToken::new();
                                if let Some((_, previous)) = folder_reads.insert(key, (request, cancellation.clone())) {
                                    previous.cancel();
                                }
                                let location = project_picker::Location::from(&*view);
                                let startup = scopes.startup_directory.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = tokio::select! { biased;
                                        _ = cancellation.cancelled() => Navigation::Applied,
                                        result = project_picker::browse(location, startup, path, cancellation.clone()) => Navigation::ProjectFolders {
                                            key,
                                            request,
                                            command: Box::new(TuiCommand::ProjectFoldersLoaded {
                                                picker,
                                                request,
                                                result: result.map_err(|error| format!("{error:#}")),
                                            }),
                                        },
                                    };
                                    (replies, Ok(result))
                                });
                                continue;
                            }
                            TuiControl::BrowseRemoteProjectFolders { picker, host, path } => {
                                if detached { continue; }
                                let key = (ticket.binding.view_id, picker);
                                let request = ticket.request_id;
                                let cancellation = tokio_util::sync::CancellationToken::new();
                                if let Some((_, previous)) = folder_reads.insert(key, (request, cancellation.clone())) {
                                    previous.cancel();
                                }
                                spawn_navigation(&mut navigation, async move {
                                    let result = tokio::select! { biased;
                                        _ = cancellation.cancelled() => Navigation::Applied,
                                        result = crate::remote_tui::projects::browse_picker(host, path) => Navigation::ProjectFolders {
                                            key,
                                            request,
                                            command: Box::new(TuiCommand::ProjectFoldersLoaded {
                                                picker,
                                                request,
                                                result: result.map_err(|error| format!("{error:#}")),
                                            }),
                                        },
                                    };
                                    (replies, Ok(result))
                                });
                                continue;
                            }
                            TuiControl::CancelProjectFolderRead { picker } => {
                                if let Some((_, cancellation)) = folder_reads.remove(&(ticket.binding.view_id, picker)) {
                                    cancellation.cancel();
                                }
                                continue;
                            }
                            TuiControl::NewSession => {
                                view.planning = Some(ticket.request_id);
                                let origin = new_session::Origin::from(&*view);
                                let binding = view.binding.clone();
                                let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        let plan = scopes.new_session_plan(origin, ticket.request_id).await?;
                                        if let Some(selection) = plan.direct() {
                                            let seed = plan.seed(selection, &scopes.root)?;
                                            scopes.create_tui_session(seed, ticket.request_id, controls, forms).await
                                        } else { Ok(Navigation::Locations { binding, plan }) }
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::CreateSession { request, selection } => {
                                if let Some(selection) = selection {
                                    let plan = view.new_session.as_ref().filter(|plan| plan.locations.id == request).cloned();
                                    let (scopes, controls, forms) = (scopes.clone(), controls.clone(), forms.clone());
                                    spawn_navigation(&mut navigation, async move {
                                        let result = async {
                                            let plan = plan.context("New Session choices have expired; open New Session again")?;
                                            let seed = plan.seed(selection, &scopes.root)?;
                                            scopes.create_tui_session(seed, request, controls, forms).await
                                        }.await.or_else(|error: anyhow::Error| Ok(Navigation::Reply(Box::new(TuiCommand::NewSessionFailed { request, error: format!("{error:#}") }))));
                                        (replies, result)
                                    });
                                } else { view.new_session = None; view.planning = None; }
                                continue;
                            }
                            TuiControl::ListRemoteSessionChoices { hidden } => {
                                let current = view.binding.flow.clone();
                                spawn_navigation(&mut navigation, async move {
                                    crate::remote_tui::session_choices(current, hidden, &replies).await;
                                    (replies, Ok(Navigation::Applied))
                                });
                                continue;
                            }
                            TuiControl::SearchHistory { request, cancellation } => {
                                use atman_runtime::history_search::SearchSource;
                                let root = scopes.root.clone();
                                let source = match &view.binding.flow {
                                    ViewAddress::Remote { .. } => {
                                        let _ = replies.send(TuiCommand::HistorySearchResults { result: Err("Use the original Host to search remote history".into()) });
                                        continue;
                                    }
                                    ViewAddress::Instance(flow) => SearchSource::Instance(flow.clone()),
                                    ViewAddress::Legacy { session, .. } => SearchSource::Legacy(*session),
                                    ViewAddress::Directory { .. } => {
                                        let _ = replies.send(TuiCommand::HistorySearchResults { result: Err("Open a Session to search its history".into()) });
                                        continue;
                                    }
                                    ViewAddress::QuestionDraft { .. } => {
                                        let _ = replies.send(TuiCommand::HistorySearchResults { result: Err("Question draft has no history".into()) });
                                        continue;
                                    }
                                };
                                let searches = searches.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = searches.search(root, source, request, cancellation).await
                                        .map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::HistorySearchResults { result }))))
                                });
                                continue;
                            }
                            TuiControl::RecoverIndexedHistory(review) => {
                                let root = scopes.root.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = tokio::task::spawn_blocking(move || -> Result<_> {
                                        let configuration = ConfigHub::global()?;
                                        let session = atman_runtime::history_index::recover(&root, &review, &configuration)?;
                                        let read = RuntimeStore::inspect_session(&root, session)?;
                                        let instance_id = read.projection.default_flow.context("Recovered history has no default flow")?;
                                        Ok(Navigation::Resolved(atman_runtime::flow_store::FlowRef { session_id: session.into(), instance_id }.into()))
                                    }).await.map_err(anyhow::Error::from).and_then(|result| result);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RenameSessionChoice(change) => {
                                if matches!(change.selection.target, atman_tui::project_hub::SessionTarget::Remote { .. }) {
                                    let Some(replies) = replies.begin_publication() else { continue; };
                                    spawn_navigation(&mut navigation, async move {
                                        let result = crate::remote_tui::name_session(change.selection, crate::remote_tui::SessionNaming::Manual(change.title))
                                            .await.map_err(|error| format!("{error:#}"));
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::SessionChoiceRenamed { result }))))
                                    });
                                    continue;
                                }
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let title = change.title.clone();
                                    let result = scopes.rename_session_choice(*change).await
                                        .map(|selection| atman_tui::session_switcher::RenameChoice { selection, title })
                                        .map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::SessionChoiceRenamed { result }))))
                                });
                                continue;
                            }
                            TuiControl::AutoNameSessionChoice(selection) => {
                                if matches!(selection.target, atman_tui::project_hub::SessionTarget::Remote { .. }) {
                                    let Some(replies) = replies.begin_publication() else { continue; };
                                    spawn_navigation(&mut navigation, async move {
                                        let result = crate::remote_tui::name_session(*selection, crate::remote_tui::SessionNaming::Auto)
                                            .await.map_err(|error| format!("{error:#}"));
                                        (replies, Ok(Navigation::Reply(Box::new(TuiCommand::SessionChoiceRenamed { result }))))
                                    });
                                    continue;
                                }
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.auto_name_session_choice(*selection).await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::SessionChoiceRenamed { result }))))
                                });
                                continue;
                            }
                            TuiControl::OpenManagement => {
                                let configuration = view.execution.as_ref().map(|execution| execution.scope.config.clone());
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        let configuration = configuration.map(Ok).unwrap_or_else(ConfigHub::global)?;
                                        scopes.open_management(configuration).await.map(|flow| Navigation::Resolved(flow.into()))
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::OpenRemoteManagement(host) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                let native = controls.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::open_management(host, native).await
                                        .map(|command| Navigation::Reply(Box::new(command)));
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::UpdateRemoteManagement(change) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::management::update(*change).await
                                        .map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::BrowseFlows(request) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move { let result = scopes.browse(request).await.map(Navigation::Catalog); (replies, result) });
                                continue;
                            }
                            TuiControl::SaveHostDefinition(save) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::save_definition(*save).await
                                        .map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::SaveHostMcp(save) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::save_mcp(*save).await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::SaveHostMedia(save) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::save_media(*save).await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::SaveHostProvider(save) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::save_provider(*save).await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::SaveHostAccount(save) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::save_account(*save).await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::StartHostLogin(login) => {
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::settings::start_login(*login, ticket.request_id, replies.clone())
                                        .await.map_err(|error| format!("{error:#}"));
                                    (replies, Ok(Navigation::Reply(Box::new(TuiCommand::FlowCatalog { result }))))
                                });
                                continue;
                            }
                            TuiControl::ChangeSessionProject(change) if change.host.is_some() => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::sessions::move_project(*change, &replies).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::ChangeSessionProject(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.change_session_project(*change, Some(&replies)).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::UpdateManagement(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.update_management(*change).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::SelectManagement(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = scopes.select_management(*change).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::SetWorkspaceRetention(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        let request = atman_tui::flow_hub::HubRequest::WorkspaceRecord { location: change.location.clone(), id: change.expected.id.clone() };
                                        workspaces::retain(*change).await?;
                                        scopes.browse(request).await.context("Retention saved, but reading updated details failed; refresh to inspect the current state").map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::ReleaseWorkspace(change) => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        let request = atman_tui::flow_hub::HubRequest::WorkspaceRecord { location: change.location.clone(), id: change.expected.id.clone() };
                                        workspaces::release(*change).await?;
                                        scopes.browse(request).await.context("Checkout removal committed, but reading updated details failed; refresh to inspect the current state").map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RemoveSession(request) if matches!(&*request, atman_tui::flow_hub::SessionRemovalRequest::Remote { .. }) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                let current = ticket.binding.flow.session_target();
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::sessions::remove(*request, current, &replies).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RemoveSession(request) => {
                                let current = view.binding.flow.session_target();
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        scopes.remove_session(*request, current).await?;
                                        let _ = replies.send(TuiCommand::Toast {
                                            message: "Session deleted".into(),
                                            level: atman_tui::app::NoteLevel::Info,
                                        });
                                        scopes.browse(atman_tui::flow_hub::HubRequest::Sessions { before: None }).await
                                            .context("Session deletion committed, but refreshing the directory failed; retry or refresh")
                                            .map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::CancelWatcher { owner, id } => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        scopes.cancel_watcher(owner.clone(), id).await?;
                                        scopes.browse(atman_tui::flow_hub::HubRequest::Watchers { owner }).await
                                            .context("Cancellation committed, but reading updated details failed")
                                            .map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::CancelRemoteWatcher { owner, id } => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::watchers::cancel(owner, id).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RevokeSessionAccess { session, grant_id, focus, range } => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        scopes.revoke_session_access(session, grant_id).await?;
                                        scopes.browse(atman_tui::flow_hub::HubRequest::Relations { session, focus, range }).await
                                            .context("Access grant revoked, but refreshing links failed")
                                            .map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RevokeRemoteSessionAccess { source, grant_id, focus, range } => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::links::revoke(source, grant_id, focus, range)
                                        .await
                                        .map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::ChangeRemoteWorktree(change) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::worktrees::change(*change).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::SaveRemoteWatcher { owner, request } => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::watchers::save(owner, *request).await.map(Navigation::Catalog);
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::ReplaceWatcher { owner, expected, replacement } => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        scopes.replace_watcher(owner.clone(), expected, *replacement).await?;
                                        scopes.browse(atman_tui::flow_hub::HubRequest::Watchers { owner }).await
                                            .context("Replacement committed, but reading updated details failed")
                                            .map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RegisterWatcher { owner, registration } => {
                                let scopes = scopes.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = async {
                                        match registration {
                                            atman_tui::flow_hub::WatchDefinition::Flow(subscription) => scopes.register_watcher(owner.clone(), subscription).await?,
                                            atman_tui::flow_hub::WatchDefinition::Process(watch) => scopes.register_process_watcher(owner.clone(), watch).await?,
                                        }
                                        scopes.browse(atman_tui::flow_hub::HubRequest::Watchers { owner }).await
                                            .context("Registration committed, but reading updated details failed")
                                            .map(Navigation::Catalog)
                                    }.await;
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::RetryHostDirectory(alias) => {
                                spawn_navigation(&mut navigation, async move {
                                    let command = crate::remote_tui::retry_project(alias).await;
                                    (replies, Ok(Navigation::Reply(Box::new(command))))
                                });
                                continue;
                            }
                            TuiControl::ReadRemoteDirectory(request) => {
                                spawn_navigation(&mut navigation, async move {
                                    let command = crate::remote_tui::read_project_directory(request).await;
                                    (replies, Ok(Navigation::Reply(Box::new(command))))
                                });
                                continue;
                            }
                            TuiControl::OpenRemoteProject(open) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                let native = controls.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::projects::open(*open, native).await.map(|command| Navigation::Reply(Box::new(command)));
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::EditRemoteProject(change) => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                spawn_navigation(&mut navigation, async move {
                                    let command = crate::remote_tui::edit_project(change).await;
                                    (replies, Ok(Navigation::Reply(Box::new(command))))
                                });
                                continue;
                            }
                            TuiControl::OpenRemoteSession { host, session, placement } => {
                                let native = controls.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let result = crate::remote_tui::open_session(host, session, placement, native)
                                        .await.map(|command| Navigation::Reply(Box::new(command)));
                                    (replies, result)
                                });
                                continue;
                            }
                            TuiControl::CreateRemoteSession { host, project_root, session } => {
                                let Some(replies) = replies.begin_publication() else { continue; };
                                let native = controls.clone();
                                spawn_navigation(&mut navigation, async move {
                                    let command = crate::remote_tui::create_session(host, project_root, session, native)
                                        .await
                                        .unwrap_or_else(|error| TuiCommand::NewSessionFailed {
                                            request: ticket.request_id,
                                            error: format!("{error:#}"),
                                        });
                                    (replies, Ok(Navigation::Reply(Box::new(command))))
                                });
                                continue;
                            }
                            TuiControl::ReadRemoteSettings { host, request_id } => {
                                crate::remote_tui::settings::spawn_read_snapshot(
                                    host,
                                    request_id,
                                    replies,
                                );
                                continue;
                            }
                            TuiControl::MutateRemoteHost {
                                host,
                                scope,
                                revision,
                                account_revision,
                                mutation,
                            } => {
                                crate::remote_tui::settings::spawn_mutate_remote_host(
                                    host,
                                    scope,
                                    revision,
                                    account_revision,
                                    mutation,
                                    replies,
                                );
                                continue;
                            }
                            command => {
                                if view.execution.is_none() {
                                    match command {
                                        TuiControl::MutateModel(request) => {
                                            crate::remote_tui::settings::spawn_mutate_local_model(
                                                request, replies,
                                            );
                                            continue;
                                        }
                                        TuiControl::MutateProvider(request) => {
                                            crate::remote_tui::settings::spawn_mutate_local_provider(
                                                request, replies,
                                            );
                                            continue;
                                        }
                                        TuiControl::MutateSettings(mutation)
                                            if matches!(
                                                mutation.action,
                                                atman_tui::settings::SettingsMutation::MathRendering { .. }
                                                    | atman_tui::settings::SettingsMutation::GitCoAuthor { .. }
                                                    | atman_tui::settings::SettingsMutation::PromptSuggestion { .. }
                                                    | atman_tui::settings::SettingsMutation::CreateAlias { .. }
                                                    | atman_tui::settings::SettingsMutation::UpdateAlias { .. }
                                                    | atman_tui::settings::SettingsMutation::RemoveAlias { .. }
                                                    | atman_tui::settings::SettingsMutation::DefaultModel { .. }
                                            ) =>
                                        {
                                            crate::remote_tui::mutate_local_settings(mutation, replies);
                                            continue;
                                        }
                                        other => {
                                            reject_archive_control(other, &replies);
                                            continue;
                                        }
                                    }
                                }
                                let Some(execution) = view.execution.as_mut() else {
                                    unreachable!();
                                };
                                if matches!(command, TuiControl::ConversationHistory(_) | TuiControl::TermResize { .. } | TuiControl::CancelFlow | TuiControl::HardStop | TuiControl::ResolvePermission(_) | TuiControl::FormSubmit { .. } | TuiControl::CompactReviewAccept { .. } | TuiControl::CompactReviewReject { .. }) {
                                    let scope = execution.scope.clone();
                                    let worker = execution.worker.clone();
                                    let forms = forms.clone();
                                    navigation.spawn(crate::tui_panels::urgent(async move {
                                        let result = scope.tui_control(&worker, ticket.request_id, command, &replies, &forms).await.map(|()| Navigation::Applied);
                                        (replies, result)
                                    }));
                                    continue;
                                }
                                let operation = match &command {
                                    TuiControl::CompactNow => Some((operations::Operation::Compact, false)),
                                    TuiControl::AutoNameSession => Some((operations::Operation::NameSession, false)),
                                    TuiControl::Submit(submission) => submission.control_command().and_then(operations::Operation::parse).map(|operation| (operation, true)),
                                    _ => None,
                                };
                                if let Some((operation, submitted)) = operation {
                                    match operations.start(&execution.scope, &execution.worker, operation, ticket.request_id, (replies.clone(), submitted), Some(replies.clone())) {
                                        Ok(()) => { let _ = replies.send(TuiCommand::Toast { message: operation.notice().into(), level: atman_tui::app::NoteLevel::Info }); }
                                        Err(error) => {
                                            let message = format!("{error:#}");
                                            let _ = replies.send(TuiCommand::Toast { message: message.clone(), level: atman_tui::app::NoteLevel::Error });
                                            if submitted { let _ = replies.send(TuiCommand::SubmissionResult { result: Err(message) }); }
                                        }
                                    }
                                    continue;
                                }
                                let track_submission = matches!(
                                    command,
                                    TuiControl::Submit(_) | TuiControl::PreviewInteract(_)
                                );
                                match execution
                                    .controls
                                    .send(ticket.request_id, command, replies.clone())
                                {
                                    Ok(()) => Ok(()),
                                    Err(error) => {
                                        if track_submission {
                                            let _ = replies.send(TuiCommand::SubmissionResult {
                                                result: Err(format!("{error:#}")),
                                            });
                                        }
                                        Err(error)
                                    }
                                }
                            },
                        };
                        if let Err(error) = result {
                            let _ = replies.send(TuiCommand::Toast { message: format!("{error:#}"), level: atman_tui::app::NoteLevel::Error });
                        }
                    }
                }
            }
        });
        retain(task);
        let result = ui.await;
        let (acknowledge, acknowledgement) = oneshot::channel();
        let _ = retire.send(acknowledge);
        let service_failure = acknowledgement
            .await
            .context("workspace service owner stopped before retirement")?;
        result?;
        if let Some(error) = service_failure {
            return Err(error);
        }
        Ok(exited.try_recv().ok().and_then(|flow| match flow {
            ViewAddress::Remote { host, flow } => Some(ExitSession::Remote {
                alias: host.alias.to_string(),
                session: flow.session_id.0,
            }),
            flow => flow.session_id().map(ExitSession::Local),
        }))
    }
}

struct ViewServices {
    question: Option<question::Services>,
    new_session: Option<new_session::Plan>,
    planning: Option<Uuid>,
    historical_directory: Option<std::path::PathBuf>,
    binding: ViewBinding,
    project: Option<std::path::PathBuf>,
    commands: mpsc::UnboundedSender<TuiCommand>,
    execution: Option<ExecutionServices>,
}

struct ExecutionServices {
    scope: Attachment,
    worker: FlowWorker,
    controls: controls::Controls,
}

struct PendingQuestionHandoff {
    source: ViewBinding,
    kind: atman_tui::quick_ask::HandoffKind,
    request: Uuid,
    destination: Box<ViewServices>,
    replies: ControlReplies,
}

fn install_retired_question(
    pending: PendingQuestionHandoff,
    views: &mut HashMap<Uuid, ViewServices>,
    navigation: &mut tokio::task::JoinSet<(ControlReplies, Result<Navigation>)>,
    controls: mpsc::UnboundedSender<BoundControl>,
    forms: Arc<atman_runtime::session::FormRegistry>,
) {
    let binding = pending.destination.binding.clone();
    if !pending.accepts(&binding, pending.kind, pending.request)
        || !views
            .get(&pending.source.view_id)
            .is_some_and(|source| source.binding == pending.source)
    {
        return;
    }
    let Some(question) = pending.destination.question.clone() else {
        return;
    };
    let ticket = atman_tui::control::ControlTicket {
        binding: binding.clone(),
        request_id: pending.request,
        history_head: pending.replies.history_head().cloned(),
    };
    // The prepared native observation is now installed in the retained service registry.
    // Only presentation has retired; the original installation/retention ACK stays unchanged.
    views.insert(binding.view_id, *pending.destination);
    spawn_navigation(navigation, async move {
        let command = TuiControl::Question(atman_tui::quick_ask::Command::Installed {
            kind: pending.kind,
            request_id: pending.request,
        });
        let result = question::dispatch(
            question,
            ticket,
            pending.replies.clone(),
            command,
            controls,
            forms,
        )
        .await;
        (pending.replies, result)
    });
}

impl PendingQuestionHandoff {
    fn accepts(
        &self,
        binding: &ViewBinding,
        kind: atman_tui::quick_ask::HandoffKind,
        request: Uuid,
    ) -> bool {
        self.destination.binding == *binding
            && self.source.view_id == binding.view_id
            && self.source.revision.checked_add(1) == Some(binding.revision)
            && self.kind == kind
            && self.request == request
            && self
                .destination
                .question
                .as_ref()
                .is_some_and(|question| !question.discarded())
    }
}

impl ViewServices {
    fn can_reuse(&self) -> bool {
        self.execution
            .as_ref()
            .is_none_or(|execution| !execution.worker.is_stopped())
    }

    fn can_detach(&self) -> bool {
        self.execution.as_ref().map_or_else(
            || self.commands.is_closed(),
            |execution| execution.controls.can_detach(),
        )
    }
}

fn reject_archive_control(command: TuiControl, replies: &ControlReplies) {
    let error =
        "Archived flow is read-only; select an executable flow for this operation".to_owned();
    let command = match command {
        TuiControl::ConversationHistory(_) => TuiCommand::ConversationHistory {
            result: Err(error),
            finished: true,
        },
        TuiControl::ResolvePermission(request) => TuiCommand::PermissionDecisionResult {
            id: request.id,
            result: Err(error),
        },
        TuiControl::EditInbox(edit) => TuiCommand::InboxEdited {
            request_id: edit.id,
            result: Err(error),
        },
        TuiControl::Submit(_) | TuiControl::PreviewInteract(_) => {
            TuiCommand::SubmissionResult { result: Err(error) }
        }
        TuiControl::GoalControl {
            request_id: Some(request_id),
            ..
        } => TuiCommand::GoalSaved {
            request_id,
            result: Err(error),
        },
        TuiControl::MutateSettings(request) => TuiCommand::SettingsMutationResult {
            request,
            result: Err(error),
        },
        TuiControl::MutateProvider(request) => TuiCommand::ProviderMutationResult {
            request,
            result: Err(error),
        },
        TuiControl::MutateModel(request) => TuiCommand::ModelMutationResult {
            request,
            result: Err(error),
        },
        TuiControl::SwitchModel { request_id, model } => TuiCommand::ModelSwitchResult {
            request_id,
            model,
            result: Err(error),
        },
        TuiControl::SetInputPreference(_) | TuiControl::RefreshInputPreferences => {
            TuiCommand::InputPreferenceResult(Err(error))
        }
        TuiControl::CancelTimer { id } | TuiControl::CancelOwnWatcher { id } => {
            TuiCommand::TimerCancelResult {
                id,
                result: Err(error),
            }
        }
        _ => TuiCommand::Toast {
            message: error,
            level: atman_tui::app::NoteLevel::Warn,
        },
    };
    let _ = replies.send(command);
}

enum Navigation {
    Question {
        request: Uuid,
        kind: Option<atman_tui::quick_ask::HandoffKind>,
        handle: Box<TuiHandle>,
        service: Box<ViewServices>,
        source: Option<ViewBinding>,
        delivery: Option<ControlReplies>,
    },
    Locations {
        binding: ViewBinding,
        plan: new_session::Plan,
    },
    Applied,
    ProjectFolders {
        key: (Uuid, Uuid),
        request: Uuid,
        command: Box<TuiCommand>,
    },
    Resolved(ViewAddress),
    Reply(Box<TuiCommand>),
    Catalog(Box<atman_tui::flow_hub::FlowHubPage>),
    Created {
        flow: ViewAddress,
        handle: Box<TuiHandle>,
        service: Box<ViewServices>,
    },
    Continued {
        flow: ViewAddress,
        handle: Box<TuiHandle>,
        service: Box<ViewServices>,
    },
    Focus {
        flow: ViewAddress,
        placement: atman_tui::control::FlowPlacement,
        handle: Box<TuiHandle>,
        service: Box<ViewServices>,
    },
}

impl scopes::Scopes {
    pub(super) async fn continuation_removal(
        &self,
        owner: atman_runtime::flow_store::FlowRef,
    ) -> Result<Box<atman_tui::flow_hub::SessionRemovalPage>> {
        let source = self
            .host
            .flow(&owner)
            .await?
            .continued_from()
            .await?
            .context("this session has no inherited legacy history")?;
        let mut page = directory::removal(
            &self.root,
            atman_tui::project_hub::SessionTarget::Legacy(source.session_id.to_string()),
        )
        .await?;
        let atman_tui::flow_hub::SessionRemovalRequest::Legacy(request) = &page.request else {
            bail!("historical source is not an original session");
        };
        RuntimeStore::verify_continuation_removal(
            self.root.clone(),
            source,
            request.clone(),
            page.cleanup,
        )
        .await?;
        page.continuation = Some(owner);
        Ok(page)
    }

    async fn continue_tui(
        self: &Arc<Self>,
        source: ViewAddress,
        request: Uuid,
        submission: TuiSubmission,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: Arc<atman_runtime::session::FormRegistry>,
    ) -> Result<Navigation> {
        let flow = self.continue_history(source).await?;
        let Navigation::Focus {
            flow,
            handle,
            service,
            ..
        } = self
            .focus(
                flow.into(),
                atman_tui::control::FlowPlacement::Main,
                controls,
                forms,
            )
            .await?
        else {
            bail!("continuation did not attach an executable view");
        };
        let execution = service
            .execution
            .as_ref()
            .context("continuation has no execution services")?;
        // Acceptance is the last fallible operation; UI attachment failures must not invite duplicate input.
        execution
            .scope
            .submit_tui(&execution.worker, request, submission, None)
            .await?;
        Ok(Navigation::Continued {
            flow,
            handle,
            service,
        })
    }

    async fn change_session_project(
        &self,
        change: atman_tui::flow_hub::SessionProjectChange,
        replies: Option<&ControlReplies>,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        let session = self.execution_session(change.session).await?;
        let catalog = session.snapshot().await?.catalog;
        let project = change
            .project
            .as_deref()
            .map(|path| {
                atman_runtime::storage::ProjectContext::for_session_move(
                    &catalog.descriptor.configuration,
                    path,
                    &self.root,
                )
            })
            .transpose()?;
        let root = project.as_ref().map(|project| project.root().to_owned());
        session.set_project(change.expected, project).await?;
        if let Some(replies) = replies {
            let _ = replies.send(TuiCommand::SessionProjectChanged {
                session: change.session,
                project: root,
            });
        }
        self.browse(atman_tui::flow_hub::HubRequest::Flows {
            session: change.session,
            before: None,
        })
        .await
        .context("Project association saved, but refreshing the directory failed; retry or refresh")
    }

    async fn select_management(
        &self,
        change: atman_tui::flow_hub::ManagementSelection,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        self.profile()
            .await?
            .select(
                change.request_id,
                change.expected,
                change.session_id,
                vec![],
            )
            .await?;
        self.browse(atman_tui::flow_hub::HubRequest::Management { grant: None })
            .await
            .context("Management saved, but reading updated details failed; refresh to inspect the current state")
    }

    async fn update_management(
        &self,
        change: atman_runtime::flow_store::profile::ReplaceManagement,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        self.profile().await?.replace(change).await?;
        self.browse(atman_tui::flow_hub::HubRequest::Management { grant: None })
            .await
            .context("Management saved, but reading updated details failed; refresh to inspect the current state")
    }

    async fn create_tui_session(
        self: &Arc<Self>,
        seed: scopes::SessionSeed,
        request: Uuid,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: Arc<atman_runtime::session::FormRegistry>,
    ) -> Result<Navigation> {
        self.start_tui_session(seed, request, controls, forms, false)
            .await
    }

    async fn open_project_directory(
        self: &Arc<Self>,
        path: std::path::PathBuf,
        creation: Uuid,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: Arc<atman_runtime::session::FormRegistry>,
        replies: &ControlReplies,
    ) -> Result<Navigation> {
        let root = self.root.clone();
        let seed = crate::tui_panels::read_only(move || {
            project_picker::prepare(&root, &path, ConfigHub::global()?)
        })
        .await??;
        let directory = seed
            .directory
            .clone()
            .context("Project has no workspace directory")?;
        let _publication = replies
            .begin_publication()
            .context("Project opening was cancelled during shutdown")?;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || project_picker::pin(&root, &directory)).await??;
        self.start_tui_session(seed, creation, controls, forms, true)
            .await
            .context("Project is pinned. Retry opening its Session.")
    }

    async fn start_tui_session(
        self: &Arc<Self>,
        mut seed: scopes::SessionSeed,
        request: Uuid,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: Arc<atman_runtime::session::FormRegistry>,
        discard_when_unused: bool,
    ) -> Result<Navigation> {
        seed.prompt_resolver = Some(Arc::new(
            atman_runtime::rendezvous::FormPromptResolver::new(forms.clone()),
        ));
        let flow = self
            .create_session(seed, request, scopes::CreationMode::Interactive)
            .await?;
        if discard_when_unused {
            self.track_startup_session(flow.session_id.0).await?;
        }
        let Navigation::Focus {
            flow,
            mut handle,
            service,
            ..
        } = self
            .focus(
                flow.into(),
                atman_tui::control::FlowPlacement::Main,
                controls,
                forms,
            )
            .await?
        else {
            bail!("created session has no view attachment")
        };
        let execution = service
            .execution
            .as_ref()
            .context("created session has no execution services")?;
        self.welcome(&execution.scope, &mut handle).await;
        Ok(Navigation::Created {
            flow,
            handle,
            service,
        })
    }

    async fn welcome(&self, scope: &Attachment, handle: &mut TuiHandle) {
        let recent = match self.startup_recent(scope, 5).await {
            Ok(recent) => recent,
            Err(error) => {
                handle.boot_toasts.push(atman_tui::app::ToastNote {
                    id: "session-directory".into(),
                    message: format!("Recent sessions unavailable: {error:#}"),
                    level: atman_tui::app::NoteLevel::Warn,
                    ttl: std::time::Duration::from_secs(10),
                    created: std::time::Instant::now(),
                    position: atman_tui::app::ToastPosition::BottomRight,
                    fading: false,
                    fade_started: None,
                });
                Vec::new()
            }
        };
        handle.startup_card = Some(atman_tui::app::StartupCard {
            version: env!("CARGO_PKG_VERSION").into(),
            recent,
            directory: atman_tui::app::StartupDirectory::Projects,
        });
    }

    async fn submit_controls(
        &self,
        request: atman_tui::flow_hub::OperatorControls,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        use atman_tui::flow_hub::FlowHubPage;
        if request
            .commands
            .iter()
            .any(|command| command.host.is_some())
        {
            return Ok(Box::new(FlowHubPage::SelectedControlResults(Box::new(
                self.selected_controls(request, true).await,
            ))));
        }
        Ok(Box::new(FlowHubPage::ControlBatch(Box::new(
            self.native_controls(request.id, request.commands).await?,
        ))))
    }

    async fn selected_controls(
        &self,
        request: atman_tui::flow_hub::OperatorControls,
        submit: bool,
    ) -> atman_tui::flow_hub::SelectedControlResults {
        use atman_tui::{control::RemoteHost, flow_hub::OperatorControl};
        use futures::StreamExt;

        let mut groups = Vec::<(Option<RemoteHost>, Vec<OperatorControl>)>::new();
        for command in &request.commands {
            if let Some((_, targets)) = groups.iter_mut().find(|(host, _)| host == &command.host) {
                targets.push(command.clone());
            } else {
                groups.push((command.host.clone(), vec![command.clone()]));
            }
        }
        let id = request.id;
        let groups = futures::stream::iter(groups)
            .map(|(host, targets)| async move {
                let result = match &host {
                    Some(host) => {
                        crate::remote_tui::controls::operate(host, id, &targets, submit).await
                    }
                    None if submit => self.native_controls(id, targets).await,
                    None => self.native_control_page(id).await,
                };
                (host, result.map_err(|error| format!("{error:#}")))
            })
            .buffered(4)
            .collect()
            .await;
        atman_tui::flow_hub::SelectedControlResults { request, groups }
    }

    async fn native_controls(
        &self,
        id: uuid::Uuid,
        pending: Vec<atman_tui::flow_hub::OperatorControl>,
    ) -> Result<atman_tui::flow_hub::ControlBatchPage> {
        use atman_runtime::flow_store::{
            control::{ControlAction, ControlRequest},
            inbox::SenderIdentity,
            profile::ControlBatchRequest,
        };
        let sender = SenderIdentity::User(super::USER);
        anyhow::ensure!(
            !id.is_nil() && !pending.is_empty(),
            "Control batch needs an identity and targets"
        );
        let mut targets = std::collections::HashSet::new();
        let mut commands = Vec::with_capacity(pending.len());
        for command in pending {
            anyhow::ensure!(
                !command.target.session_id.0.is_nil()
                    && !command.target.instance_id.0.0.is_nil()
                    && targets.insert(command.target.clone()),
                "Control targets must be distinct valid instances"
            );
            let pause_key = match (command.action, command.pause_key) {
                (ControlAction::ReleasePause, Some(key)) if !key.is_nil() => key,
                (ControlAction::ReleasePause, _) => {
                    anyhow::bail!("Release pause requires a selected pause key")
                }
                (_, Some(_)) => anyhow::bail!("Only Release pause accepts a pause key"),
                (_, None) => uuid::Uuid::from_bytes(*b"atman-user-pause"),
            };
            commands.push(ControlRequest {
                id,
                sender: sender.clone(),
                target: command.target,
                expected_revision: command.expected_revision,
                pause_key: pause_key.into(),
                action: command.action,
            });
        }
        self.profile().await?;
        self.host
            .submit_controls(
                ControlBatchRequest {
                    id,
                    sender,
                    commands,
                },
                |_| Ok(()),
            )
            .await?;
        self.native_control_page(id).await.context(
            "Controls accepted, but reading results failed; retry retains the original request",
        )
    }

    async fn native_control_page(
        &self,
        id: uuid::Uuid,
    ) -> Result<atman_tui::flow_hub::ControlBatchPage> {
        let record = self.operator_control_record(id).await?;
        let issues = self.host.subscribe_controls().borrow().issues.clone();
        Ok(atman_tui::flow_hub::ControlBatchPage { record, issues })
    }

    async fn operator_control_record(
        &self,
        id: Uuid,
    ) -> Result<atman_runtime::flow_store::profile::ControlBatchRecord> {
        self.profile()
            .await?
            .control_batch(
                atman_runtime::flow_store::inbox::SenderIdentity::User(super::USER),
                id,
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("Control batch not found"))
    }

    async fn retry_controls(&self, id: Uuid) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        let record = self.operator_control_record(id).await?;
        self.host
            .submit_controls(
                atman_runtime::flow_store::profile::ControlBatchRequest {
                    id: record.id,
                    sender: record.sender,
                    commands: record.items.into_iter().map(|item| item.request).collect(),
                },
                |_| Ok(()),
            )
            .await?;
        self.browse(atman_tui::flow_hub::HubRequest::ControlBatch { request_id: id })
            .await
    }

    async fn select_default_flow(
        &self,
        change: atman_tui::flow_hub::FlowCatalogSelection,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        if change.remote.is_some() {
            return crate::remote_tui::edit_flow_catalog(change, None).await;
        }
        let session = self.execution_session(change.flow.session_id.0).await?;
        session
            .select_default(change.expected, change.flow.instance_id.clone())
            .await?;
        self.browse(atman_tui::flow_hub::HubRequest::FlowDetails { owner: change.flow }).await
            .context("Default flow saved, but reading updated details failed; refresh to inspect the current state")
    }

    async fn archive_flow(
        &self,
        change: atman_tui::flow_hub::FlowArchiveChange,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        let selection = change.selection;
        if selection.remote.is_some() {
            return crate::remote_tui::edit_flow_catalog(selection, Some(change.archived)).await;
        }
        let session = self.execution_session(selection.flow.session_id.0).await?;
        session
            .set_flow_archived(
                selection.expected,
                selection.flow.instance_id.clone(),
                change.archived,
            )
            .await?;
        self.browse(atman_tui::flow_hub::HubRequest::FlowDetails { owner: selection.flow }).await
            .context("Flow visibility saved, but reading updated details failed; refresh to inspect the current state")
    }

    async fn browse(
        &self,
        request: atman_tui::flow_hub::HubRequest,
    ) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
        use atman_tui::flow_hub::{
            FlowHubPage, HubRequest, PAGE_SIZE, RelationProgress, RelationRange,
        };
        Ok(Box::new(match request {
            request @ (HubRequest::SettingsHosts
            | HubRequest::SettingsHost(_)
            | HubRequest::SettingsCatalog { .. }) => {
                return crate::remote_tui::settings::browse(request).await;
            }
            HubRequest::SessionProject { session } => {
                let summary = self.catalog.overview(session).await?.summary;
                ensure!(
                    summary.trailing_bytes.is_none_or(|bytes| bytes == 0),
                    "Session journal has an incomplete tail"
                );
                FlowHubPage::SessionProject(Box::new(atman_tui::flow_hub::SessionProjectPage::new(
                    session,
                    summary.catalog.context("Session catalog is unavailable")?,
                    summary.title.unwrap_or_else(|| session.to_string()),
                    summary.project_root,
                )))
            }
            HubRequest::RemoteSessionProject { host, session } => {
                return crate::remote_tui::sessions::read_project(host, session).await;
            }
            HubRequest::FlowDetails { owner } => {
                let summary = self.catalog.overview(owner.session_id.0).await?.summary;
                let expected = summary.catalog.context("Session catalog is unavailable")?;
                ensure!(
                    summary.trailing_bytes.is_none_or(|bytes| bytes == 0),
                    "Session journal has an incomplete tail"
                );
                let inspected = self.catalog.inspect_flow(&owner, |_| Ok(())).await?;
                FlowHubPage::FlowDetails(Box::new(atman_tui::flow_hub::FlowDetailsPage {
                    is_default: summary.default_flow.as_ref() == Some(&owner.instance_id),
                    selection: atman_tui::flow_hub::FlowCatalogSelection {
                        flow: owner,
                        expected,
                        remote: None,
                    },
                    title: inspected.descriptor.content.title().into(),
                    recorded_state: atman_tui::flow_hub::FlowRecordedState::Native(
                        inspected.state.state().clone(),
                    ),
                    archived: inspected.archived,
                }))
            }
            HubRequest::RemoteFlowDetails { source, owner } => {
                return crate::remote_tui::read_flow_details(source, owner).await;
            }
            HubRequest::RemoteProject(request) => {
                return crate::remote_tui::projects::read(request).await;
            }
            HubRequest::RemoteWorkflowOutline(request) => {
                return crate::remote_tui::workflow::outline(*request).await;
            }
            HubRequest::ControlHistory { before } => FlowHubPage::ControlHistory(
                self.profile()
                    .await?
                    .control_batches(
                        atman_runtime::flow_store::inbox::SenderIdentity::User(super::USER),
                        before,
                        PAGE_SIZE,
                    )
                    .await?,
            ),
            HubRequest::ControlBatch { request_id } => {
                FlowHubPage::ControlBatch(Box::new(self.native_control_page(request_id).await?))
            }
            HubRequest::SelectedControlResults(request) => FlowHubPage::SelectedControlResults(
                Box::new(self.selected_controls(*request, false).await),
            ),
            HubRequest::Management { grant } => {
                let view = self.profile().await?.snapshot().await?;
                FlowHubPage::Management(Box::new(
                    atman_tui::flow_hub::ManagementPage::new(view, grant)
                        .map_err(anyhow::Error::msg)?,
                ))
            }
            HubRequest::Overview { after } => {
                let page = self
                    .catalog
                    .overview_page(after.clone(), 8, |_| Ok(true), |_| Ok(()))
                    .await?;
                FlowHubPage::Overview(atman_tui::flow_hub::OverviewDirectory::new(after, page))
            }
            HubRequest::SessionOverview { session, after } => {
                ensure!(
                    after
                        .as_ref()
                        .is_none_or(|cursor| cursor.session_id == session),
                    "Overview cursor belongs to another session"
                );
                let overview = self.catalog.overview(session).await?;
                let title = overview
                    .summary
                    .title
                    .unwrap_or_else(|| "This session".into());
                let page = self
                    .catalog
                    .overview_page(after.clone(), 8, |id| Ok(id == session), |_| Ok(()))
                    .await?;
                FlowHubPage::Overview(
                    atman_tui::flow_hub::OverviewDirectory::new(after, page)
                        .for_session(session, title),
                )
            }
            HubRequest::FlowWorkspace { owner } => {
                FlowHubPage::FlowWorkspace(workspaces::binding(&self.catalog, owner).await?)
            }
            HubRequest::RemoteFlowWorkspace { host, owner } => {
                FlowHubPage::FlowWorkspace(crate::remote_tui::read_workspace(host, owner).await?)
            }
            HubRequest::RemoteWorktrees(read) => {
                return crate::remote_tui::worktrees::browse(read).await;
            }
            HubRequest::RemoteInbox {
                host,
                flow,
                side,
                before,
            } => {
                return crate::remote_tui::read_inbox_history(host, flow, side, before).await;
            }
            HubRequest::RemoteLinks {
                source,
                focus,
                range,
            } => {
                return crate::remote_tui::links::read(source, focus, range).await;
            }
            read @ (HubRequest::RemoteWatchers { .. }
            | HubRequest::RemoteWatchCatalog { .. }
            | HubRequest::RemoteProcessSources { .. }) => {
                return crate::remote_tui::watchers::browse(read).await;
            }
            HubRequest::RemoteFlows {
                host,
                session,
                before,
            } => {
                return crate::remote_tui::read_flows(host, session, before).await;
            }
            HubRequest::Workspaces { after } => FlowHubPage::Workspaces(
                workspaces::directory(&self.catalog, self.root.clone(), after).await?,
            ),
            HubRequest::SelectedSessions(_)
            | HubRequest::SelectedActivity(_)
            | HubRequest::SelectedManagement { .. }
            | HubRequest::SelectedHostLinks(_)
            | HubRequest::SelectedWatchCatalog(_)
            | HubRequest::SelectedWorktrees(_) => {
                anyhow::bail!("Selected Hosts require an attached directory mailbox")
            }
            HubRequest::RemoteSessions { host, before } => {
                return crate::remote_tui::sessions::read(host, before).await;
            }
            HubRequest::RemoteManagement { host, grant } => {
                return crate::remote_tui::management::read(host, grant).await;
            }
            HubRequest::Workspace { location } => {
                FlowHubPage::Workspace(workspaces::inspect(location).await?)
            }
            HubRequest::WorkspaceRecord { location, id } => {
                FlowHubPage::WorkspaceRecord(Box::new(workspaces::record(location, id).await?))
            }
            HubRequest::Inbox {
                owner,
                side,
                before,
            } => FlowHubPage::Inbox(
                self.catalog
                    .inbox_page(&owner, side, before, PAGE_SIZE, |_| Ok(()))
                    .await?,
            ),
            HubRequest::WatchCatalog { owner, after } => {
                let page = self
                    .catalog
                    .watch_page(after.clone(), 8, |_| Ok(true), |_| Ok(()))
                    .await?;
                FlowHubPage::Watchers(atman_tui::flow_hub::WatchDirectory::catalog(
                    owner, after, page,
                ))
            }
            HubRequest::ProcessSources { owner } => {
                let sources = self.process_watch_sources(&owner).await?;
                FlowHubPage::ProcessSources { owner, sources }
            }
            HubRequest::Watchers { owner } => {
                return crate::remote_tui::watchers::read_local(&self.catalog, owner).await;
            }
            HubRequest::Sessions { before } => FlowHubPage::Sessions(
                directory::sessions(&self.catalog, &self.root, before, PAGE_SIZE).await?,
            ),
            HubRequest::SessionRemoval {
                session: atman_tui::project_hub::SessionTarget::Remote { host, session },
            } => {
                return crate::remote_tui::sessions::removal(host, session).await;
            }
            HubRequest::SessionRemoval { session } => {
                FlowHubPage::SessionRemoval(directory::removal(&self.root, session).await?)
            }
            HubRequest::ContinuationRemoval { owner } => {
                FlowHubPage::SessionRemoval(self.continuation_removal(owner).await?)
            }
            HubRequest::Flows { session, before } => {
                return directory::flows(&self.catalog, session, before).await;
            }
            HubRequest::LegacyFlows { session, after } => {
                let root = self.root.clone();
                crate::tui_panels::read_only(move || -> Result<_> {
                    let directory = root.join("sessions").join(session.to_string());
                    let history = atman_runtime::projection::flow::LegacyHistory::inspect(
                        &directory.join("events.jsonl"),
                        session,
                    )?;
                    let all = history.flows();
                    let eligible = all
                        .iter()
                        .filter(|owner| after.as_ref().is_none_or(|after| *owner > after))
                        .cloned()
                        .collect::<Vec<_>>();
                    let next =
                        (eligible.len() > PAGE_SIZE).then(|| eligible[PAGE_SIZE - 1].clone());
                    Ok(FlowHubPage::LegacyFlows {
                        session,
                        title: atman_runtime::session_meta::SessionMeta::load(&directory)
                            .and_then(|meta| meta.title)
                            .unwrap_or_else(|| format!("Legacy session {session}")),
                        flows: eligible.into_iter().take(PAGE_SIZE).collect(),
                        next,
                        total: all.len(),
                    })
                })
                .await??
            }
            HubRequest::IndexedHistory { source } => {
                let root = self.root.clone();
                let review = crate::tui_panels::read_only(move || {
                    atman_runtime::history_index::review(&root, &source)
                })
                .await??;
                FlowHubPage::IndexedHistory(Box::new(review))
            }
            HubRequest::Relations {
                session,
                focus,
                range,
            } => {
                let (title, relations, progress) = match &range {
                    RelationRange::Session => {
                        let overview = self.catalog.overview(session).await?;
                        (
                            overview
                                .summary
                                .title
                                .unwrap_or_else(|| session.to_string()),
                            self.catalog.relations(session).await?,
                            None,
                        )
                    }
                    RelationRange::Catalog { before } => {
                        let batch = self.catalog.relation_page(*before, 8, |_| Ok(true)).await?;
                        let mut relations = Vec::new();
                        let mut progress = RelationProgress {
                            scanned: batch.sessions.len(),
                            total: batch.total,
                            next: batch.next,
                            errors: Vec::new(),
                        };
                        for entry in batch.sessions {
                            match entry.relations {
                                Ok(records) => relations.extend(records),
                                Err(error) => progress.errors.push((entry.session_id, error)),
                            }
                        }
                        ("Global".into(), relations, Some(progress))
                    }
                };
                let title = match &focus {
                    Some(flow) => format!(
                        "{title} / links for {}",
                        &flow.instance_id.to_string()[28..]
                    ),
                    None => format!("{title} / all links"),
                };
                let access_grants = self.read_session_access_grants(session).await;
                FlowHubPage::Relations {
                    session,
                    remote: None,
                    focus,
                    title,
                    relations,
                    access_grants,
                    range,
                    progress,
                }
            }
        }))
    }

    async fn focus(
        &self,
        address: ViewAddress,
        placement: atman_tui::control::FlowPlacement,
        controls: mpsc::UnboundedSender<BoundControl>,
        forms: Arc<atman_runtime::session::FormRegistry>,
    ) -> Result<Navigation> {
        let flow = match &address {
            ViewAddress::Directory { .. } => anyhow::bail!("Projects has no Flow to open"),
            ViewAddress::Remote { host, flow } => {
                let command = crate::remote_tui::open_flow(
                    host.clone(),
                    flow.session_id.0,
                    Some(flow.instance_id.0.0),
                    placement,
                    controls,
                )
                .await?;
                return Ok(Navigation::Reply(Box::new(command)));
            }
            ViewAddress::QuestionDraft { .. } => {
                anyhow::bail!("Question draft requires its retained attachment")
            }
            ViewAddress::Instance(flow) => flow,
            ViewAddress::Legacy { session, owner } => {
                let (view, meta) =
                    legacy_selection(&self.root, *session, Some(owner.clone())).await?;
                let (handle, service) = legacy_attachment(view, meta, controls)?;
                return Ok(Navigation::Focus {
                    flow: address,
                    placement,
                    handle: Box::new(handle),
                    service: Box::new(service),
                });
            }
        };
        if let Some(archive) = archived_selection(
            &self.root,
            flow.session_id.0,
            Some(flow.instance_id.clone()),
        )
        .await?
        {
            let (handle, service) = archive_attachment(archive, controls)?;
            return Ok(Navigation::Focus {
                flow: address,
                placement,
                handle: Box::new(handle),
                service: Box::new(service),
            });
        }
        if let Err(error) = self.claim_session(flow.session_id.0).await {
            let error_text = format!("{error:#}");
            let session_id = flow.session_id.0;
            let session_title = self
                .catalog
                .overview(session_id)
                .await
                .ok()
                .and_then(|view| view.summary.title);
            let report = self
                .inspect_handoff_conflict(session_id, error_text.clone())
                .await;
            let conflict = handoff_conflict_for_tui(
                address,
                placement,
                session_id,
                session_title,
                error_text,
                report,
            );
            return Ok(Navigation::Reply(Box::new(TuiCommand::HandoffConflict(
                Box::new(conflict),
            ))));
        }
        let mut scope = self.open_flow_scope(flow).await?;
        scope.executor.tool_ctx.prompt_resolver = Some(Arc::new(
            atman_runtime::rendezvous::FormPromptResolver::new(forms.clone()),
        ));
        let worker = scope.session.open_flow(flow.instance_id.clone()).await?;
        let (handle, service, _) = scope.prepare_tui_view(&worker, controls, &forms).await?;
        Ok(Navigation::Focus {
            flow: address,
            placement,
            handle: Box::new(handle),
            service: Box::new(service),
        })
    }
}

fn map_handoff_peer(
    peer: atman_daemon::peer_transport::HandoffPeerInfo,
) -> atman_tui::handoff_conflict_modal::HandoffPeerDiagnostic {
    atman_tui::handoff_conflict_modal::HandoffPeerDiagnostic {
        process_id: peer.process_id,
        role: peer.role.map(|role| match role {
            atman_proto::hosts::HostRole::Tui => "tui".into(),
            atman_proto::hosts::HostRole::Daemon => "daemon".into(),
        }),
        presentation: peer.presentation.map(|pres| match pres {
            atman_proto::hosts::HostPresentation::Attached => "attached".into(),
            atman_proto::hosts::HostPresentation::Detached => "detached".into(),
            atman_proto::hosts::HostPresentation::Headless => "headless".into(),
        }),
        transport_generation: peer.transport_generation,
        endpoint: peer.endpoint,
        live: peer.live,
        is_self: peer.is_self,
        owns_session: peer.owns_session,
    }
}

fn handoff_conflict_for_tui(
    flow: ViewAddress,
    placement: atman_tui::control::FlowPlacement,
    session_id: Uuid,
    session_title: Option<String>,
    error: String,
    report: Option<atman_daemon::peer_transport::HandoffConflictReport>,
) -> atman_tui::handoff_conflict_modal::HandoffConflict {
    match report {
        Some(report) => atman_tui::handoff_conflict_modal::HandoffConflict {
            flow,
            placement,
            session_id,
            session_title,
            error: report.error,
            current_owner: report.current_owner.map(map_handoff_peer),
            pending_records: report
                .pending_records
                .into_iter()
                .map(
                    |record| atman_tui::handoff_conflict_modal::HandoffRecordDiagnostic {
                        request_id: record.request_id,
                        phase: record.phase,
                        source: map_handoff_peer(record.source),
                        destination: map_handoff_peer(record.destination),
                        has_receipt: record.has_receipt,
                        supersedes: record.supersedes,
                        stale_cleanable: record.stale_cleanable,
                    },
                )
                .collect(),
        },
        None => atman_tui::handoff_conflict_modal::HandoffConflict {
            flow,
            placement,
            session_id,
            session_title,
            error,
            current_owner: None,
            pending_records: Vec::new(),
        },
    }
}

async fn next_panel_completion(views: &mut HashMap<Uuid, ViewServices>) -> Result<()> {
    let pending: Vec<_> = views
        .values_mut()
        .filter_map(|view| view.execution.as_mut())
        .filter(|execution| !execution.controls.can_detach())
        .map(|execution| Box::pin(execution.controls.next_completion()))
        .collect();
    if pending.is_empty() {
        std::future::pending().await
    } else {
        futures::future::select_all(pending).await.0
    }
}

#[cfg(test)]
mod tests;

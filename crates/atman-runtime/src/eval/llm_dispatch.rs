use crate::error::RuntimeError;
use crate::eval::llm_args::LlmNodeArgs;
use crate::eval::llm_context;
use crate::message::{ImageData, Message, MessageOrigin, MessagePart, MessageRole};
use crate::tool::ToolCtx;
use crate::value::AtmanPayload;
use crate::value::Value;

use super::ContextMode;
use super::{
    StreamCallCtx, is_context_overflow_error, parse_context_mode, rebuild_session_llm_messages,
    render_injections, session_context_record_specs, tool_context_working_directory_context,
};
use super::{append_system_context, call_and_maybe_stream};

struct ReservedInjections {
    session: std::sync::Arc<crate::session::Session>,
    ids: Vec<crate::injection::InjectionId>,
    committed: bool,
}

impl Drop for ReservedInjections {
    fn drop(&mut self) {
        if !self.committed {
            self.session.release_reserved_injections(&self.ids);
        }
    }
}

fn omit_oversized_tool_images(messages: &mut [Message], max_bytes: usize) -> usize {
    let mut omitted = 0;
    for message in messages.iter_mut().filter(|message| {
        message.origin == MessageOrigin::Internal && message.role == MessageRole::User
    }) {
        for part in &mut message.parts {
            let MessagePart::Image { source } = part else {
                continue;
            };
            let bytes = match &source.data {
                ImageData::Base64 { data } => Some(
                    (data.len() / 4 * 3)
                        .saturating_sub(data.len() - data.trim_end_matches('=').len()),
                ),
                ImageData::Path { path } | ImageData::Artifact { path, .. } => {
                    std::fs::metadata(path)
                        .ok()
                        .and_then(|info| usize::try_from(info.len()).ok())
                }
            };
            if bytes.is_some_and(|bytes| bytes > max_bytes) {
                let name = crate::attachment_store::display_name(source);
                *part = MessagePart::Text {
                    text: format!(
                        "[Image {name} exceeds the model endpoint's {max_bytes}-byte limit. Inspect a smaller copy for visual details.]"
                    ),
                };
                omitted += 1;
            }
        }
    }
    omitted
}

/// Core LLM dispatch with all side effects.
/// Used as the single implementation behind `llm.call` and higher-level LLM tools.
pub async fn dispatch_llm(args: LlmNodeArgs, ctx: &ToolCtx) -> Value {
    if ctx.instance_publication.is_none()
        || args.call_purpose != crate::context_plan::ContextCallPurpose::General
        || matches!(parse_context_mode(&args.context_mode), ContextMode::None)
    {
        return dispatch_llm_attempt(args, ctx).await;
    }
    loop {
        let value = dispatch_llm_attempt(args.clone(), ctx).await;
        if !matches!(value, Value::Err(RuntimeError::CourseCorrected)) {
            return value;
        }
        if ctx.cancel.is_cancelled() {
            return Value::Err(RuntimeError::Cancelled(
                "instance turn was cancelled".into(),
            ));
        }
    }
}

async fn dispatch_llm_attempt(mut args: LlmNodeArgs, ctx: &ToolCtx) -> Value {
    if let Some(control) = &ctx.goal_control
        && let Err(error) = control.wait(&ctx.cancel).await
    {
        return Value::Err(error);
    }
    let Some(model) = args.model.clone() else {
        return Value::Err(RuntimeError::MissingArg("llm.model".into()));
    };
    let mut system = args.system.clone();
    normalize_working_directory_context(&mut system, request_working_directory(ctx).as_deref());
    if let Some(system) = system.as_mut()
        && system.contains(crate::templates::GIT_CO_AUTHOR_SLOT)
    {
        use crate::templates::{GIT_CO_AUTHOR_PROMPT, GIT_CO_AUTHOR_SLOT};
        let enabled = crate::read_work::capture(|| {
            crate::config_hub::ConfigHub::global()?.git_co_author_enabled()
        })
        .await;
        *system = if matches!(enabled, Ok(Ok(true))) {
            system.replace(GIT_CO_AUTHOR_SLOT, GIT_CO_AUTHOR_PROMPT)
        } else {
            system
                .replace(&format!("{GIT_CO_AUTHOR_SLOT}\n\n"), "")
                .replace(GIT_CO_AUTHOR_SLOT, "")
        };
    }
    let input = args.input.clone();
    let retry_count = args.retry_count;
    let retry_kinds = args.retry_kinds.clone();
    let cache_prompt = args.cache_prompt;
    let context_mode = parse_context_mode(&args.context_mode);
    let user_visible_call = args.call_purpose == crate::context_plan::ContextCallPurpose::General;
    // Non-general calls are runtime implementation details (classification,
    // extraction, branch generation, compaction). Their provider response is
    // consumed by the calling tool and must never become a conversation
    // assistant message, even when the generic `record` argument was omitted.
    let record_response = args.record_response && user_visible_call;
    let watch_active = ctx
        .watch_rules
        .as_ref()
        .is_some_and(crate::streaming::WatchRules::is_active);
    let stream_tx =
        if !user_visible_call || (matches!(context_mode, ContextMode::None) && !watch_active) {
            None
        } else {
            ctx.stream_tx
                .clone()
                .or_else(|| Some(tokio::sync::broadcast::channel(64).0))
        };
    let tool_specs = args.tool_specs.clone();
    let stall_timeout_secs = args.stall_timeout_secs;
    if args.messages_override.is_some() && args.prompt.is_some() {
        return Value::Err(RuntimeError::ToolFailed(
            "llm: cannot specify both `messages:` and `prompt:` (pick one)".into(),
        ));
    }
    if !matches!(context_mode, ContextMode::None) && args.messages_override.is_some() {
        return Value::Err(RuntimeError::ToolFailed(
            "llm: cannot specify both `messages:` and `context:` (pick one)".into(),
        ));
    }
    let providers_reg = ctx
        .providers
        .as_ref()
        .map(|p| (**p).clone())
        .unwrap_or_default();
    if let Some(session) = &ctx.session_runtime
        && let Err(error) = session.bind_provider_registry(&providers_reg)
    {
        return Value::Err(error);
    }
    let input_preferences = ctx
        .session_runtime
        .as_ref()
        .or(ctx.context_records_session.as_ref())
        .and_then(|session| session.input_preferences());
    let input_model = input_preferences
        .as_ref()
        .and_then(|settings| settings.model.as_deref());
    let model_config = providers_reg
        .models()
        .model_call_config_for_input(&model, input_model);
    let provider = match providers_reg.resolve_call(&model_config) {
        Ok(provider) => provider,
        Err(error) => return Value::Err(error),
    };
    let Some(provider) = provider else {
        if let Some(pname) = model_config.provider()
            && !model_config.provider_enabled()
        {
            return Value::Err(RuntimeError::ToolFailed(format!(
                "provider `{pname}` is disabled — enable it in Provider Manager"
            )));
        }
        return Value::Err(RuntimeError::ToolFailed(format!(
            "no provider registered for model `{model}`"
        )));
    };
    let model = model_config.info.name.clone();
    if let Some(limit) = provider.capabilities().max_tools
        && tool_specs.len() > limit
    {
        return Value::Err(RuntimeError::ToolFailed(format!(
            "invalid request: model `{model}` on provider `{}` has {} tools, exceeding the configured API limit of {limit}; move suitable tools to deferred_tools, or narrow the explicit tool selectors",
            provider.name(),
            tool_specs.len(),
        )));
    }
    let api_model = model_config.api_model.clone();
    let has_messages_override = args.messages_override.is_some();
    let turn_id = ctx
        .turn_id
        .clone()
        .unwrap_or_else(crate::event::TurnId::now);
    let model_info = model_config.info.clone();
    if model_info.context_budget == 0 {
        return Value::Err(RuntimeError::ToolFailed(format!(
            "model `{model}` is not registered in config.toml — add a [models.{model}] section with context_budget before using it"
        )));
    }
    let claimed_submissions = if args.call_purpose
        == crate::context_plan::ContextCallPurpose::General
        && let Some(session) = ctx.deferred_input_session.as_ref()
    {
        let accepts_images = model_info.capabilities.input_modalities.is_empty()
            || model_info
                .capabilities
                .input_modalities
                .contains(&crate::provider::InputModality::Image);
        let mut claimed = session.claim_deferred_form_answers_for_llm(&turn_id);
        claimed.extend(session.claim_queued_submissions_for_llm(&turn_id, accepts_images));
        if ctx.session_runtime.is_none()
            && let Some(messages) = ctx.session_messages_handle.as_ref()
        {
            messages.lock().unwrap().extend(claimed.iter().cloned());
        }
        claimed
    } else {
        Vec::new()
    };
    if ctx.session_runtime.is_some()
        || (matches!(ctx.history_segment, crate::tool::HistorySegment::Spawned)
            && ctx.session_messages_handle.is_some())
    {
        append_system_context(
            &mut system,
            vec![crate::context_plan::CONTEXT_RECORD_INSTRUCTIONS.to_string()],
        );
        if let Err(error) = sync_runtime_context_records(ctx, &turn_id).await {
            return Value::Err(error);
        }
    }
    if let Some(budget) = args.context_budget {
        if let Some(p) = args.prompt.as_mut() {
            let (truncated, stat) =
                super::truncate_prompt_to_budget_tracked(std::mem::take(p), budget);
            *p = truncated;
            if let (Some(sink), Some(stat)) = (ctx.events.as_ref(), stat) {
                sink.emit(crate::event::Event::ContextTruncated {
                    turn_id: ctx.turn_id.clone(),
                    flow_run_id: ctx.flow_run_id.clone(),
                    original_chars: stat.original_chars as u64,
                    result_chars: stat.result_chars as u64,
                    dropped_chars: stat.dropped_chars as u64,
                    budget_tokens: stat.budget_tokens,
                });
            }
        }
    }
    let compaction_budget = crate::compaction::CompactionBudgetContext {
        fixed_input_tokens: Some(crate::context_plan::estimate_fixed_input_tokens(
            &system,
            &tool_specs,
        )),
    };
    if !matches!(context_mode, ContextMode::None)
        && !has_messages_override
        && let Some(session) = ctx.session_runtime.as_ref()
    {
        crate::compaction::start_auto_compact_with_budget(
            session.clone(),
            model.clone(),
            providers_reg.clone(),
            compaction_budget,
        )
        .await;
    }
    let uses_managed_context = !matches!(context_mode, ContextMode::None) && !has_messages_override;
    let uses_spawned_context = uses_managed_context
        && ctx.session_runtime.is_none()
        && matches!(ctx.history_segment, crate::tool::HistorySegment::Spawned)
        && ctx.session_messages_handle.is_some();
    let mut compact_guard = if uses_managed_context {
        if let Some(session) = ctx.session_runtime.as_ref() {
            Some(session.acquire_compact_lock_owned().await)
        } else if uses_spawned_context {
            match ctx.compact_lock_handle.as_ref() {
                Some(lock) => Some(lock.clone().lock_owned().await),
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };
    let compact_operation = ctx.goal_control.as_ref().map(|control| control.try_enter());
    if compact_operation.as_ref().is_none_or(Option::is_some)
        && uses_spawned_context
        && compact_guard.is_some()
        && let Some(messages) = ctx.session_messages_handle.as_ref()
        && let Some(result) = crate::compaction::maybe_auto_compact_handle_locked(
            messages,
            &model,
            &providers_reg,
            compaction_budget,
            false,
        )
        .await
    {
        record_spawned_compaction(ctx, &result);
    }
    drop(compact_operation);
    if uses_managed_context
        && args.call_purpose == crate::context_plan::ContextCallPurpose::General
        && let Some(binding) = &ctx.instance_publication
    {
        let accepts_images = model_info.capabilities.input_modalities.is_empty()
            || model_info
                .capabilities
                .input_modalities
                .contains(&crate::provider::InputModality::Image);
        let Some(guard) = compact_guard.take() else {
            return Value::Err(RuntimeError::ToolFailed(
                "instance inbox pickup requires the context lock".into(),
            ));
        };
        match binding
            .worker
            .receive_context(binding.lease.clone(), ctx.clone(), accepts_images, guard)
            .await
        {
            Ok(guard) => compact_guard = Some(guard),
            Err(error) => {
                return Value::Err(RuntimeError::ToolFailed(format!(
                    "instance inbox pickup failed: {error}"
                )));
            }
        }
    }
    let llm_context = match llm_context::build_llm_context(
        &args,
        context_mode,
        ctx.session_runtime.as_ref(),
        ctx.session_messages_handle.as_ref(),
        &turn_id,
        ctx.events.as_ref(),
        ctx.flow_run_id.as_ref(),
    ) {
        Ok(context) => context,
        Err(v) => return v,
    };
    let mut final_messages = llm_context.messages;
    let mut context_latest_epoch = llm_context.context_latest_epoch;
    if has_messages_override
        || matches!(context_mode, ContextMode::None)
        || (ctx.session_runtime.is_none() && ctx.session_messages_handle.is_none())
    {
        final_messages.extend(claimed_submissions);
    }
    let prompt_for_budget = llm_context.budget_text;
    let session_messages_len = llm_context.session_messages_len;
    if let Some(session) = ctx.session_runtime.as_ref()
        && let Some(l3_or_l2) = session.peek_pending_l2_or_higher(&turn_id)
        && matches!(l3_or_l2.level, crate::injection::InjectionLevel::L3Redirect)
        && let Some(target) = &l3_or_l2.redirect_target
    {
        session.mark_injection_consumed(&l3_or_l2.id);
        return Value::Err(RuntimeError::Redirect(target.clone()));
    }
    let mut reserved_messages = Vec::new();
    let mut reserved_guard = ctx.session_runtime.as_ref().and_then(|session| {
        let injections = session.reserve_injections_for_call(
            &turn_id,
            args.call_purpose == crate::context_plan::ContextCallPurpose::General,
        );
        if injections.is_empty() {
            return None;
        }
        let ids = injections
            .iter()
            .map(|injection| injection.id.clone())
            .collect();
        for injection in injections {
            let mut message = crate::message::Message::user_text(
                turn_id.clone(),
                render_injections(std::slice::from_ref(&injection)),
            );
            message.origin = crate::message::MessageOrigin::Interjection;
            final_messages.push(message.clone());
            reserved_messages.push((injection, message));
        }
        Some(ReservedInjections {
            session: session.clone(),
            ids,
            committed: false,
        })
    });
    let mut notifications = if uses_managed_context
        && args.call_purpose == crate::context_plan::ContextCallPurpose::General
    {
        use crate::goal::NotificationReceipt;
        [
            ctx.result_inbox()
                .and_then(|inbox| inbox.reserve())
                .map(NotificationReceipt::Child),
            ctx.watch_hub
                .as_ref()
                .and_then(|hub| hub.reserve())
                .map(NotificationReceipt::Watcher),
        ]
        .into_iter()
        .flatten()
        .map(|receipt| {
            let message = receipt.message(turn_id.clone());
            final_messages.push(message.clone());
            (receipt, message)
        })
        .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut notifications_committed = false;
    let mut reserved_suffix_len = reserved_messages.len() + notifications.len();
    let prompt = prompt_for_budget;
    let mut rewrite_used = false;
    if let Some(safety) = ctx.safety.as_ref()
        && safety.enabled
    {
        let scan_text = final_messages
            .last()
            .map(|m| m.text_concat())
            .unwrap_or_else(|| prompt.clone());
        let verdict = match safety.classifier.scan(&scan_text).await {
            Ok(v) => v,
            Err(e) => {
                crate::notify!(warn, "safety scan skipped: {e}");
                crate::safety::ScanVerdict::Pass
            }
        };
        if !verdict.is_pass()
            && let Some(sink) = ctx.events.as_ref()
        {
            let action = match (&verdict, safety.mode) {
                (crate::safety::ScanVerdict::Deny(_), crate::safety::SafetyMode::Deny) => "blocked",
                _ => "warned",
            };
            for category in verdict.categories() {
                sink.emit(crate::event::Event::ContentFilterHit {
                    turn_id: Some(turn_id.clone()),
                    flow_run_id: ctx.flow_run_id.clone(),
                    provider: safety.classifier.kind().to_string(),
                    model: model.clone(),
                    category: category.clone(),
                    action: action.to_string(),
                });
            }
        }
        if verdict.is_deny() && safety.mode == crate::safety::SafetyMode::Deny {
            let cats = verdict.categories().join(", ");
            return Value::Err(RuntimeError::ToolFailed(format!(
                "safety: content_filter blocked prompt (categories: {cats})"
            )));
        }
    }
    let mut retry_base_messages = final_messages.clone();
    let can_rebuild_from_managed_context = uses_managed_context
        && (ctx.session_runtime.is_some() || (uses_spawned_context && compact_guard.is_some()));
    let mut compact_after_overflow_used = false;
    let mut saw_context_overflow = false;
    let mut last_err: Option<RuntimeError> = None;
    let retry_kinds_ref = retry_kinds.as_ref();
    let has_images = final_messages.iter().any(|message| {
        message
            .parts
            .iter()
            .any(|part| matches!(part, crate::message::MessagePart::Image { .. }))
    });
    if has_images
        && !model_info.capabilities.input_modalities.is_empty()
        && !model_info
            .capabilities
            .input_modalities
            .contains(&crate::provider::InputModality::Image)
    {
        return Value::Err(RuntimeError::AttachmentError {
            reason: format!("model `{model}` does not advertise image input support"),
        });
    }
    if final_messages.iter().any(|message| {
        message
            .parts
            .iter()
            .any(|part| matches!(part, crate::message::MessagePart::Audio { .. }))
    }) && let Err(error) = crate::audio::validate_route(&model_config, Some(provider.as_ref()))
    {
        return Value::Err(error);
    }
    let requested_reasoning = args
        .reasoning
        .clone()
        .unwrap_or_else(|| model_info.reasoning.clone());
    let mut reasoning = match model_config.resolve_reasoning(&requested_reasoning) {
        Ok(reasoning) => reasoning,
        Err(error) => {
            let error =
                RuntimeError::ToolFailed(format!("model `{model}` reasoning config: {error}"));
            if let Some(sink) = ctx.events.as_ref() {
                sink.emit(crate::event::Event::LlmCall {
                    model: model.clone(),
                    provider: provider.name().to_string(),
                    context_plan_id: None,
                    context_epoch: None,
                    context_tokens: None,
                    usage_source: None,
                    context_call_purpose: Some(args.call_purpose),
                    context_call_identity: Some(
                        crate::context_plan::ContextCallIdentity::from_tool_context(ctx),
                    ),
                    context_cache: None,
                    assistant_tool_batch_width: None,
                    usage: crate::provider::TokenUsage::default(),
                    wallclock_ms: 0,
                    ttft_ms: None,
                    tokens_per_second: None,
                    status: crate::event::LlmCallStatus::Errored {
                        message: error.to_string(),
                    },
                    run_id: ctx.flow_run_id.clone(),
                    node_id: ctx.current_node_id.clone(),
                });
            }
            send_llm_diagnostic(
                ctx,
                crate::notify::NotifyLevel::Error,
                format!("LLM call failed: {error}"),
                user_visible_call,
            );
            return Value::Err(error);
        }
    };
    let mut signature_retries: u32 = 0;
    let mut media_size_retry_used = false;
    // single_attempt advances the attempt number within one logical call.
    let mut live_call = None;
    'llm_attempts: loop {
        for attempt in 0..=retry_count {
            let goal_operation = if let Some(control) = &ctx.goal_control {
                let held_context = compact_guard.take().is_some();
                let operation = match control.enter(&ctx.cancel).await {
                    Ok(operation) => operation,
                    Err(error) => return Value::Err(error),
                };
                if held_context {
                    compact_guard = if let Some(session) = ctx.session_runtime.as_ref() {
                        Some(session.acquire_compact_lock_owned().await)
                    } else if let Some(lock) = ctx.compact_lock_handle.as_ref() {
                        Some(lock.clone().lock_owned().await)
                    } else {
                        None
                    };
                }
                Some(operation)
            } else {
                None
            };
            if !notifications_committed && !notifications.is_empty() {
                let publish = || {
                    if ctx.cancel.is_cancelled() {
                        return Err(RuntimeError::Cancelled(
                            "turn ended before notification pickup".into(),
                        ));
                    }
                    for (receipt, message) in &notifications {
                        let committed = if let Some(session) = &ctx.session_runtime {
                            session.commit_notification(receipt, message.clone())?
                        } else {
                            receipt.commit(|| {
                                crate::tools::session::append_message_to_context(
                                    ctx,
                                    message.clone(),
                                )
                            })?
                        };
                        if !committed {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                };
                let committed = if let Some(control) = &ctx.goal_control {
                    control.with_background_gate(publish)
                } else {
                    Some(publish())
                };
                match committed {
                    Some(Ok(true)) => notifications_committed = true,
                    Some(Ok(false)) => {
                        return Value::Err(RuntimeError::Cancelled(
                            "notification scope changed before pickup".into(),
                        ));
                    }
                    Some(Err(error)) => return Value::Err(error),
                    None => {
                        // Finishing a user pause must not wait for Resume or consume new work.
                        if ctx
                            .goal_control
                            .as_ref()
                            .is_some_and(|control| control.is_finishing())
                        {
                            final_messages.truncate(final_messages.len() - notifications.len());
                            notifications.clear();
                            reserved_suffix_len = reserved_messages.len();
                            retry_base_messages = final_messages.clone();
                            continue 'llm_attempts;
                        }
                        // Pause may race with acquiring the context lock. Never await its gate while holding that lock.
                        drop(compact_guard.take());
                        drop(goal_operation);
                        if let Err(error) =
                            ctx.goal_control.as_ref().unwrap().wait(&ctx.cancel).await
                        {
                            return Value::Err(error);
                        }
                        compact_guard = if let Some(session) = &ctx.session_runtime {
                            Some(session.acquire_compact_lock_owned().await)
                        } else if let Some(lock) = &ctx.compact_lock_handle {
                            Some(lock.clone().lock_owned().await)
                        } else {
                            None
                        };
                        continue 'llm_attempts;
                    }
                }
            }
            let mut sanitized_messages =
                crate::message::normalize_tool_pairs_for_model(&final_messages);
            let media_size_limit = provider.reported_media_size_limit(&api_model);
            if let Some(max_bytes) = media_size_limit {
                omit_oversized_tool_images(&mut sanitized_messages, max_bytes);
            }
            for message in &mut sanitized_messages {
                for part in &mut message.parts {
                    if let crate::message::MessagePart::Image { source } = part
                        && matches!(source.detail, crate::provider::ImageDetail::Auto)
                    {
                        source.detail = model_info.image_detail;
                    }
                }
            }
            let req = crate::provider::LlmRequest {
                model: api_model.clone(),
                messages: sanitized_messages,
                system: system.clone(),
                input: input.clone(),
                schema: None,
                cache_prompt,
                prompt_cache_key: None,
                tools: tool_specs.clone(),
                reasoning: reasoning.clone(),
                stall_timeout_secs,
            };
            let context_epoch = ctx
                .session_runtime
                .as_ref()
                .and_then(|session| session.context_epoch())
                .or_else(|| ctx.context_epoch_seed());
            let context_epoch = llm_context::projected_context_epoch(
                context_latest_epoch.as_deref(),
                context_epoch,
            );
            let context_plan = crate::context_plan::ModelContextPlan::for_provider_call(
                req,
                args.call_purpose,
                crate::context_plan::ContextCallIdentity::from_tool_context(ctx),
                provider.name(),
                provider.capabilities(),
                context_epoch.as_deref(),
            );
            let context_plan_id = context_plan.id().clone();
            let context_epoch = context_plan.cache_plan().epoch.clone();
            let context_tokens = context_plan.token_lanes().clone();
            let context_call_purpose = context_plan.call_purpose();
            let context_call_identity = context_plan.call_identity().clone();
            let context_prefix = provider
                .context_prefix(context_plan.request())
                .or_else(|_| {
                    crate::context_plan::ContextPrefixSnapshot::provider_neutral(
                        context_plan.request(),
                    )
                })
                .expect("provider-neutral context prefix serialization");
            let context_cache = if let Some(session) = ctx.session_runtime.as_ref() {
                session.observe_context_prefix(
                    provider.name(),
                    &api_model,
                    context_call_purpose,
                    context_call_identity.clone(),
                    context_prefix,
                )
            } else if let Some(tracker) = ctx.context_prefix_tracker.as_ref() {
                tracker
                    .lock()
                    .expect("context prefix lock poisoned")
                    .observe(
                        context_call_purpose,
                        context_call_identity.clone(),
                        provider.name(),
                        &api_model,
                        context_prefix,
                    )
            } else {
                context_prefix.initial_observation()
            };
            let estimated_input = context_plan.estimated_input_tokens();
            let start = std::time::Instant::now();
            if let Some(guard) = reserved_guard.as_mut()
                && !guard.committed
            {
                if !guard.session.commit_reserved_injections(&reserved_messages) {
                    return Value::Err(RuntimeError::Cancelled(
                        "turn ended before injection pickup".into(),
                    ));
                }
                guard.committed = true;
            }
            if user_visible_call
                && live_call.is_none()
                && let Some((binding, run)) = ctx
                    .instance_publication
                    .as_ref()
                    .zip(ctx.flow_run_id.as_ref())
            {
                live_call = binding.worker.begin_live_call(
                    binding.lease.clone(),
                    run.clone(),
                    model.clone(),
                );
            }
            let mut outcome = call_and_maybe_stream(
                provider.as_ref(),
                context_plan.into_request(),
                StreamCallCtx {
                    live: live_call.clone(),
                    correction: ctx.instance_publication.as_ref().filter(|_| {
                        uses_managed_context
                            && user_visible_call
                            && !matches!(ctx.history_segment, crate::tool::HistorySegment::Spawned)
                    }),
                    session: ctx.session_runtime.as_deref(),
                    stream_tx: stream_tx.clone(),
                    flow_run_id: ctx.flow_run_id.as_ref(),
                    agent_entry: user_visible_call
                        .then_some(ctx.agent_entry.as_ref())
                        .flatten(),
                    event_sink: ctx.events.as_ref(),
                    turn_id: ctx.turn_id.clone(),
                },
                ctx.watch_rules.clone(),
            )
            .await;
            if args.record_response
                && ctx.instance_publication.is_some()
                && outcome.is_ok()
                && let Some(live_call) = &live_call
            {
                live_call.mark_publication_pending();
            }
            let defer_final_candidate =
                matches!(ctx.history_segment, crate::tool::HistorySegment::Root)
                    && outcome.as_ref().is_ok_and(|message| {
                        crate::tools::final_answer::normalized_for_history(&message.message)
                            .is_some()
                    });
            if args.record_response
                && !defer_final_candidate
                && let Ok(message) = &mut outcome
                && let Some(normalized) =
                    crate::tools::final_answer::normalized_for_history(&message.message)
            {
                message.message = normalized;
            }
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let provider_usage = outcome
                .as_ref()
                .map(|am| am.token_usage.clone())
                .unwrap_or_default();
            let estimated_output = outcome
                .as_ref()
                .map(|am| crate::provider::estimate_tokens(&am.text_concat()))
                .unwrap_or(0);
            let assistant_tool_batch_width = outcome.as_ref().ok().map(|message| {
                message
                    .message
                    .parts
                    .iter()
                    .filter(|part| matches!(part, crate::message::MessagePart::ToolUse { .. }))
                    .count() as u64
            });
            let (usage, usage_source) = crate::context_plan::reconcile_token_usage(
                &provider_usage,
                estimated_input,
                estimated_output,
            );
            let status = match &outcome {
                Ok(_) => crate::event::LlmCallStatus::Ok,
                Err(error) => crate::event::LlmCallStatus::Errored {
                    message: error.to_string(),
                },
            };
            let (ttft_ms, tps) = match &outcome {
                Ok(am) => (am.timing.ttft_ms, am.timing.tokens_per_second(usage.output)),
                Err(_) => (None, None),
            };
            if let Some(sink) = ctx.events.as_ref() {
                sink.emit(crate::event::Event::LlmCall {
                    model: model.clone(),
                    provider: provider.name().to_string(),
                    context_plan_id: Some(context_plan_id.clone()),
                    context_epoch: Some(context_epoch),
                    context_tokens: Some(context_tokens.clone()),
                    usage_source: Some(usage_source),
                    context_call_purpose: Some(context_call_purpose),
                    context_call_identity: Some(context_call_identity.clone()),
                    context_cache: Some(context_cache),
                    assistant_tool_batch_width,
                    usage: usage.clone(),
                    wallclock_ms: elapsed_ms,
                    ttft_ms,
                    tokens_per_second: tps,
                    status,
                    run_id: ctx.flow_run_id.clone(),
                    node_id: ctx.current_node_id.clone(),
                });
            }
            if let Some(tx) = stream_tx.as_ref() {
                let _ = tx.send(crate::stream::StreamFrame::LlmCallStats {
                    model: model.clone(),
                    provider: provider.name().to_string(),
                    context_call_purpose,
                    context_call_scope: context_call_identity.scope,
                    input_tokens: usage.input,
                    output_tokens: usage.output,
                    cache_read: usage.cached_input,
                    cache_write: usage.cache_write,
                    ttft_ms: ttft_ms.unwrap_or(0),
                    tokens_per_second: tps.unwrap_or(0.0),
                    wallclock_ms: elapsed_ms,
                    run_id: ctx.flow_run_id.as_ref().map(|r| r.0.to_string()),
                    node_id: ctx.current_node_id.clone(),
                });
            }
            if let Some(session) = ctx.session_runtime.as_ref()
                && !matches!(context_mode, ContextMode::None)
                && outcome.is_ok()
            {
                session.record_context_plan_call(
                    provider.name(),
                    &model,
                    context_plan_id,
                    context_call_purpose,
                    context_call_identity,
                    matches!(
                        usage_source,
                        crate::context_plan::TokenUsageSource::Provider
                            | crate::context_plan::TokenUsageSource::Mixed
                    )
                    .then_some(&context_tokens),
                    &usage,
                    ttft_ms,
                    tps,
                );
            }
            match outcome {
                Ok(am) => {
                    if let Some(exposures) = ctx.model_tool_exposures.as_ref() {
                        exposures.register_scoped_response(
                            ctx.flow_run_id.as_ref(),
                            &am.message,
                            tool_specs.iter().map(|tool| tool.name.as_str()),
                            crate::tool::ToolRequestAuthorization {
                                mcp: Some(args.mcp_scope.clone()),
                                catalog: args.deferred_catalog.clone(),
                            },
                        );
                    }
                    if last_err.is_some() {
                        send_llm_diagnostic(
                            ctx,
                            crate::notify::NotifyLevel::Success,
                            "LLM call recovered after retry".into(),
                            user_visible_call,
                        );
                    }
                    if let Some(session) = ctx.session_runtime.as_ref()
                        && record_response
                        && !matches!(context_mode, ContextMode::None)
                        && !defer_final_candidate
                    {
                        if !has_messages_override {
                            drop(compact_guard.take());
                        }
                        let _append_compact_guard = session.acquire_compact_lock().await;
                        if ctx.instance_publication.is_some() {
                            if let Err(error) =
                                crate::tools::session::commit_llm_response_to_context(
                                    ctx,
                                    am.message.clone(),
                                    live_call.clone(),
                                )
                                .await
                            {
                                return Value::Err(error);
                            }
                        } else {
                            session.append_message(am.message.clone(), ctx.flow_run_id.clone());
                        }
                        drop(_append_compact_guard);
                        crate::compaction::start_auto_compact_with_budget(
                            session.clone(),
                            model.clone(),
                            providers_reg.clone(),
                            compaction_budget,
                        )
                        .await;
                    } else if record_response && uses_spawned_context && !defer_final_candidate {
                        if let Err(error) = crate::tools::session::commit_message_to_context(
                            ctx,
                            am.message.clone(),
                        )
                        .await
                        {
                            return Value::Err(error);
                        }
                        drop(compact_guard.take());
                    }
                    drop(compact_guard.take());
                    drop(goal_operation);
                    if let Some(control) = &ctx.goal_control
                        && let Err(error) = control.wait(&ctx.cancel).await
                    {
                        return Value::Err(error);
                    }
                    if args.return_response {
                        let producer = if !record_response
                            && !defer_final_candidate
                            && matches!(ctx.history_segment, crate::tool::HistorySegment::Root)
                        {
                            live_call
                                .as_ref()
                                .and_then(|call| call.defer_provider_draft())
                        } else {
                            None
                        };
                        let stop_reason = match am.stop_reason {
                            crate::provider::StopReason::End => "end",
                            crate::provider::StopReason::ToolUse => "tool_use",
                            crate::provider::StopReason::Length => "length",
                            crate::provider::StopReason::Cancelled => "cancelled",
                        };
                        return Value::Struct(vec![
                            (
                                "has_text".into(),
                                Value::Bool(!am.message.text_concat().trim().is_empty()),
                            ),
                            (
                                "has_thinking".into(),
                                Value::Bool(am.message.parts.iter().any(|part| {
                                    matches!(part, crate::message::MessagePart::Thinking { .. })
                                })),
                            ),
                            (
                                "message".into(),
                                Value::Host(AtmanPayload::from_provider(am.message, producer)),
                            ),
                            ("stop_reason".into(), Value::Str(stop_reason.into())),
                        ]);
                    }
                    if !matches!(context_mode, ContextMode::None) {
                        return Value::Host(AtmanPayload::Message(am.message.clone()));
                    }
                    return crate::provider::assistant_message_to_value(&am);
                }
                Err(e) => {
                    drop(goal_operation);
                    if matches!(
                        e,
                        RuntimeError::Cancelled(_)
                            | RuntimeError::Redirect(_)
                            | RuntimeError::L2Restart { .. }
                            | RuntimeError::CourseCorrected
                            | RuntimeError::Aborted(_)
                    ) {
                        return Value::Err(e);
                    }
                    send_llm_diagnostic(
                        ctx,
                        crate::notify::NotifyLevel::Warn,
                        format!("LLM call failed: {e}"),
                        user_visible_call,
                    );
                    if let RuntimeError::MediaSizeLimit { max_bytes } = &e
                        && !media_size_retry_used
                        && media_size_limit.is_none_or(|limit| *max_bytes < limit)
                        && omit_oversized_tool_images(&mut final_messages, *max_bytes) > 0
                    {
                        media_size_retry_used = true;
                        last_err = Some(e);
                        continue 'llm_attempts;
                    }
                    if is_context_overflow_error(&e)
                        && can_rebuild_from_managed_context
                        && !compact_after_overflow_used
                    {
                        compact_after_overflow_used = true;
                        saw_context_overflow = true;
                        // Never suspend on a goal gate while holding the context lock.
                        drop(compact_guard.take());
                        let _compact_operation = if let Some(control) = &ctx.goal_control {
                            match control.enter(&ctx.cancel).await {
                                Ok(operation) => Some(operation),
                                Err(error) => return Value::Err(error),
                            }
                        } else {
                            None
                        };
                        if uses_spawned_context && let Some(lock) = ctx.compact_lock_handle.as_ref()
                        {
                            compact_guard = Some(lock.clone().lock_owned().await);
                        }
                        if let Some(tx) = stream_tx.as_ref() {
                            let _ = tx.send(crate::stream::StreamFrame::Note(
                                "context overflow — compacting and retrying".into(),
                            ));
                        }
                        if let Some(session) = ctx.session_runtime.as_ref() {
                            session.request_manual_compact();
                            drop(compact_guard.take());
                            crate::compaction::maybe_auto_compact_with_budget(
                                session,
                                &model,
                                &providers_reg,
                                compaction_budget,
                            )
                            .await;
                            final_messages = rebuild_session_llm_messages(
                                session,
                                context_mode,
                                &turn_id,
                                Some(prompt.as_str()),
                                &retry_base_messages[session_messages_len
                                    ..retry_base_messages.len() - reserved_suffix_len],
                            );
                            context_latest_epoch =
                                llm_context::project_context_records(&mut final_messages, &args);
                            last_err = Some(e);
                            continue 'llm_attempts;
                        }
                        if let Some(messages) = ctx.session_messages_handle.as_ref()
                            && let Some(result) =
                                crate::compaction::maybe_auto_compact_handle_locked(
                                    messages,
                                    &model,
                                    &providers_reg,
                                    compaction_budget,
                                    true,
                                )
                                .await
                        {
                            record_spawned_compaction(ctx, &result);
                            match llm_context::build_llm_context(
                                &args,
                                context_mode,
                                None,
                                Some(messages),
                                &turn_id,
                                ctx.events.as_ref(),
                                ctx.flow_run_id.as_ref(),
                            ) {
                                Ok(context) => {
                                    final_messages = context.messages;
                                    context_latest_epoch = context.context_latest_epoch;
                                }
                                Err(value) => return value,
                            }
                            last_err = Some(e);
                            continue 'llm_attempts;
                        }
                    }
                    if is_context_overflow_error(&e) {
                        last_err = Some(e);
                        break;
                    }
                    if !rewrite_used
                        && let Some(safety) = ctx.safety.as_ref()
                        && safety.enabled
                        && safety.auto_rewrite
                        && matches!(e.kind(), crate::error::ErrorKind::ContentFilter)
                    {
                        rewrite_used = true;
                        if let Some(last) = final_messages.last_mut()
                            && let Some(part) = last.parts.iter_mut().find_map(|p| match p {
                                crate::message::MessagePart::Text { text } => Some(text),
                                _ => None,
                            })
                        {
                            *part = format!(
                                "Please rewrite the following in a neutral, safety-compliant way and answer it:\n{part}"
                            );
                        }
                        if let Some(sink) = ctx.events.as_ref() {
                            sink.emit(crate::event::Event::ContentFilterHit {
                                turn_id: Some(turn_id.clone()),
                                flow_run_id: ctx.flow_run_id.clone(),
                                provider: provider.name().to_string(),
                                model: model.clone(),
                                category: "auto_rewrite".to_string(),
                                action: "rewritten".to_string(),
                            });
                        }
                        if let Some(tx) = stream_tx.as_ref() {
                            let _ = tx.send(crate::stream::StreamFrame::Note(
                                "safety auto-rewrite triggered".into(),
                            ));
                        }
                        last_err = Some(e);
                        continue;
                    }
                    if matches!(e, RuntimeError::ThinkingSignatureMissing) {
                        signature_retries += 1;
                        if signature_retries < 3 {
                            if let Some(tx) = stream_tx.as_ref() {
                                let _ = tx.send(crate::stream::StreamFrame::LlmRetry);
                            }
                            crate::notify!(
                                info,
                                location = Inline,
                                "thinking signature missing — retry {signature_retries}/3"
                            );
                            last_err = Some(e);
                            continue 'llm_attempts;
                        }
                        if !matches!(reasoning, crate::provider::ReasoningSelection::Auto { .. }) {
                            last_err = Some(e);
                            break 'llm_attempts;
                        }
                        reasoning = crate::provider::ReasoningSelection::Disabled;
                        if let Some(tx) = stream_tx.as_ref() {
                            let _ = tx.send(crate::stream::StreamFrame::LlmRetry);
                        }
                        crate::notify!(
                            warn,
                            location = Inline,
                            "thinking signature missing after 3 retries; disabling thinking…"
                        );
                        if let Some(tx) = stream_tx.as_ref() {
                            let _ = tx.send(crate::stream::StreamFrame::Note(
                                "thinking disabled after 3 signature failures".into(),
                            ));
                        }
                        last_err = Some(e);
                        continue 'llm_attempts;
                    }
                    if attempt < retry_count {
                        let kind = e.kind();
                        let should_retry = match &retry_kinds_ref {
                            Some(allowed) => allowed.contains(&kind),
                            None => matches!(
                                kind,
                                crate::error::ErrorKind::RateLimit
                                    | crate::error::ErrorKind::Timeout
                                    | crate::error::ErrorKind::ProviderDown
                                    | crate::error::ErrorKind::Transient
                            ),
                        };
                        if !should_retry {
                            last_err = Some(e);
                            break;
                        }
                        if matches!(
                            kind,
                            crate::error::ErrorKind::RateLimit
                                | crate::error::ErrorKind::Timeout
                                | crate::error::ErrorKind::ProviderDown
                                | crate::error::ErrorKind::Transient
                        ) {
                            let delay_ms = 1000u64 << attempt;
                            send_llm_diagnostic(
                                ctx,
                                crate::notify::NotifyLevel::Warn,
                                format!(
                                    "{} — retry {}/{} in {}s…",
                                    e,
                                    attempt + 1,
                                    retry_count,
                                    delay_ms / 1000
                                ),
                                user_visible_call,
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        }
                        last_err = Some(e);
                    } else {
                        last_err = Some(e);
                    }
                }
            }
        }
        break;
    }
    if let Some(fb) = args.fallback_value.clone() {
        send_llm_diagnostic(
            ctx,
            crate::notify::NotifyLevel::Warn,
            "LLM call failed; using configured fallback value".into(),
            user_visible_call,
        );
        return fb;
    }
    if let Some(session) = ctx.session_runtime.as_ref()
        && uses_managed_context
        && !saw_context_overflow
    {
        drop(compact_guard.take());
        crate::compaction::start_auto_compact_with_budget(
            session.clone(),
            model.clone(),
            providers_reg,
            compaction_budget,
        )
        .await;
    }
    let error = last_err.unwrap_or(RuntimeError::ToolFailed("llm failed".into()));
    send_llm_diagnostic(
        ctx,
        crate::notify::NotifyLevel::Error,
        format!("LLM call failed: {error}"),
        user_visible_call,
    );
    Value::Err(error)
}

fn record_spawned_compaction(ctx: &ToolCtx, result: &crate::compaction::HandleAutoCompactResult) {
    ctx.advance_context_epoch();
    let Some(flow_run_id) = ctx.message_flow_run_id() else {
        return;
    };
    let Some(sink) = ctx.events.as_ref() else {
        return;
    };
    let session_id = ctx
        .session_id
        .clone()
        .or_else(|| ctx.turn_id.as_ref().map(ToString::to_string))
        .unwrap_or_default();
    sink.emit(crate::event::Event::ContextCompact {
        session_id: session_id.clone(),
        flow_run_id: Some(flow_run_id.clone()),
        before_tokens: result.before_tokens,
        after_tokens: result.after_tokens,
        compacted_range_start: result.compacted_start as u64,
        compacted_range_end: result.compacted_end as u64,
        summary_text: Some(result.summary.clone()),
        replacement_msg_seq: None,
    });
    sink.emit(crate::event::Event::CompactionSummary {
        session_id: session_id.clone(),
        flow_run_id: Some(flow_run_id.clone()),
        range_start: result.compacted_start as u64,
        range_end: result.compacted_end as u64,
        compacted_count: result.compacted_count,
        before_tokens: result.before_tokens,
        after_tokens: result.after_tokens,
        summary: result.summary.clone(),
    });
    sink.emit(crate::event::Event::Checkpoint {
        session_id,
        flow_run_id: Some(flow_run_id),
        messages: result.checkpoint_messages.clone(),
        window_tokens: result.after_tokens,
    });
}

fn send_llm_diagnostic(
    ctx: &ToolCtx,
    level: crate::notify::NotifyLevel,
    message: String,
    user_visible: bool,
) {
    if !user_visible {
        return;
    }
    let tx = ctx
        .session_runtime
        .as_ref()
        .map(|session| session.stream_tx())
        .or_else(|| ctx.stream_tx.clone());
    let Some(tx) = tx else {
        return;
    };
    let run = ctx
        .flow_run_id
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| ctx.turn_id.as_ref().map(ToString::to_string))
        .unwrap_or_else(|| "session".into());
    let node = ctx.current_node_id.as_deref().unwrap_or("llm");
    let _ = tx.send(crate::stream::StreamFrame::Notification(
        crate::stream::NotificationFrame {
            level,
            location: crate::notify::NotifyLocation::Inline,
            lifecycle: crate::notify::NotifyLifecycle::UntilReplaced,
            stack: crate::notify::NotifyStack::Replace {
                key: format!("llm-call:{run}:{node}"),
            },
            message,
        },
    ));
}

fn request_working_directory(ctx: &ToolCtx) -> Option<std::path::PathBuf> {
    ctx.session_runtime
        .as_ref()
        .and_then(|session| session.meta())
        .and_then(|meta| meta.start_path.or(meta.project_root))
        .or_else(|| ctx.resolve_cwd(None).ok())
}

fn clock_context_record(
    now: chrono::DateTime<chrono::FixedOffset>,
) -> crate::context_plan::ContextRecordSpec {
    use crate::context_plan::{
        ContextRecordAuthority, ContextRecordBody, ContextRecordRetention, ContextRecordSpec,
    };

    ContextRecordSpec::new(
        "runtime.clock",
        ContextRecordAuthority::Runtime,
        ContextRecordRetention::Latest,
        ContextRecordBody::text(format!(
            "Current runtime host local time (minute precision): {}. UTC offset: {}. \
             Timestamps ending in Z are UTC, not local time. Convert timestamps to the intended \
             timezone before reporting a time or relative date such as today or yesterday. \
             The host timezone may differ from the user's timezone; use the user's timezone when \
             known, otherwise label reported times with their UTC offset. This is a clock snapshot, \
             not the time of a goal update or a past action; do not infer action times from it.",
            now.format("%Y-%m-%dT%H:%M%:z"),
            now.format("%:z"),
        )),
    )
}

pub(crate) fn runtime_context_record_specs(
    control: Option<&crate::goal::GoalController>,
) -> Vec<crate::context_plan::ContextRecordSpec> {
    let mut runtime_specs = vec![clock_context_record(chrono::Local::now().fixed_offset())];
    if let Some(control) = control {
        runtime_specs.push(crate::context_plan::ContextRecordSpec::new(
            "agent.goal",
            crate::context_plan::ContextRecordAuthority::Runtime,
            crate::context_plan::ContextRecordRetention::Latest,
            crate::context_plan::ContextRecordBody::text(
                serde_json::to_string(&control.record()).expect("goal record serialization"),
            ),
        ));
        for update in control.descendant_updates() {
            runtime_specs.push(crate::context_plan::ContextRecordSpec::new(
                format!("agent.child_goal.{}", update.id),
                crate::context_plan::ContextRecordAuthority::Runtime,
                crate::context_plan::ContextRecordRetention::Latest,
                crate::context_plan::ContextRecordBody::text(
                    serde_json::to_string(&update).expect("goal record serialization"),
                ),
            ));
        }
    }
    runtime_specs
}

async fn sync_runtime_context_records(
    ctx: &ToolCtx,
    turn_id: &crate::event::TurnId,
) -> Result<(), RuntimeError> {
    let runtime_specs = runtime_context_record_specs(ctx.goal_control.as_deref());
    if let Some(session) = ctx.session_runtime.as_ref() {
        let mut specs = session_context_record_specs(session).await;
        specs.extend(runtime_specs);
        crate::tools::context::append_context_records(ctx, turn_id.clone(), specs).await?;
        return Ok(());
    }
    if !matches!(ctx.history_segment, crate::tool::HistorySegment::Spawned) {
        return Ok(());
    }
    if ctx.session_messages_handle.is_none() {
        return Ok(());
    };
    let mut specs = if let Some(session) = ctx.context_records_session.as_ref() {
        session_context_record_specs(session).await
    } else {
        let workspace = tool_context_working_directory_context(ctx);
        vec![crate::context_plan::ContextRecordSpec::new(
            "session.workspace",
            crate::context_plan::ContextRecordAuthority::Runtime,
            crate::context_plan::ContextRecordRetention::Latest,
            workspace.map_or_else(
                crate::context_plan::ContextRecordBody::tombstone,
                crate::context_plan::ContextRecordBody::text,
            ),
        )]
    };
    specs.extend(runtime_specs);
    crate::tools::context::append_context_records(ctx, turn_id.clone(), specs).await?;
    Ok(())
}

pub(crate) fn normalize_working_directory_context(
    system: &mut Option<String>,
    cwd: Option<&std::path::Path>,
) {
    let Some(system) = system.as_mut() else {
        return;
    };
    *system = system.replace("[working directory]\n{pwd}\n\n", "");
    if let Some(cwd) = cwd {
        *system = system.replace("{pwd}", &cwd.display().to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_model_pin_routes_through_smart_aliases_without_changing_explicit_models() {
        use crate::flow_store::{
            EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, SessionConfiguration,
            SessionDescriptor,
        };

        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config");
        let data = directory.path().join("data");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(
            config.join("config.toml"),
            r#"
[providers.vendor]
kind = "openai-compat"
api_key = "test-key"
base_url = "https://gateway.example/v1"

[models.model_a]
model = "fixture/alpha"
provider = "vendor"
context_budget = 8192

[models.model_b]
model = "fixture/beta"
provider = "vendor"
context_budget = 8192

[alias.smart]
model = "model_b"
[alias.cheap]
model = "smart"
"#,
        )
        .unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(config);
        let mut executor = crate::Executor::new();
        executor.providers = crate::provider::ProviderRegistry::with_models(hub.models().clone());
        let _lifecycle = executor.attach_provider_lifecycle(hub.clone()).unwrap();
        let host = crate::flow_runtime::host::RuntimeHost::default();
        let id = uuid::Uuid::now_v7();
        let session = host
            .create_session(
                &data,
                SessionDescriptor {
                    id,
                    title: "Pinned model".into(),
                    project: None,
                    configuration: SessionConfiguration::Atman(hub.source()),
                },
            )
            .await
            .unwrap();
        session
            .set_input_preference(crate::user_input::preferences::PreferenceEdit::Model(
                "model_a".into(),
            ))
            .await
            .unwrap();
        hub.bind_default_model("model_b").unwrap();
        let worker = session
            .create_flow(FlowDescriptor {
                address: FlowRef {
                    session_id: id.into(),
                    instance_id: FlowInstanceId::now(),
                },
                creation_request: uuid::Uuid::now_v7(),
                created_by: None,
                content: EntrySnapshot {
                    name: "main".into(),
                    path: "main.at".into(),
                    bundle: crate::source_program::RevisionBundle {
                        entry: "main.at".into(),
                        sources: [("main.at".into(), "flow main() { }".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .await
            .unwrap();
        assert_eq!(
            hub.models().model_call_config("cheap").api_model,
            "fixture/beta"
        );
        executor.providers.register(std::sync::Arc::new(
            crate::providers::mock::MockProvider::new("config:vendor")
                .with_model("fixture/alpha", Value::Str("alpha".into()))
                .with_model("fixture/beta", Value::Str("beta".into())),
        ));
        let ctx = ToolCtx::new()
            .with_session_runtime(worker.context())
            .with_providers(std::sync::Arc::new(executor.providers.clone()));
        for (model, expected) in [("smart", "alpha"), ("cheap", "alpha"), ("model_b", "beta")] {
            let args = crate::eval::llm_args::parse_llm_args_from_toolargs(
                &crate::tool::ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("model".into(), Value::Str(model.into())),
                        ("prompt".into(), Value::Str("route fixture".into())),
                        ("record".into(), Value::Bool(false)),
                    ],
                },
                &crate::tool::ToolRegistry::new(),
            )
            .unwrap();
            let actual = dispatch_llm(args, &ctx).await;
            assert!(
                matches!(&actual, Value::Str(text) if text == expected),
                "{model}: {actual:?}"
            );
        }
        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn tool_budget_rejects_before_provider_call_or_context_consumption() {
        struct BoundedProvider;
        impl crate::provider::Provider for BoundedProvider {
            fn name(&self) -> &str {
                "bounded"
            }

            fn capabilities(&self) -> crate::provider::ProviderCapabilities {
                crate::provider::ProviderCapabilities {
                    max_tools: Some(1),
                    ..Default::default()
                }
            }

            fn call<'a>(
                &'a self,
                _: crate::provider::LlmRequest,
            ) -> crate::tool::BoxFut<'a, Result<crate::provider::AssistantMessage, RuntimeError>>
            {
                panic!("an oversized tool catalog must never reach the provider")
            }

            fn call_streaming(
                &self,
                _: crate::provider::LlmRequest,
            ) -> crate::event::Observable<crate::provider::AssistantMessage> {
                panic!("an oversized tool catalog must never reach the provider")
            }
        }
        let providers = std::sync::Arc::new(crate::provider::ProviderRegistry::new());
        providers.register(std::sync::Arc::new(BoundedProvider));
        let ctx = ToolCtx::new().with_providers(providers);
        let mut args = crate::eval::llm_args::parse_llm_args_from_toolargs(
            &crate::tool::ToolArgs {
                positional: Vec::new(),
                named: vec![("model".into(), Value::Str("bounded".into()))],
            },
            &crate::tool::ToolRegistry::new(),
        )
        .unwrap();
        args.tool_specs = ["read", "write"]
            .map(|name| crate::tool::ToolSpec {
                name: name.into(),
                description: None,
                input_schema: serde_json::json!({"type":"object"}),
            })
            .into();
        let result = dispatch_llm(args, &ctx).await;
        assert!(matches!(result, Value::Err(error)
            if error.kind() == crate::error::ErrorKind::InvalidRequest
            && error.to_string().contains("2 tools")
            && error.to_string().contains("limit of 1")));
    }

    #[test]
    fn fixed_wire_prefix_counts_only_system_and_tool_definitions() {
        let system = Some("stable instructions".to_string());
        let tools = vec![crate::tool::ToolSpec {
            name: "read".into(),
            description: Some("Read a file".into()),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}}
            }),
        }];

        let expected = crate::provider::estimate_tokens(system.as_deref().unwrap())
            + crate::provider::estimate_tokens(&serde_json::to_string(&tools).unwrap());
        assert_eq!(
            crate::context_plan::estimate_fixed_input_tokens(&system, &tools),
            expected
        );
    }

    #[test]
    fn legacy_working_directory_block_is_removed_before_runtime_context() {
        let cwd = std::path::Path::new("/tmp/atman-context-test");
        let mut system =
            Some("stable\n\n[working directory]\n{pwd}\n\nrule path: {pwd}".to_string());

        normalize_working_directory_context(&mut system, Some(cwd));

        let system = system.unwrap();
        assert!(!system.contains("[working directory]"));
        assert!(!system.contains("{pwd}"));
        assert!(system.contains("rule path: /tmp/atman-context-test"));
    }

    #[tokio::test]
    async fn llm_diagnostic_uses_session_stream_without_content_streaming() {
        let session = std::sync::Arc::new(crate::session::Session::open_ephemeral());
        let mut rx = session.stream_subscribe();
        let ctx = ToolCtx::new()
            .with_session_runtime(session)
            .with_anchors(None, Some(crate::event::FlowRunId::now()), None)
            .with_current_node(Some("7.iter[0].0".into()));

        send_llm_diagnostic(
            &ctx,
            crate::notify::NotifyLevel::Error,
            "LLM call failed: invalid request".into(),
            true,
        );

        let frame = rx.recv().await.unwrap();
        assert!(matches!(
            frame,
            crate::stream::StreamFrame::Notification(crate::stream::NotificationFrame {
                level: crate::notify::NotifyLevel::Error,
                location: crate::notify::NotifyLocation::Inline,
                stack: crate::notify::NotifyStack::Replace { key },
                message,
                ..
            }) if key.ends_with(":7.iter[0].0") && message.contains("invalid request")
        ));
    }

    #[test]
    fn spawned_compaction_audit_is_owned_and_checkpointed() {
        let sink = crate::event::EventSink::new();
        let expected_run_id = crate::event::FlowRunId::now();
        let checkpoint = vec![crate::message::Message::system_compact_summary(
            crate::event::TurnId::now(),
            "summary",
            0,
            1,
            2,
        )];
        let mut ctx = ToolCtx::new()
            .with_history_segment(crate::tool::HistorySegment::Spawned)
            .with_anchors(None, Some(expected_run_id.clone()), None)
            .with_events(sink.clone());
        ctx.context_epoch_handle = Some(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let result = crate::compaction::HandleAutoCompactResult {
            before_tokens: 100,
            after_tokens: 10,
            compacted_start: 0,
            compacted_end: 1,
            compacted_count: 2,
            summary: "summary".into(),
            checkpoint_messages: checkpoint.clone(),
        };

        record_spawned_compaction(&ctx, &result);

        let events = sink.snapshot();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|event| match event {
            crate::event::Event::ContextCompact { flow_run_id, .. }
            | crate::event::Event::CompactionSummary { flow_run_id, .. }
            | crate::event::Event::Checkpoint { flow_run_id, .. } => {
                flow_run_id.as_ref() == Some(&expected_run_id)
            }
            _ => false,
        }));
        assert!(matches!(
            &events[2],
            crate::event::Event::Checkpoint { messages, .. } if messages == &checkpoint
        ));
        assert_eq!(ctx.context_epoch_seed().as_deref(), Some("generation:1"));
    }

    #[test]
    fn clock_context_preserves_local_date_and_offset_and_deduplicates_within_a_minute() {
        use crate::context_plan::compile_context_records;

        let utc = chrono::DateTime::parse_from_rfc3339("2026-10-13T17:24:10Z").unwrap();
        for (offset_seconds, expected) in [
            (8 * 3600, "2026-10-14T01:24+08:00"),
            (-7 * 3600, "2026-10-13T10:24-07:00"),
            (5 * 3600 + 45 * 60, "2026-10-13T23:09+05:45"),
        ] {
            let local = utc.with_timezone(&chrono::FixedOffset::east_opt(offset_seconds).unwrap());
            let record = compile_context_records(&[], [clock_context_record(local)])
                .pop()
                .unwrap();
            assert!(record.render_for_model().contains(expected));
            let messages = vec![crate::message::Message::context_record(
                crate::event::TurnId::now(),
                record,
            )];
            assert!(
                compile_context_records(
                    &messages,
                    [clock_context_record(local + chrono::Duration::seconds(20))],
                )
                .is_empty()
            );
            let updated = compile_context_records(
                &messages,
                [clock_context_record(local + chrono::Duration::minutes(1))],
            );
            assert_eq!(updated.len(), 1);
            assert_eq!(updated[0].revision(), 2);
        }
    }

    #[tokio::test]
    async fn runtime_clock_reaches_root_and_spawned_contexts() {
        let session = std::sync::Arc::new(crate::session::Session::open_ephemeral());
        let root = ToolCtx::new().with_session_runtime(session.clone());
        let child_messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let child = ToolCtx::new()
            .with_history_segment(crate::tool::HistorySegment::Spawned)
            .with_session_messages_handle(child_messages.clone());
        let turn = crate::event::TurnId::now();
        sync_runtime_context_records(&root, &turn).await.unwrap();
        sync_runtime_context_records(&child, &turn).await.unwrap();
        for messages in [
            session.messages().to_vec(),
            child_messages.lock().unwrap().clone(),
        ] {
            assert!(
                messages
                    .iter()
                    .flat_map(|message| &message.parts)
                    .any(|part| {
                        matches!(part, crate::message::MessagePart::ContextRecord(record)
                    if record.key() == "runtime.clock")
                    })
            );
        }
    }

    #[tokio::test]
    async fn spawned_workspace_context_is_append_only_per_local_history() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let context = |path: &std::path::Path| {
            ToolCtx::new()
                .with_history_segment(crate::tool::HistorySegment::Spawned)
                .with_session_messages_handle(std::sync::Arc::clone(&messages))
                .with_workspace(crate::git_workspace::WorkspaceBinding {
                    workspace_id: path.display().to_string(),
                    path: path.to_path_buf(),
                    repository_root: path.to_path_buf(),
                    branch: None,
                })
        };
        let turn_id = crate::event::TurnId::now();

        sync_runtime_context_records(&context(first.path()), &turn_id)
            .await
            .unwrap();
        sync_runtime_context_records(&context(first.path()), &turn_id)
            .await
            .unwrap();
        sync_runtime_context_records(&context(second.path()), &turn_id)
            .await
            .unwrap();

        let messages = messages.lock().unwrap();
        let records: Vec<_> = messages
            .iter()
            .flat_map(|message| &message.parts)
            .filter_map(|part| match part {
                crate::message::MessagePart::ContextRecord(record)
                    if record.key() == "session.workspace" =>
                {
                    Some(record)
                }
                _ => None,
            })
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].revision(), 1);
        assert_eq!(records[1].revision(), 2);
        assert!(
            records[1]
                .render_for_model()
                .contains(&second.path().display().to_string())
        );
    }
}

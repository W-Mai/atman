use crate::value::ValueJson;
use std::sync::Arc;
use std::time::Instant;

pub use atman_rt::watch::WatchRules;
use atman_rt::watch::{WatchObservation, WatchState};

use tokio::sync::broadcast::Sender;
use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::event::{EventSink, FlowRunId, NodeEvent, TurnId};
use crate::flow_store::inbox::DeliveryMode;
use crate::provider::{AssistantMessage, CallTiming, LlmRequest, Provider};
use crate::session::Session;
use crate::stream::StreamFrame;
use crate::tools::agent_ctrl::FlowEntry;

pub(crate) struct LlmStream<'a> {
    pub(crate) provider: &'a dyn Provider,
    pub(crate) req: LlmRequest,
    pub(crate) event_sink: Option<&'a EventSink>,
    pub(crate) turn_id: Option<TurnId>,
    pub(crate) flow_run_id: Option<FlowRunId>,
    pub(crate) correction: Option<String>,
    pub(crate) prior_partial: Option<String>,
    pub(crate) restart_count: u32,
    pub(crate) first_token_at: Option<Instant>,
    pub(crate) request_start: Instant,
}

/// Streaming-enabled LlmStream. Created by `LlmStream::with_stream_tx()`.
pub(crate) struct StreamingLlmStream<'a> {
    live: Option<crate::flow_runtime::live::LiveCall>,
    base: LlmStream<'a>,
    stream_tx: Option<Sender<StreamFrame>>,
    frame_tx: Option<Sender<StreamFrame>>,
    entry: Option<&'a Arc<FlowEntry>>,
    flow_cancel: Option<CancellationToken>,
    correction: Option<&'a crate::flow_runtime::InstancePublication>,
    watch_rules: Option<WatchRules>,
}

impl<'a> LlmStream<'a> {
    pub(crate) fn new(provider: &'a dyn Provider, req: LlmRequest) -> Self {
        Self {
            provider,
            req,
            event_sink: None,
            turn_id: None,
            flow_run_id: None,
            correction: None,
            prior_partial: None,
            restart_count: 0,
            first_token_at: None,
            request_start: Instant::now(),
        }
    }

    pub(crate) fn with_event_sink(mut self, sink: Option<&'a EventSink>) -> Self {
        self.event_sink = sink;
        self
    }

    pub(crate) fn with_turn_id(mut self, turn_id: Option<TurnId>) -> Self {
        self.turn_id = turn_id;
        self
    }

    pub(crate) fn with_flow_run_id(mut self, flow_run_id: Option<FlowRunId>) -> Self {
        self.flow_run_id = flow_run_id;
        self
    }

    pub(crate) fn with_stream_tx(
        self,
        tx: impl Into<Option<Sender<StreamFrame>>>,
    ) -> StreamingLlmStream<'a> {
        StreamingLlmStream {
            live: None,
            base: self,
            stream_tx: tx.into(),
            frame_tx: None,
            entry: None,
            flow_cancel: None,
            correction: None,
            watch_rules: None,
        }
    }

    pub(crate) async fn run(&mut self) -> Result<AssistantMessage, RuntimeError> {
        self.provider
            .call(self.rebuild_req())
            .await
            .map(|am| self.finalize_timing(am))
    }

    pub(crate) fn rebuild_req(&self) -> LlmRequest {
        let mut req = self.req.clone();
        if let Some(partial) = &self.prior_partial {
            req.messages.push(crate::message::Message::assistant_text(
                self.turn_id.clone().unwrap_or_else(TurnId::now),
                format!("[partial output before user correction]\n{partial}"),
            ));
        }
        if let Some(correction) = &self.correction {
            let last_prompt = req
                .messages
                .iter()
                .rev()
                .find(|m| matches!(m.role, crate::message::MessageRole::User))
                .map(|m| m.text_concat())
                .unwrap_or_else(|| {
                    req.input
                        .to_json()
                        .map(|json| json.to_string())
                        .unwrap_or_else(|error| format!("[JSON error: {error}]"))
                });
            req.messages.push(crate::message::Message::user_text(
                self.turn_id.clone().unwrap_or_else(TurnId::now),
                format!("<user_correction>{correction}</user_correction>\n\n{last_prompt}"),
            ));
        }
        req
    }

    pub(crate) fn finalize_timing(&self, mut am: AssistantMessage) -> AssistantMessage {
        let total_ms = self.request_start.elapsed().as_millis() as u64;
        let ttft_ms = self
            .first_token_at
            .map(|t| t.duration_since(self.request_start).as_millis() as u64);
        am.timing = CallTiming { total_ms, ttft_ms };
        if let Some(turn_id) = &self.turn_id {
            am.message.turn_id = turn_id.clone();
        }
        am
    }

    pub(crate) fn mark_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
        }
    }

    pub(crate) fn emit_partial_call(&self, partial_tokens: u64) {
        if let Some(sink) = self.event_sink {
            sink.emit(crate::event::Event::LlmPartialCall {
                turn_id: self.turn_id.clone(),
                flow_run_id: self.flow_run_id.clone(),
                model: self.req.model.clone(),
                provider: self.provider.name().to_string(),
                tokens_before_abort: partial_tokens,
                restart_reason: "l2_course_correct".to_string(),
            });
        }
    }
}

impl<'a> StreamingLlmStream<'a> {
    pub(crate) fn with_course_correction(
        mut self,
        correction: Option<&'a crate::flow_runtime::InstancePublication>,
    ) -> Self {
        self.correction = correction;
        self
    }
    pub(crate) fn with_live_call(
        mut self,
        live: Option<crate::flow_runtime::live::LiveCall>,
    ) -> Self {
        self.live = live;
        self
    }

    pub(crate) fn with_session(mut self, session: &'a Session) -> Self {
        self.flow_cancel = Some(session.flow_cancel_token());
        self
    }

    pub(crate) fn with_entry(mut self, entry: &'a Arc<FlowEntry>) -> Self {
        self.flow_cancel = Some(entry.cancel.clone());
        self.frame_tx = Some(entry.frame_tx.clone());
        self.entry = Some(entry);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_frame_tx(mut self, tx: Option<Sender<StreamFrame>>) -> Self {
        self.frame_tx = tx;
        self
    }

    pub(crate) fn with_watch_rules(mut self, rules: WatchRules) -> Self {
        self.watch_rules = Some(rules);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn with_event_sink(mut self, sink: Option<&'a EventSink>) -> Self {
        self.base.event_sink = sink;
        self
    }
    #[allow(dead_code)]
    pub(crate) fn with_turn_id(mut self, turn_id: Option<TurnId>) -> Self {
        self.base.turn_id = turn_id;
        self
    }
    #[allow(dead_code)]
    pub(crate) fn with_flow_run_id(mut self, flow_run_id: Option<FlowRunId>) -> Self {
        self.base.flow_run_id = flow_run_id;
        self
    }

    pub(crate) async fn run(&mut self) -> Result<AssistantMessage, RuntimeError> {
        loop {
            self.base.first_token_at = None;
            self.base.request_start = Instant::now();
            match self.single_attempt().await {
                Ok(am) => return Ok(self.base.finalize_timing(am)),
                Err(RuntimeError::L2Restart {
                    correction_text,
                    partial_output,
                    partial_tokens,
                }) => {
                    if self.base.restart_count < 3 {
                        self.base.emit_partial_call(partial_tokens);
                        self.base.restart_count += 1;
                        self.base.correction = Some(correction_text);
                        self.base.prior_partial = Some(partial_output);
                        continue;
                    }
                    return Err(RuntimeError::Cancelled("l2 restart exhausted".into()));
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn single_attempt(&mut self) -> Result<AssistantMessage, RuntimeError> {
        if let Some(live) = &self.live {
            live.restart();
        }
        let req = self.base.rebuild_req();
        let model_name = req.model.clone();
        let run_id = self.base.flow_run_id.as_ref().map(|r| r.0.to_string());
        let stall_secs = req.stall_timeout_secs;
        let obs = self.base.provider.call_streaming(req);
        let cancel = obs.cancel.clone();
        let _cancel_on_exit = cancel.clone().drop_guard();
        let flow_cancel = self.flow_cancel.clone().unwrap_or_default();
        if let Some(entry) = self.entry {
            handle_pending_injections(entry, &cancel)?;
        }
        let mut events = obs.events;
        let output = obs.output;
        tokio::pin!(output);

        let stall_active = stall_secs > 0;
        let stall_dur = std::time::Duration::from_secs(stall_secs);
        let stall_sleep = tokio::time::sleep(stall_dur);
        tokio::pin!(stall_sleep);

        let elapsed_active = self
            .watch_rules
            .as_ref()
            .and_then(WatchRules::elapsed_abort_deadline_ms)
            .is_some();
        let elapsed_deadline_ms = self
            .watch_rules
            .as_ref()
            .and_then(WatchRules::elapsed_abort_deadline_ms)
            .unwrap_or(u64::MAX / 2);
        let elapsed_sleep = tokio::time::sleep(tokio::time::Duration::from_millis(
            elapsed_deadline_ms.saturating_add(1),
        ));
        tokio::pin!(elapsed_sleep);

        let mut state = StreamMonitor::new(&self.base);
        let mut events_closed = false;
        let binding = self.correction;
        let intervention = observe_intervention(binding);
        tokio::pin!(intervention);
        let mut observe_interventions = binding.is_some();
        let final_result = loop {
            tokio::select! {
                biased;
                _ = flow_cancel.cancelled(), if self.flow_cancel.is_some() => {
                    cancel.cancel();
                    break Err(RuntimeError::Cancelled("flow cancelled by user".into()));
                }
                result = &mut intervention, if observe_interventions => {
                    match result {
                        Ok(Some(DeliveryMode::CourseCorrect)) => {
                            self.base.emit_partial_call(state.watch.tokens_seen());
                            break Err(RuntimeError::CourseCorrected);
                        }
                        Ok(Some(DeliveryMode::Redirect)) => {
                            let binding = binding.expect("invocation intervention requires its owner");
                            let applied = binding.worker.apply_pending_redirect(binding.lease.clone()).await;
                            match applied.map(|target| target.or_else(|| binding.worker.applied_redirect(&binding.lease))) {
                                Ok(Some(target)) => break Err(RuntimeError::Redirect(target)),
                                Ok(None) => intervention.set(observe_intervention(Some(binding))),
                                Err(error) => break Err(RuntimeError::ToolFailed(format!("redirect application failed: {error}"))),
                            }
                        }
                        Ok(_) => observe_interventions = false,
                        Err(error) => break Err(RuntimeError::ToolFailed(format!("intervention observation failed: {error}"))),
                    }
                }
                _ = async {
                    if let Some(entry) = self.entry {
                        entry.injection_notify.notified().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if self.entry.is_some() => {
                    if let Some(entry) = self.entry
                        && let Err(err) = handle_pending_injections(entry, &cancel)
                    {
                        break Err(err);
                    }
                }
                ev = async {
                    if events_closed {
                        std::future::pending().await
                    } else {
                        events.recv().await
                    }
                }, if !events_closed => {
                    let made_progress = match &ev {
                        Ok(NodeEvent::LlmChunk { text, .. } | NodeEvent::ThinkingChunk { text }) => !text.is_empty(),
                        Ok(NodeEvent::ToolCallDraft { arguments_delta, .. }) => !arguments_delta.is_empty(),
                        _ => false,
                    };
                    if stall_active && made_progress {
                        stall_sleep.as_mut().reset(tokio::time::Instant::now() + stall_dur);
                    }
                    if let (Some(live), Ok(event)) = (&self.live, &ev) {
                        live.observe(event);
                    }
                    match ev {
                        Ok(NodeEvent::LlmChunk { text, cumulative_tokens }) => {
                            self.on_chunk(&model_name, run_id.as_deref(), &text, cumulative_tokens);
                            state.on_chunk(&text, cumulative_tokens, self.base.request_start, self.watch_rules.as_ref(), &cancel);
                        }
                        Ok(NodeEvent::ThinkingChunk { text }) => {
                            self.on_thinking(&model_name, run_id.as_deref(), text);
                        }
                        Ok(NodeEvent::ToolCallDraft {
                            index,
                            call_id,
                            name,
                            arguments_delta,
                        }) => emit_stream_event(
                            NodeEvent::ToolCallDraft {
                                index,
                                call_id,
                                name,
                                arguments_delta,
                            },
                            &model_name,
                            run_id.as_deref(),
                            self.stream_tx.as_ref(),
                            self.frame_tx.as_ref(),
                        ),
                        Ok(NodeEvent::LlmDone { total_tokens }) => {
                            self.on_done(&model_name, run_id.as_deref(), total_tokens);
                            state.on_done(total_tokens, self.base.request_start, self.watch_rules.as_ref());
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => events_closed = true,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    }
                }
                _ = &mut elapsed_sleep, if elapsed_active && state.abort_reason().is_none() => {
                    state.on_elapsed(self.base.request_start, self.watch_rules.as_ref(), &cancel);
                    break Err(RuntimeError::Cancelled("elapsed".into()));
                }
                _ = &mut stall_sleep, if stall_active => {
                    cancel.cancel();
                    break Err(RuntimeError::ToolFailed(format!("llm stall timeout after {}s", stall_secs)));
                }
                result = &mut output => break result,
            }
        };

        while let Ok(ev) = events.try_recv() {
            if let Some(live) = &self.live {
                live.observe(&ev);
            }
            match ev {
                NodeEvent::LlmChunk {
                    text,
                    cumulative_tokens,
                } => {
                    self.on_chunk(&model_name, run_id.as_deref(), &text, cumulative_tokens);
                    state.on_chunk(
                        &text,
                        cumulative_tokens,
                        self.base.request_start,
                        self.watch_rules.as_ref(),
                        &cancel,
                    );
                }
                NodeEvent::ThinkingChunk { text } => {
                    self.on_thinking(&model_name, run_id.as_deref(), text)
                }
                NodeEvent::ToolCallDraft {
                    index,
                    call_id,
                    name,
                    arguments_delta,
                } => emit_stream_event(
                    NodeEvent::ToolCallDraft {
                        index,
                        call_id,
                        name,
                        arguments_delta,
                    },
                    &model_name,
                    run_id.as_deref(),
                    self.stream_tx.as_ref(),
                    self.frame_tx.as_ref(),
                ),
                NodeEvent::LlmDone { total_tokens } => {
                    self.on_done(&model_name, run_id.as_deref(), total_tokens);
                    state.on_done(
                        total_tokens,
                        self.base.request_start,
                        self.watch_rules.as_ref(),
                    );
                }
                _ => {}
            }
        }

        if let Some(reason) = state.abort_reason() {
            return Err(RuntimeError::Aborted(reason.to_string()));
        }
        final_result
            .map_err(|e| merge_restart_error(e, state.text_captured, state.watch.tokens_seen()))
    }

    fn on_chunk(
        &mut self,
        model_name: &str,
        run_id: Option<&str>,
        text: &str,
        cumulative_tokens: u64,
    ) {
        self.base.mark_first_token();
        emit_stream_event(
            NodeEvent::LlmChunk {
                text: text.to_string(),
                cumulative_tokens,
            },
            model_name,
            run_id,
            self.stream_tx.as_ref(),
            self.frame_tx.as_ref(),
        );
        if let Some(entry) = self.entry {
            entry.append_output(self.base.turn_id.as_ref(), text);
        }
    }

    fn on_thinking(&mut self, model_name: &str, run_id: Option<&str>, text: String) {
        self.base.mark_first_token();
        emit_stream_event(
            NodeEvent::ThinkingChunk { text },
            model_name,
            run_id,
            self.stream_tx.as_ref(),
            self.frame_tx.as_ref(),
        );
    }

    fn on_done(&mut self, model_name: &str, run_id: Option<&str>, total_tokens: u64) {
        emit_stream_event(
            NodeEvent::LlmDone { total_tokens },
            model_name,
            run_id,
            self.stream_tx.as_ref(),
            self.frame_tx.as_ref(),
        );
        if let Some(entry) = self.entry {
            entry
                .iteration
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            entry.complete_output();
        }
    }
}

async fn observe_intervention(
    binding: Option<&crate::flow_runtime::InstancePublication>,
) -> std::io::Result<Option<DeliveryMode>> {
    match binding {
        Some(binding) => {
            binding
                .worker
                .wait_for_model_intervention(binding.lease.clone())
                .await
        }
        None => Ok(None),
    }
}

fn merge_restart_error(
    err: RuntimeError,
    partial_output: String,
    partial_tokens: u64,
) -> RuntimeError {
    match err {
        RuntimeError::L2Restart {
            correction_text,
            partial_output: fallback_output,
            partial_tokens: fallback_tokens,
        } => RuntimeError::L2Restart {
            correction_text,
            partial_output: if partial_output.is_empty() {
                fallback_output
            } else {
                partial_output
            },
            partial_tokens: partial_tokens.max(fallback_tokens),
        },
        other => other,
    }
}

struct StreamMonitor<'a> {
    text_captured: String,
    watch: WatchState,
    event_sink: Option<&'a EventSink>,
    turn_id: Option<TurnId>,
    flow_run_id: Option<FlowRunId>,
}

impl<'a> StreamMonitor<'a> {
    fn new(stream: &LlmStream<'a>) -> Self {
        Self {
            text_captured: String::new(),
            watch: WatchState::default(),
            event_sink: stream.event_sink,
            turn_id: stream.turn_id.clone(),
            flow_run_id: stream.flow_run_id.clone(),
        }
    }

    fn abort_reason(&self) -> Option<&str> {
        self.watch.abort_reason()
    }

    fn apply(&self, observation: WatchObservation, cancel: Option<&CancellationToken>) {
        if let Some(sink) = self.event_sink {
            for warning in observation.warnings {
                sink.emit(crate::event::Event::WatchWarn {
                    turn_id: self.turn_id.clone(),
                    flow_run_id: self.flow_run_id.clone(),
                    target: warning.target,
                    trigger: warning.trigger,
                    message: warning.message,
                });
            }
        }
        if observation.abort_reason.is_some()
            && let Some(cancel) = cancel
        {
            cancel.cancel();
        }
    }

    fn on_chunk(
        &mut self,
        text: &str,
        cumulative_tokens: u64,
        started: Instant,
        rules: Option<&WatchRules>,
        cancel: &CancellationToken,
    ) {
        self.text_captured.push_str(text);
        let empty = WatchRules::default();
        let observation = self.watch.on_chunk(
            text,
            cumulative_tokens,
            started.elapsed().as_millis() as u64,
            rules.unwrap_or(&empty),
        );
        self.apply(observation, Some(cancel));
    }

    fn on_done(&mut self, total_tokens: u64, started: Instant, rules: Option<&WatchRules>) {
        let empty = WatchRules::default();
        let observation = self.watch.on_done(
            total_tokens,
            started.elapsed().as_millis() as u64,
            rules.unwrap_or(&empty),
        );
        self.apply(observation, None);
    }

    fn on_elapsed(
        &mut self,
        started: Instant,
        rules: Option<&WatchRules>,
        cancel: &CancellationToken,
    ) {
        let empty = WatchRules::default();
        let rules = rules.unwrap_or(&empty);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let elapsed_ms = rules
            .elapsed_abort_deadline_ms()
            .map_or(elapsed_ms, |limit| elapsed_ms.max(limit.saturating_add(1)));
        let observation = self.watch.on_elapsed(elapsed_ms, rules);
        self.apply(observation, Some(cancel));
    }
}

pub(crate) fn handle_pending_injections(
    entry: &Arc<FlowEntry>,
    cancel: &CancellationToken,
) -> Result<(), RuntimeError> {
    let pending: Vec<_> = entry.pending_injections.lock().unwrap().drain(..).collect();
    for inj in &pending {
        if matches!(inj.level, crate::injection::InjectionLevel::L1Nudge) {
            entry
                .messages
                .lock()
                .unwrap()
                .push(crate::message::Message::user_text(
                    crate::event::TurnId::now(),
                    format!("[interjection] {}", inj.text),
                ));
        }
    }
    if let Some(inj) = pending
        .iter()
        .find(|i| !matches!(i.level, crate::injection::InjectionLevel::L1Nudge))
    {
        cancel.cancel();
        return Err(match inj.level {
            crate::injection::InjectionLevel::L4HardStop => {
                RuntimeError::Cancelled(format!("hard stop: {}", inj.text))
            }
            crate::injection::InjectionLevel::L3Redirect => {
                if let Some(target) = &inj.redirect_target {
                    RuntimeError::Redirect(target.clone())
                } else {
                    RuntimeError::Cancelled(format!("redirect (no target): {}", inj.text))
                }
            }
            crate::injection::InjectionLevel::L2CourseCorrect => {
                entry
                    .messages
                    .lock()
                    .unwrap()
                    .push(crate::message::Message::user_text(
                        crate::event::TurnId::now(),
                        format!("[course correct] {}", inj.text),
                    ));
                RuntimeError::L2Restart {
                    correction_text: inj.text.clone(),
                    // StreamMonitor supplies this request's draft; cumulative flow
                    // output includes completed turns and must not be replayed here.
                    partial_output: String::new(),
                    partial_tokens: 0,
                }
            }
            crate::injection::InjectionLevel::L1Nudge => {
                crate::notify!(warn, "L1Nudge reached streaming injection handler");
                RuntimeError::Cancelled("L1Nudge should not reach here".into())
            }
        });
    }
    Ok(())
}

pub(crate) fn emit_stream_event(
    event: NodeEvent,
    model_name: &str,
    run_id: Option<&str>,
    primary: Option<&Sender<StreamFrame>>,
    fallback: Option<&Sender<StreamFrame>>,
) {
    match event {
        NodeEvent::LlmChunk {
            text,
            cumulative_tokens: _,
        } => {
            emit_frame(
                primary,
                fallback,
                StreamFrame::LlmChunk {
                    text: text.clone(),
                    model: model_name.to_string(),
                    run_id: run_id.map(std::borrow::ToOwned::to_owned),
                },
            );
        }
        NodeEvent::ThinkingChunk { text } => {
            emit_frame(
                primary,
                fallback,
                StreamFrame::ThinkingChunk {
                    text: text.clone(),
                    run_id: run_id.map(std::borrow::ToOwned::to_owned),
                },
            );
        }
        NodeEvent::ToolCallDraft {
            index,
            call_id,
            name,
            arguments_delta,
        } => {
            emit_frame(
                primary,
                fallback,
                StreamFrame::ToolCallDraft {
                    index,
                    call_id,
                    name,
                    arguments_delta,
                    run_id: run_id.map(std::borrow::ToOwned::to_owned),
                },
            );
        }
        NodeEvent::LlmDone { total_tokens } => {
            emit_frame(
                primary,
                fallback,
                StreamFrame::LlmDone {
                    total_tokens,
                    run_id: run_id.map(std::borrow::ToOwned::to_owned),
                },
            );
        }
        _ => {}
    }
}

fn emit_frame(
    primary: Option<&Sender<StreamFrame>>,
    fallback: Option<&Sender<StreamFrame>>,
    frame: StreamFrame,
) {
    if let Some(tx) = primary {
        let _ = tx.send(frame);
    } else if let Some(tx) = fallback {
        let _ = tx.send(frame);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::sync::broadcast;

    use super::*;
    use crate::event::Observable;
    use crate::injection::{Injection, InjectionLevel};
    use crate::message::{Message, MessageOrigin, MessagePart, MessageRole};
    use crate::provider::{StopReason, TokenUsage, estimate_tokens, user_text_message};
    use crate::tool::BoxFut;
    use crate::value::Value;

    #[derive(Clone)]
    enum Step {
        Chunk(&'static str, u64),
        Thinking(&'static str),
        ToolArguments(&'static str),
        Done(u64),
        Sleep(Duration),
        WaitCancel,
    }

    struct ScriptProvider {
        scripts: Mutex<Vec<Vec<Step>>>,
        call_hits: AtomicUsize,
        stream_hits: AtomicUsize,
        seen_prompts: Mutex<Vec<String>>,
    }

    impl ScriptProvider {
        fn new(scripts: Vec<Vec<Step>>) -> Self {
            Self {
                scripts: Mutex::new(scripts),
                call_hits: AtomicUsize::new(0),
                stream_hits: AtomicUsize::new(0),
                seen_prompts: Mutex::new(Vec::new()),
            }
        }

        fn assistant(text: String) -> AssistantMessage {
            AssistantMessage {
                message: Message {
                    role: MessageRole::Assistant,
                    parts: vec![MessagePart::Text { text: text.clone() }],
                    turn_id: crate::event::TurnId::now(),
                    origin: MessageOrigin::User,
                },
                stop_reason: StopReason::End,
                token_usage: TokenUsage {
                    output: estimate_tokens(&text),
                    ..Default::default()
                },
                timing: Default::default(),
                model: "test".into(),
                response_id: None,
            }
        }
    }

    impl Provider for ScriptProvider {
        fn name(&self) -> &str {
            "script"
        }

        fn call<'a>(
            &'a self,
            req: LlmRequest,
        ) -> BoxFut<'a, Result<AssistantMessage, RuntimeError>> {
            self.call_hits.fetch_add(1, Ordering::SeqCst);
            self.seen_prompts
                .lock()
                .unwrap()
                .push(req.messages.last().unwrap().text_concat());
            Box::pin(async { Ok(Self::assistant("call-path".into())) })
        }

        fn call_streaming(&self, req: LlmRequest) -> Observable<AssistantMessage> {
            self.stream_hits.fetch_add(1, Ordering::SeqCst);
            self.seen_prompts
                .lock()
                .unwrap()
                .push(req.messages.last().unwrap().text_concat());
            let steps = self.scripts.lock().unwrap().remove(0);
            let (tx, events) = broadcast::channel(64);
            let cancel = CancellationToken::new();
            let cancel_for_task = cancel.clone();
            let output: BoxFut<'static, Result<AssistantMessage, RuntimeError>> =
                Box::pin(async move {
                    let mut text = String::new();
                    let mut tokens = 0;
                    for step in steps {
                        match step {
                            Step::Chunk(s, t) => {
                                tokens = t;
                                text.push_str(s);
                                let _ = tx.send(NodeEvent::LlmChunk {
                                    text: s.into(),
                                    cumulative_tokens: t,
                                });
                            }
                            Step::Thinking(s) => {
                                let _ = tx.send(NodeEvent::ThinkingChunk { text: s.into() });
                            }
                            Step::ToolArguments(args) => {
                                let _ = tx.send(NodeEvent::ToolCallDraft {
                                    index: 0,
                                    call_id: "call-1".into(),
                                    name: "final.answer".into(),
                                    arguments_delta: args.into(),
                                });
                            }
                            Step::Done(t) => {
                                tokens = t;
                                let _ = tx.send(NodeEvent::LlmDone { total_tokens: t });
                            }
                            Step::Sleep(d) => tokio::time::sleep(d).await,
                            Step::WaitCancel => {
                                cancel_for_task.cancelled().await;
                                return Err(RuntimeError::Cancelled("script cancelled".into()));
                            }
                        }
                        if cancel_for_task.is_cancelled() {
                            return Err(RuntimeError::Cancelled("script cancelled".into()));
                        }
                    }
                    if tokens == 0 {
                        tokens = estimate_tokens(&text);
                    }
                    let mut am = Self::assistant(text);
                    am.token_usage.output = tokens;
                    Ok(am)
                });
            Observable {
                output,
                events,
                cancel,
            }
        }
    }

    fn req(stall_timeout_secs: u64) -> LlmRequest {
        LlmRequest {
            model: "m".into(),
            messages: vec![user_text_message("prompt")],
            system: None,
            input: Value::Unit,
            schema: None,
            cache_prompt: false,
            prompt_cache_key: None,
            tools: Vec::new(),
            reasoning: crate::provider::ReasoningSelection::ProviderDefault,
            stall_timeout_secs,
        }
    }

    fn entry() -> Arc<FlowEntry> {
        crate::tools::agent_ctrl::FlowRegistry::new().create_entry(
            "h".into(),
            "g".into(),
            "m".into(),
            crate::event::FlowRunId::now(),
        )
    }

    fn push_injection(
        entry: &FlowEntry,
        level: InjectionLevel,
        text: &str,
        redirect: Option<&str>,
    ) {
        entry
            .pending_injections
            .lock()
            .unwrap()
            .push(Injection::with_level(
                crate::event::TurnId::now(),
                text,
                level,
                redirect.map(str::to_string),
            ));
        entry.injection_notify.notify_one();
    }

    #[tokio::test]
    async fn authoritative_turn_id_overrides_provider_turn_for_both_call_paths() {
        let provider = ScriptProvider::new(vec![vec![Step::Done(0)]]);
        let old_turn = crate::event::TurnId::now();
        let current_turn = crate::event::TurnId::now();
        let mut request = req(1);
        request.messages = vec![
            Message::user_text(old_turn, "inherited history"),
            Message::user_text(current_turn.clone(), "current request"),
        ];

        let mut call =
            LlmStream::new(&provider, request.clone()).with_turn_id(Some(current_turn.clone()));
        let call_message = call.run().await.unwrap();
        assert_eq!(call_message.message.turn_id, current_turn);

        let (stream_tx, _stream_rx) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, request)
            .with_turn_id(Some(current_turn.clone()))
            .with_stream_tx(stream_tx);
        let stream_message = stream.run().await.unwrap();
        assert_eq!(stream_message.message.turn_id, current_turn);
    }

    #[tokio::test]
    async fn basic_streaming_returns_message_and_frames() {
        let provider = ScriptProvider::new(vec![vec![
            Step::Thinking("think"),
            Step::Chunk("hel", 1),
            Step::Chunk("lo", 2),
            Step::Done(2),
        ]]);
        let (stream_tx, mut stream_rx) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1)).with_stream_tx(stream_tx);
        let am = stream.run().await.unwrap();
        assert_eq!(am.text_concat(), "hello");
        assert!(am.timing.total_ms > 0 || am.timing.ttft_ms == Some(0));
        assert!(matches!(
            stream_rx.recv().await.unwrap(),
            StreamFrame::ThinkingChunk { .. }
        ));
        assert!(
            matches!(stream_rx.recv().await.unwrap(), StreamFrame::LlmChunk { text, .. } if text == "hel")
        );
        assert!(
            matches!(stream_rx.recv().await.unwrap(), StreamFrame::LlmChunk { text, .. } if text == "lo")
        );
        assert!(matches!(
            stream_rx.recv().await.unwrap(),
            StreamFrame::LlmDone {
                total_tokens: 2,
                ..
            }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn stall_timeout_fires_without_output_progress() {
        let gap = Step::Sleep(Duration::from_millis(600));
        let provider = ScriptProvider::new(vec![vec![
            gap.clone(),
            Step::Chunk("", 0),
            Step::Thinking(""),
            Step::ToolArguments(""),
            gap,
            Step::Chunk("late", 1),
        ]]);
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1)).with_stream_tx(stream_tx);
        let out = stream.run().await;
        assert!(
            matches!(out, Err(RuntimeError::ToolFailed(msg)) if msg.contains("llm stall timeout"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stall_timer_resets_on_each_kind_of_streamed_output() {
        let gap = Step::Sleep(Duration::from_millis(600));
        for chunk in [
            Step::Chunk("text", 1),
            Step::Thinking("thinking"),
            Step::ToolArguments("answer"),
        ] {
            let provider = ScriptProvider::new(vec![vec![
                gap.clone(),
                chunk.clone(),
                gap.clone(),
                chunk,
                gap.clone(),
                Step::Done(2),
            ]]);
            let (stream_tx, _) = broadcast::channel(16);
            let mut stream = LlmStream::new(&provider, req(1)).with_stream_tx(stream_tx);
            stream.run().await.unwrap();
        }
    }

    #[tokio::test]
    async fn l2_restart_rebuilds_request_and_succeeds() {
        let provider = ScriptProvider::new(vec![
            vec![Step::Chunk("bad", 1), Step::WaitCancel],
            vec![Step::Chunk("good", 1), Step::Done(1)],
        ]);
        let entry = entry();
        let (stream_tx, _) = broadcast::channel(16);
        let sink = EventSink::new();
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&entry)
            .with_event_sink(Some(&sink));
        let entry_for_task = entry.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            push_injection(
                &entry_for_task,
                InjectionLevel::L2CourseCorrect,
                "fix",
                None,
            );
        });
        assert_eq!(stream.run().await.unwrap().text_concat(), "good");
        assert_eq!(provider.stream_hits.load(Ordering::SeqCst), 2);
        let prompts = provider.seen_prompts.lock().unwrap().clone();
        assert!(prompts[1].contains("<user_correction>fix</user_correction>"));
        assert!(
            sink.snapshot()
                .iter()
                .any(|e| matches!(e, crate::event::Event::LlmPartialCall { .. }))
        );
    }

    #[tokio::test]
    async fn restart_before_tokens_does_not_replay_cumulative_flow_output() {
        let provider = ScriptProvider::new(vec![
            vec![Step::WaitCancel],
            vec![Step::Chunk("good", 1), Step::Done(1)],
        ]);
        let entry = entry();
        entry.publish_final_answer(&TurnId::now(), "completed prior answer");
        push_injection(&entry, InjectionLevel::L2CourseCorrect, "fix", None);
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&entry);
        assert_eq!(stream.run().await.unwrap().text_concat(), "good");
        assert_eq!(stream.base.prior_partial.as_deref(), Some(""));
        assert!(entry.output().contains("completed prior answer"));
    }

    #[tokio::test]
    async fn l2_restart_exhaustion_cancels() {
        let provider = ScriptProvider::new(vec![
            vec![Step::WaitCancel],
            vec![Step::WaitCancel],
            vec![Step::WaitCancel],
            vec![Step::WaitCancel],
        ]);
        let entry = entry();
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&entry);
        let entry_for_task = entry.clone();
        tokio::spawn(async move {
            for i in 0..4 {
                tokio::task::yield_now().await;
                push_injection(
                    &entry_for_task,
                    InjectionLevel::L2CourseCorrect,
                    &format!("fix{i}"),
                    None,
                );
            }
        });
        let out = stream.run().await;
        assert!(
            matches!(out, Err(RuntimeError::Cancelled(msg)) if msg.contains("l2 restart exhausted"))
        );
    }

    #[tokio::test]
    async fn l3_redirect_and_l4_hard_stop_return_errors() {
        let provider = ScriptProvider::new(vec![vec![Step::WaitCancel], vec![Step::WaitCancel]]);
        let first_entry = entry();
        push_injection(
            &first_entry,
            InjectionLevel::L3Redirect,
            "go",
            Some("review"),
        );
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx.clone())
            .with_entry(&first_entry);
        assert!(
            matches!(stream.run().await, Err(RuntimeError::Redirect(target)) if target == "review")
        );

        let second_entry = entry();
        push_injection(&second_entry, InjectionLevel::L4HardStop, "stop", None);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&second_entry);
        assert!(
            matches!(stream.run().await, Err(RuntimeError::Cancelled(msg)) if msg.contains("hard stop"))
        );
    }

    #[tokio::test]
    async fn l1_nudge_adds_message_and_continues() {
        let provider = ScriptProvider::new(vec![vec![Step::Chunk("ok", 1), Step::Done(1)]]);
        let entry = entry();
        push_injection(&entry, InjectionLevel::L1Nudge, "note", None);
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&entry);
        assert_eq!(stream.run().await.unwrap().text_concat(), "ok");
        assert!(
            entry
                .messages
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.text_concat().contains("[interjection] note"))
        );
    }

    #[tokio::test]
    async fn flow_cancel_returns_cancelled() {
        let provider = ScriptProvider::new(vec![vec![Step::WaitCancel]]);
        let temp = tempfile::TempDir::new().unwrap();
        let session = Session::open(temp.path()).unwrap();
        session.begin_turn(user_text_message("hi"));
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_session(&session);
        let fut = async {
            tokio::task::yield_now().await;
            session.cancel_flow();
        };
        tokio::join!(stream.run(), fut).0.unwrap_err();
    }

    #[tokio::test]
    async fn spawned_flow_cancel_interrupts_in_flight_provider_stream() {
        let provider = ScriptProvider::new(vec![vec![Step::WaitCancel]]);
        let entry = entry();
        let cancel = entry.cancel.clone();
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(60))
            .with_stream_tx(stream_tx)
            .with_entry(&entry);
        let cancel_task = async move {
            tokio::task::yield_now().await;
            cancel.cancel();
        };
        let result = tokio::time::timeout(std::time::Duration::from_millis(250), async {
            tokio::join!(stream.run(), cancel_task).0
        })
        .await
        .expect("entry cancellation must wake the provider stream");
        assert!(
            matches!(result, Err(RuntimeError::Cancelled(message)) if message.contains("flow cancelled"))
        );
    }

    #[tokio::test]
    async fn entry_side_effects_update_output_iteration_and_assistant_done() {
        let provider = ScriptProvider::new(vec![vec![Step::Chunk("hi", 1), Step::Done(1)]]);
        let entry = entry();
        let mut flow_rx = entry.stream_tx.subscribe();
        let (stream_tx, _) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_entry(&entry);
        stream.run().await.unwrap();
        assert_eq!(entry.output(), "hi");
        assert_eq!(entry.iteration.load(Ordering::SeqCst), 1);
        assert!(matches!(
            flow_rx.recv().await.unwrap(),
            crate::tools::agent_ctrl::FlowEvent::OutputReady
        ));
    }

    #[tokio::test]
    async fn watch_rules_abort_and_warn() {
        use atman_rt::ast::{Ident, OnBlock, Span, WatchAction, WatchDecl, WatchEvent};

        let provider = ScriptProvider::new(vec![vec![Step::Chunk("danger", 3), Step::Done(3)]]);
        let (stream_tx, _) = broadcast::channel(16);
        let sink = EventSink::new();
        let decl = WatchDecl {
            target: Ident::new("x", Span::default()),
            on_blocks: vec![OnBlock {
                event: WatchEvent::Token {
                    patterns: vec!["danger".into()],
                },
                actions: vec![
                    WatchAction::Abort { msg: None },
                    WatchAction::Warn {
                        msg: Some(atman_rt::ast::Expr::Literal(atman_rt::ast::Literal::Str(
                            "warn".into(),
                        ))),
                    },
                ],
            }],
        };
        let rules = WatchRules::compile(&[&decl]);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_watch_rules(rules)
            .with_event_sink(Some(&sink));
        assert!(
            matches!(stream.run().await, Err(RuntimeError::Aborted(msg)) if msg.contains("danger"))
        );
        assert!(sink.snapshot().iter().any(
            |e| matches!(e, crate::event::Event::WatchWarn { message, .. } if message == "warn")
        ));
    }

    #[tokio::test]
    async fn stream_and_frame_tx_both_receive_frames_via_fallback_rules() {
        let provider = ScriptProvider::new(vec![vec![Step::Chunk("x", 1), Step::Done(1)]]);
        let (stream_tx, mut stream_rx) = broadcast::channel(16);
        let (frame_tx, mut frame_rx) = broadcast::channel(16);
        let mut stream = LlmStream::new(&provider, req(1))
            .with_stream_tx(stream_tx)
            .with_frame_tx(Some(frame_tx));
        stream.run().await.unwrap();
        assert!(matches!(
            stream_rx.recv().await.unwrap(),
            StreamFrame::LlmChunk { .. }
        ));
        assert!(
            frame_rx.try_recv().is_err(),
            "fallback must not receive when primary is set"
        );
    }

    #[tokio::test]
    async fn no_stream_tx_uses_non_streaming_call() {
        let provider = ScriptProvider::new(vec![vec![Step::Chunk("stream", 1)]]);
        let mut stream = LlmStream::new(&provider, req(1));
        assert_eq!(stream.run().await.unwrap().text_concat(), "call-path");
        assert_eq!(provider.call_hits.load(Ordering::SeqCst), 1);
        assert_eq!(provider.stream_hits.load(Ordering::SeqCst), 0);
    }
}

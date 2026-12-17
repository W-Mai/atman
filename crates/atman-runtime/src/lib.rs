pub mod activity;
pub mod agent_results;
pub mod approval;
pub mod atman_host;
pub mod atman_runtime;
pub mod attachment_store;
pub mod audio;
pub mod auth_store;
pub mod compaction;
pub mod config_hub;
pub mod config_migration;
pub mod config_provider;
pub mod context_plan;
pub mod cost;
pub mod crystallize;
pub mod editor_resources;
pub mod error;
pub mod eval;
pub mod event;
pub mod event_log;
pub mod event_writer;
pub mod exec;
pub mod executor;
mod file_lock;
pub mod flow_authority;
pub mod flow_meta;
pub mod flow_registry;
pub mod flow_runtime;
pub mod flow_store;
pub mod flow_workspace;
pub mod form;
pub mod fs_access;
pub mod git;
pub mod git_workspace;
pub mod goal;
pub mod help;
pub mod history_index;
pub mod history_search;
pub mod history_store;
pub mod humanize;
pub mod hunk;
pub mod index;
pub mod injection;
pub mod injection_classifier;
pub mod invocation_env;
pub mod known_models;
pub mod lifecycle;
pub mod mcp;
pub mod mcp_config;
pub mod mcp_service;
pub mod memory;
pub mod message;
pub mod message_stream;
pub mod meta_commands;
pub mod migration;
pub mod model_registry;
pub mod nodegraph;
pub mod notify;
pub mod oauth;
pub mod oauth_login;
pub mod oauth_server;
pub mod operator_work;
mod panic_capture;
pub mod peer_authority;
mod read_work;
mod retained_file;

/// Reports whether the current thread is inside an active panic-capture
/// boundary. Panic hooks can use this to skip side effects for a panic that
/// will be caught.
#[doc(hidden)]
pub fn is_panic_capture_active() -> bool {
    panic_capture::is_active()
}

/// Contains a synchronous panic at a fallible external boundary.
///
/// The TUI panic hook leaves the terminal active while this scope catches the panic.
#[doc(hidden)]
pub fn capture_blocking_panic<T>(operation: impl FnOnce() -> T) -> Option<T> {
    panic_capture::blocking(operation).ok()
}

pub mod permission;
pub mod permission_audit;
pub mod platform;
pub mod presentation;
pub mod preview_store;
pub mod project_catalog;
pub mod projection;
pub mod prompt_suggestion;
pub mod provider;
pub mod provider_lifecycle;
pub mod providers;
pub mod redact;
pub mod remote_host;
pub mod rendezvous;
pub mod routing;
pub mod safety;
pub mod sandbox;
pub mod session;
pub mod session_meta;
pub mod session_naming;
pub mod settings_catalog;
pub mod shell;
pub mod source_program;
pub mod ssh_config;
pub mod ssh_tunnel;
pub mod storage;
pub mod stream;
pub(crate) mod streaming;
pub mod submission_queue;
pub mod suggest;
pub mod task_registry;
pub mod teleport;
pub mod templates;
pub mod tls;
pub mod tool;
pub mod tool_naming;
mod tool_schedule;
pub mod tools;
pub mod trust;
pub mod user_input;
pub mod validate;
pub mod value;
mod vm_delegate;
pub use watch::WatchHub;
pub mod watch;
pub mod workflow;

pub use atman_host::AtmanHost;
pub use atman_macros::runtime_tools as tools;
pub use atman_rt::ToolCallMode;
pub use atman_runtime::{AtmanRuntime, AtmanRuntimeOptions};
pub use attachment_store::AttachmentStore;
pub use context_plan::{
    ContentDigest, ContextCacheObservation, ContextCachePlan, ContextCacheResetReason,
    ContextCallIdentity, ContextCallPurpose, ContextCallScope, ContextEpoch, ContextPlanId,
    ContextPrefixLane, ContextPrefixProfile, ContextPrefixSnapshot, ContextRecord,
    ContextRecordAuthority, ContextRecordBody, ContextRecordRetention, ContextRecordSpec,
    ContextTokenLanes, ContextUsageKey, ContextUsageRecord, ModelContextPlan, TokenUsageSource,
};
pub use cost::{CostSummary, summarize_by_model, summarize_by_provider, total};
pub use error::RuntimeError;
pub use event::{Event, EventSink, FlowStatus, LlmCallStatus, NodeEvent, Observable};
pub use executor::{Executor, InstanceInvocation, RootInvocation};
pub use hunk::{ApplyError, EditProposal, Hunk, HunkLine};
pub use injection::{Injection, InjectionId, InjectionSource, InjectionState};
pub use invocation_env::InvocationEnv;
pub use message::{ImageData, ImageSource, Message, MessagePart, MessageRole};
pub use projection::message_window::{TranscriptEntry, replay_transcript_from};
pub use provider::{LlmRequest, Provider, ProviderCapabilities, ProviderRegistry, TokenUsage};
pub use provider_lifecycle::{
    ProviderCatalogRefreshOutcome, ProviderLifecycle, ProviderLifecycleError,
    ProviderLifecycleOutcome, ProviderReconcileOutcome, ProviderStateChange,
};
pub use session::{
    CompactReviewDecision, CompactReviewMode, CompactReviewRegistry, ContextSnapshot,
    ContextUsageBucket, PendingCompactReview, Session, SessionId,
};
pub use submission_queue::{
    QueuedSubmission, QueuedSubmissionView, SubmissionId, SubmissionMove, SubmissionQueueError,
};
pub use task_registry::{
    TaskDisplay, TaskEvent, TaskFilter, TaskId, TaskKind, TaskRegistry, TaskSnapshot, TaskStatus,
};
pub use tool::{
    CancelBehavior, RegisterError, Tier, Tool, ToolArgs, ToolCtx, ToolDefinition, ToolRegistry,
    ToolResult,
};
pub use tool_naming::{ToolNaming, from_wire, to_wire};
pub use tool_schedule::{
    AccessMode, ResourceAccess, ResourceKey, SchedulingClaims, SchedulingPolicy,
};
pub use validate::{ValidationError, validate};
pub use value::{AtmanPayload, AtmanValue as Value, ValueJson};
pub use workflow::{NodeStatus, Parallelism, WorkflowGraph, WorkflowNode, WorkflowNodeKind};

/// Dependencies used by generated tool bindings.
#[doc(hidden)]
pub mod __private {
    pub use serde_json;
}

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Deref;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::event::{Event, FlowNodeStatus, FlowStatus, TurnId};
use crate::permission::PermissionGroupId;
use crate::permission_audit::{PermissionGroupAudit, PermissionRequestAudit};
use crate::stream::StreamFrame;
use crate::workflow::{
    ApprovalState, LlmStats, NodeStatus, Parallelism, WorkflowGraph, WorkflowNode,
    WorkflowNodeKind, WorkflowPermissionIdentity, WorkflowPermissionRequest,
    WorkflowPermissionState,
};

use super::workflow_permission::{PermissionProjection, ToolKey};
pub use super::workflow_summary::{
    WorkflowAggregateStatus, WorkflowCounts, WorkflowLlmAggregate, WorkflowLlmRoute,
    WorkflowSummary, workflow_llm_display,
};

type NodePath = Vec<usize>;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PerfCounters {
    indexed_lookups: u64,
    path_steps: u64,
}

#[cfg(test)]
thread_local! {
    static PERF_COUNTERS: std::cell::Cell<PerfCounters> = const {
        std::cell::Cell::new(PerfCounters {
            indexed_lookups: 0,
            path_steps: 0,
        })
    };
}

#[cfg(test)]
fn reset_perf_counters() {
    PERF_COUNTERS.with(|counters| counters.set(PerfCounters::default()));
}

#[cfg(test)]
fn perf_counters() -> PerfCounters {
    PERF_COUNTERS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn count_indexed_lookup(path: &[usize]) {
    PERF_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.indexed_lookups = value.indexed_lookups.saturating_add(1);
        value.path_steps = value.path_steps.saturating_add(path.len() as u64);
        counters.set(value);
    });
}

#[derive(Clone, Debug, Default)]
struct WorkflowIndex {
    node_paths: HashMap<String, NodePath>,
    tool_paths: HashMap<ToolKey, NodePath>,
    first_tool_paths: HashMap<String, NodePath>,
    tool_keys_by_node: HashMap<String, ToolKey>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectionDelta {
    pub revision: u64,
    pub dirty_nodes: Vec<String>,
    pub structural_changed: bool,
    pub layout_changed: bool,
}

impl ProjectionDelta {
    pub fn changed(&self) -> bool {
        self.structural_changed || self.layout_changed || !self.dirty_nodes.is_empty()
    }
}

#[derive(Default)]
struct PendingDelta {
    dirty_nodes: Vec<String>,
    structural_changed: bool,
    layout_changed: bool,
    projection_changed: bool,
}

impl PendingDelta {
    fn mark(&mut self, node_id: impl Into<String>) {
        let node_id = node_id.into();
        if !self.dirty_nodes.contains(&node_id) {
            self.dirty_nodes.push(node_id);
        }
        self.layout_changed = true;
        self.projection_changed = true;
    }

    fn mark_structure(&mut self, parent_id: Option<&str>, node_id: &str) {
        if let Some(parent_id) = parent_id {
            self.mark(parent_id);
        }
        self.mark(node_id);
        self.structural_changed = true;
    }

    fn merge(&mut self, other: Self) {
        for node_id in other.dirty_nodes {
            self.mark(node_id);
        }
        self.structural_changed |= other.structural_changed;
        self.layout_changed |= other.layout_changed;
        self.projection_changed |= other.projection_changed;
    }

    fn changed(&self) -> bool {
        self.projection_changed
            || self.structural_changed
            || self.layout_changed
            || !self.dirty_nodes.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct WorkflowProjection {
    graph: WorkflowGraph,
    index: WorkflowIndex,
    permissions: PermissionProjection,
    summary: WorkflowSummary,
    edits: crate::activity::ActivityAccumulator,
    observed_edits: Option<crate::activity::ActivitySummary>,
    revision: u64,
}

impl PartialEq for WorkflowProjection {
    fn eq(&self, other: &Self) -> bool {
        self.graph == other.graph
            && self.edits == other.edits
            && self.observed_edits == other.observed_edits
    }
}

impl Serialize for WorkflowProjection {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.graph.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WorkflowProjection {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        WorkflowGraph::deserialize(deserializer).map(Self::from)
    }
}

impl Deref for WorkflowProjection {
    type Target = WorkflowGraph;

    fn deref(&self) -> &Self::Target {
        &self.graph
    }
}

impl From<WorkflowGraph> for WorkflowProjection {
    fn from(graph: WorkflowGraph) -> Self {
        let mut projection = Self {
            graph,
            index: WorkflowIndex::default(),
            permissions: PermissionProjection::default(),
            summary: WorkflowSummary::default(),
            edits: crate::activity::ActivityAccumulator::default(),
            observed_edits: None,
            revision: 0,
        };
        projection.rebuild_index();
        projection
    }
}

impl From<WorkflowProjection> for WorkflowGraph {
    fn from(projection: WorkflowProjection) -> Self {
        projection.graph
    }
}

/// Renderer input from a remote, read-only observation. Structured permission identities travel as pairs.
#[derive(Serialize, Deserialize)]
pub struct WorkflowReadGraph {
    turn_id: TurnId,
    root: Vec<WorkflowNode>,
    permission_requests: Vec<(WorkflowPermissionIdentity, WorkflowPermissionRequest)>,
    permission_groups: BTreeMap<PermissionGroupId, PermissionGroupAudit>,
    resolved_permission_groups: BTreeSet<PermissionGroupId>,
    edits: crate::activity::ActivitySummary,
}

impl WorkflowReadGraph {
    pub fn into_projection(self) -> WorkflowProjection {
        let mut projection = WorkflowProjection::from(WorkflowGraph {
            turn_id: self.turn_id,
            root: self.root,
            permission_requests: self.permission_requests.into_iter().collect(),
            permission_groups: self.permission_groups,
            resolved_permission_groups: self.resolved_permission_groups,
        });
        projection.observed_edits = Some(self.edits);
        projection
    }
}

impl WorkflowProjection {
    pub fn new(turn_id: TurnId) -> Self {
        WorkflowGraph::new(turn_id).into()
    }

    pub fn graph(&self) -> &WorkflowGraph {
        &self.graph
    }

    pub fn read_graph(&self) -> WorkflowReadGraph {
        WorkflowReadGraph {
            turn_id: self.graph.turn_id.clone(),
            root: self.graph.root.clone(),
            permission_requests: self.graph.permission_requests.clone().into_iter().collect(),
            permission_groups: self.graph.permission_groups.clone(),
            resolved_permission_groups: self.graph.resolved_permission_groups.clone(),
            edits: self.applied_edits(),
        }
    }

    pub fn into_graph(self) -> WorkflowGraph {
        self.graph
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn summary(&self) -> &WorkflowSummary {
        &self.summary
    }

    /// Applied edit receipts in this projection's original source scope.
    pub fn applied_edits(&self) -> crate::activity::ActivitySummary {
        self.observed_edits
            .clone()
            .unwrap_or_else(|| self.edits.summary())
    }

    /// Last tool in the same depth-first order used by the workflow outline.
    pub fn last_tool(&self) -> Option<(&WorkflowNode, &[usize])> {
        fn visit(nodes: &[WorkflowNode]) -> Option<&WorkflowNode> {
            nodes.iter().rev().find_map(|node| {
                visit(&node.children).or_else(|| {
                    matches!(node.kind, WorkflowNodeKind::ToolCall { .. }).then_some(node)
                })
            })
        }
        let node = visit(&self.graph.root)?;
        Some((node, self.index.node_paths.get(&node.id)?.as_slice()))
    }

    pub fn find_node(&self, id: &str) -> Option<&WorkflowNode> {
        let path = self.index.node_paths.get(id)?;
        node_at_path(&self.graph.root, path)
    }

    pub fn parent_node(&self, id: &str) -> Option<&WorkflowNode> {
        let (_, parent) = self.index.node_paths.get(id)?.split_last()?;
        node_at_path(&self.graph.root, parent)
    }

    pub fn descendant_pending_permissions(&self, flow_node_id: &str) -> usize {
        let Some(node) = self.find_node(flow_node_id) else {
            return 0;
        };
        let mut run_ids = Vec::new();
        collect_flow_run_ids(node, &mut run_ids);
        run_ids.sort_unstable();
        run_ids.dedup();
        run_ids
            .iter()
            .map(|run_id| self.permissions.pending_count_for_run(run_id))
            .sum()
    }

    pub fn permission_request_for_node(&self, node_id: &str) -> Option<&WorkflowPermissionRequest> {
        let tool_key = self.index.tool_keys_by_node.get(node_id)?;
        self.permissions
            .winner_request_for_tool(&self.graph, tool_key)
    }

    pub fn permission_group_progress(
        &self,
        group_id: &crate::permission::PermissionGroupId,
    ) -> Option<(usize, usize)> {
        self.permissions.group_progress(group_id)
    }

    pub fn apply_batch<'a>(
        &mut self,
        events: impl IntoIterator<Item = &'a Event>,
    ) -> ProjectionDelta {
        let mut pending = PendingDelta::default();
        for event in events {
            pending.merge(self.apply_event_inner(event, Utc::now(), false));
        }
        self.commit(pending)
    }

    pub fn apply_event(&mut self, event: &Event) -> ProjectionDelta {
        let pending = self.apply_event_inner(event, Utc::now(), false);
        self.commit(pending)
    }

    /// Apply a record already scoped to this instance and turn, retaining its timestamp. An external creator is not a missing local parent.
    pub fn apply_recorded_event(&mut self, event: &Event, at: DateTime<Utc>) -> ProjectionDelta {
        let pending = self.apply_event_inner(event, at, true);
        self.commit(pending)
    }

    /// Publish tool outcomes without inventing a timestamp for a message that has none.
    pub fn apply_published_message(
        &mut self,
        run: &crate::event::FlowRunId,
        message: &crate::message::Message,
    ) -> ProjectionDelta {
        let pending = self.apply_tool_results(Some(&run.0.to_string()), message, None);
        self.commit(pending)
    }

    /// Close unfinished nodes at the recorded invocation boundary, retaining already finished results and times.
    pub fn finish_invocation(
        &mut self,
        outcome: atman_rt::TurnOutcome,
        at: DateTime<Utc>,
    ) -> ProjectionDelta {
        let status = match outcome {
            atman_rt::TurnOutcome::Completed => NodeStatus::Ok,
            atman_rt::TurnOutcome::Interrupted(atman_rt::Interruption::Cancelled) => {
                NodeStatus::Cancelled
            }
            atman_rt::TurnOutcome::Interrupted(_) => NodeStatus::Err,
        };
        let mut pending = PendingDelta::default();
        for node in &mut self.graph.root {
            cascade_terminate(node, status, at);
            if self.summary.sync_subtree(node, true) {
                pending.mark(&node.id);
            }
        }
        pending.merge(self.interrupt_permissions("invocation ended"));
        self.commit(pending)
    }

    pub fn apply_stream_frame(&mut self, frame: &StreamFrame) -> ProjectionDelta {
        self.apply_stream_frame_at(frame, None)
    }

    pub fn apply_stream_frame_at(
        &mut self,
        frame: &StreamFrame,
        override_ts: Option<DateTime<Utc>>,
    ) -> ProjectionDelta {
        let pending = self.apply_stream_frame_inner(frame, override_ts);
        self.commit(pending)
    }

    pub fn interrupt_pending_permissions(&mut self) -> ProjectionDelta {
        let pending = self.interrupt_permissions("interrupted at end of persisted history");
        self.commit(pending)
    }

    fn interrupt_permissions(&mut self, reason: &str) -> PendingDelta {
        let pending_identities = self.permissions.pending_identities();
        let mut pending = PendingDelta::default();
        for identity in pending_identities {
            let Some(request) = self.graph.permission_requests.get(&identity).cloned() else {
                continue;
            };
            let mut payload = request.payload;
            payload.reason = Some(reason.into());
            pending.merge(self.apply_permission_transition(
                identity,
                payload,
                WorkflowPermissionState::Interrupted,
            ));
        }
        pending
    }

    pub fn apply_permission_request(
        &mut self,
        payload: &PermissionRequestAudit,
        state: WorkflowPermissionState,
    ) -> ProjectionDelta {
        let Some(request_id) = payload.request_id.clone() else {
            return ProjectionDelta {
                revision: self.revision,
                ..ProjectionDelta::default()
            };
        };
        self.apply_permission_request_with_identity(
            WorkflowPermissionIdentity::Canonical { request_id },
            payload,
            state,
        )
    }

    pub fn apply_permission_request_with_identity(
        &mut self,
        identity: WorkflowPermissionIdentity,
        payload: &PermissionRequestAudit,
        state: WorkflowPermissionState,
    ) -> ProjectionDelta {
        self.apply_permission_requests([(identity, payload.clone(), state)])
    }

    pub fn apply_permission_requests(
        &mut self,
        requests: impl IntoIterator<
            Item = (
                WorkflowPermissionIdentity,
                PermissionRequestAudit,
                WorkflowPermissionState,
            ),
        >,
    ) -> ProjectionDelta {
        let mut pending = PendingDelta::default();
        for (identity, payload, state) in requests {
            pending.merge(self.apply_permission_transition(identity, payload, state));
        }
        self.commit(pending)
    }

    pub fn apply_permission_group(
        &mut self,
        payload: &PermissionGroupAudit,
        resolved: bool,
    ) -> ProjectionDelta {
        let pending = self.apply_permission_group_update(payload, resolved);
        self.commit(pending)
    }

    fn apply_event_inner(
        &mut self,
        event: &Event,
        at: DateTime<Utc>,
        instance_scoped: bool,
    ) -> PendingDelta {
        match event {
            Event::FileEditApplied { path, metrics, .. } => self.observe_edit(path, *metrics),
            Event::FlowStart {
                run_id,
                flow_name,
                parent_run_id,
                parent_node_id,
                ..
            } => self.insert_flow(
                run_id.0.to_string(),
                flow_name.clone(),
                parent_run_id.as_ref().map(|id| id.0.to_string()),
                parent_node_id.clone(),
                at,
                instance_scoped,
            ),
            Event::FlowEnd { run_id, status, .. } => {
                let status = match status {
                    FlowStatus::Ok => NodeStatus::Ok,
                    FlowStatus::Errored { .. } => NodeStatus::Err,
                    FlowStatus::Cancelled => NodeStatus::Cancelled,
                };
                self.finish_node(&run_id.0.to_string(), status, None, at, instance_scoped)
            }
            Event::FlowNodeStart {
                run_id,
                node_id,
                kind,
                label,
                parent_node_id,
                ..
            } => self.insert_flow_node(
                &run_id.0.to_string(),
                node_id,
                kind,
                label,
                parent_node_id.as_deref(),
                at,
            ),
            Event::FlowNodeEnd {
                run_id,
                node_id,
                status,
                output_preview,
                ..
            } => {
                let status = match status {
                    FlowNodeStatus::Ok => NodeStatus::Ok,
                    FlowNodeStatus::Err => NodeStatus::Err,
                    FlowNodeStatus::Cancelled => NodeStatus::Cancelled,
                };
                self.finish_node(
                    &scope_id(&run_id.0.to_string(), node_id),
                    status,
                    output_preview.as_deref(),
                    at,
                    false,
                )
            }
            Event::LlmCall {
                run_id,
                node_id,
                model,
                provider,
                context_call_purpose,
                context_call_identity,
                usage,
                wallclock_ms,
                ttft_ms,
                tokens_per_second,
                ..
            } => {
                let Some((run_id, node_id)) = run_id.as_ref().zip(node_id.as_deref()) else {
                    return PendingDelta::default();
                };
                self.set_llm_stats(
                    &scope_id(&run_id.0.to_string(), node_id),
                    LlmStats {
                        model: model.clone(),
                        provider: provider.clone(),
                        context_call_purpose: context_call_purpose.unwrap_or_default(),
                        context_call_scope: context_call_identity
                            .as_ref()
                            .map(|identity| identity.scope)
                            .unwrap_or(crate::context_plan::ContextCallScope::Root),
                        input_tokens: usage.input,
                        output_tokens: usage.output,
                        cache_read: usage.cached_input,
                        cache_write: usage.cache_write,
                        ttft_ms: ttft_ms.unwrap_or(0),
                        tokens_per_second: tokens_per_second.unwrap_or(0.0),
                        wallclock_ms: *wallclock_ms,
                    },
                )
            }
            Event::ToolNode {
                run_id,
                parent_node_id,
                tool_use_id,
                tool_name,
                args_preview,
                call_intent,
                ..
            } => self.insert_tool(
                &run_id.0.to_string(),
                parent_node_id,
                tool_use_id,
                tool_name,
                args_preview,
                call_intent.clone(),
                at,
            ),
            Event::ToolResultMsg {
                flow_run_id,
                message,
                ..
            } => self.apply_tool_results(
                flow_run_id.as_ref().map(|id| id.0.to_string()).as_deref(),
                message,
                Some(at),
            ),
            Event::ToolPendingApproval {
                run_id,
                tool_use_id,
                level,
                preview,
                ..
            } => self.set_tool_approval(
                &run_id.0.to_string(),
                tool_use_id,
                ApprovalState::Pending {
                    level: level.clone(),
                    preview: preview.clone(),
                },
            ),
            Event::ToolApproved {
                run_id,
                tool_use_id,
                ..
            } => {
                self.set_tool_approval(&run_id.0.to_string(), tool_use_id, ApprovalState::Approved)
            }
            Event::ToolDenied {
                run_id,
                tool_use_id,
                reason,
                ..
            } => self.set_tool_approval(
                &run_id.0.to_string(),
                tool_use_id,
                ApprovalState::Denied {
                    reason: reason.clone(),
                },
            ),
            Event::PermissionRequestCreated { payload }
            | Event::PermissionRequestTargeted { payload }
            | Event::PermissionRequestDeferred { payload } => {
                if payload.decision_id.is_some() {
                    PendingDelta::default()
                } else {
                    self.apply_permission_inner(payload, WorkflowPermissionState::Pending)
                }
            }
            Event::PermissionRequestApproved { payload } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Approved)
            }
            Event::PermissionRequestDenied { payload } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Denied)
            }
            Event::PermissionRequestCancelled { payload } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Cancelled)
            }
            Event::UnrestrictedExecution { payload } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Unrestricted)
            }
            Event::PermissionGroupCreated { payload }
            | Event::PermissionGroupUpdated { payload } => {
                self.apply_permission_group_inner(payload, false)
            }
            Event::PermissionGroupResolved { payload } => {
                self.apply_permission_group_inner(payload, true)
            }
            _ => PendingDelta::default(),
        }
    }

    fn apply_stream_frame_inner(
        &mut self,
        frame: &StreamFrame,
        override_ts: Option<DateTime<Utc>>,
    ) -> PendingDelta {
        let now = override_ts.unwrap_or_else(Utc::now);
        match frame {
            StreamFrame::FileEditApplied { path, metrics, .. } => self.observe_edit(path, *metrics),
            StreamFrame::FlowGraph { run_id, graph } => self.insert_flow(
                run_id.clone(),
                graph.flow_name.clone(),
                None,
                None,
                now,
                true,
            ),
            StreamFrame::FlowStart {
                run_id,
                flow_name,
                parent_run_id,
                parent_node_id,
            } => self.insert_flow(
                run_id.clone(),
                flow_name.clone(),
                parent_run_id.clone(),
                parent_node_id.clone(),
                now,
                true,
            ),
            StreamFrame::FlowNodeStart {
                run_id,
                node_id,
                kind,
                label,
                parent_node_id,
            } => {
                self.insert_flow_node(run_id, node_id, kind, label, parent_node_id.as_deref(), now)
            }
            StreamFrame::FlowNodeEnd {
                run_id,
                node_id,
                status,
                output_preview,
                ..
            } => {
                let status = match status {
                    FlowNodeStatus::Ok => NodeStatus::Ok,
                    FlowNodeStatus::Err => NodeStatus::Err,
                    FlowNodeStatus::Cancelled => NodeStatus::Cancelled,
                };
                self.finish_node(
                    &scope_id(run_id, node_id),
                    status,
                    output_preview.as_deref(),
                    now,
                    false,
                )
            }
            StreamFrame::LlmCallStats {
                model,
                provider,
                context_call_purpose,
                context_call_scope,
                input_tokens,
                output_tokens,
                cache_read,
                cache_write,
                ttft_ms,
                tokens_per_second,
                wallclock_ms,
                run_id,
                node_id,
            } => {
                let Some((run_id, node_id)) = run_id.as_deref().zip(node_id.as_deref()) else {
                    return PendingDelta::default();
                };
                self.set_llm_stats(
                    &scope_id(run_id, node_id),
                    LlmStats {
                        model: model.clone(),
                        provider: provider.clone(),
                        context_call_purpose: *context_call_purpose,
                        context_call_scope: *context_call_scope,
                        input_tokens: *input_tokens,
                        output_tokens: *output_tokens,
                        cache_read: *cache_read,
                        cache_write: *cache_write,
                        ttft_ms: *ttft_ms,
                        tokens_per_second: *tokens_per_second,
                        wallclock_ms: *wallclock_ms,
                    },
                )
            }
            StreamFrame::ToolNode {
                run_id,
                parent_node_id,
                tool_use_id,
                tool,
                args_preview,
                call_intent,
                ..
            } => self.insert_tool(
                run_id,
                parent_node_id,
                tool_use_id,
                tool,
                args_preview,
                call_intent.clone(),
                now,
            ),
            StreamFrame::ToolUseDone {
                id, ok, preview, ..
            } => self.finish_tool(None, id, *ok, preview, Some(now), false),
            StreamFrame::FlowDone {
                run_id,
                ok,
                cancelled,
                ..
            } => {
                let status = if *cancelled {
                    NodeStatus::Cancelled
                } else if *ok {
                    NodeStatus::Ok
                } else {
                    NodeStatus::Err
                };
                self.finish_node(run_id, status, None, now, true)
            }
            StreamFrame::ToolResultMsg {
                flow_run_id,
                message,
            } => self.apply_tool_results(flow_run_id.as_deref(), message, Some(now)),
            StreamFrame::ToolPendingApproval {
                run_id,
                tool_use_id,
                level,
                preview,
                ..
            } => self.set_tool_approval(
                run_id,
                tool_use_id,
                ApprovalState::Pending {
                    level: level.clone(),
                    preview: preview.clone(),
                },
            ),
            StreamFrame::ToolApproved {
                run_id,
                tool_use_id,
                ..
            } => self.set_tool_approval(run_id, tool_use_id, ApprovalState::Approved),
            StreamFrame::ToolDenied {
                run_id,
                tool_use_id,
                reason,
            } => self.set_tool_approval(
                run_id,
                tool_use_id,
                ApprovalState::Denied {
                    reason: reason.clone(),
                },
            ),
            StreamFrame::PermissionRequestCreated { payload, .. }
            | StreamFrame::PermissionRequestTargeted { payload, .. }
            | StreamFrame::PermissionRequestDeferred { payload, .. } => {
                if payload.decision_id.is_some() {
                    PendingDelta::default()
                } else {
                    self.apply_permission_inner(payload, WorkflowPermissionState::Pending)
                }
            }
            StreamFrame::PermissionRequestApproved { payload, .. } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Approved)
            }
            StreamFrame::PermissionRequestDenied { payload, .. } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Denied)
            }
            StreamFrame::PermissionRequestCancelled { payload, .. } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Cancelled)
            }
            StreamFrame::UnrestrictedExecution { payload, .. } => {
                self.apply_permission_inner(payload, WorkflowPermissionState::Unrestricted)
            }
            StreamFrame::PermissionGroupCreated { payload, .. }
            | StreamFrame::PermissionGroupUpdated { payload, .. } => {
                self.apply_permission_group_inner(payload, false)
            }
            StreamFrame::PermissionGroupResolved { payload, .. } => {
                self.apply_permission_group_inner(payload, true)
            }
            _ => PendingDelta::default(),
        }
    }

    fn insert_flow(
        &mut self,
        run_id: String,
        flow_name: String,
        parent_run_id: Option<String>,
        parent_node_id: Option<String>,
        now: DateTime<Utc>,
        fallback_to_root: bool,
    ) -> PendingDelta {
        if self.index.node_paths.contains_key(&run_id) {
            return PendingDelta::default();
        }
        let kind = if parent_run_id.is_some() {
            WorkflowNodeKind::Subflow {
                run_id: run_id.clone(),
                flow_name: flow_name.clone(),
            }
        } else {
            WorkflowNodeKind::Flow {
                run_id: run_id.clone(),
                flow_name: flow_name.clone(),
            }
        };
        let node = WorkflowNode {
            id: run_id.clone(),
            kind,
            label: flow_name,
            status: NodeStatus::Running,
            started_at: Some(now),
            ended_at: None,
            output_preview: None,
            children: Vec::new(),
            parallelism: Parallelism::Serial,
            approval: None,
            llm_stats: None,
        };
        let parent_id = parent_run_id
            .as_deref()
            .zip(parent_node_id.as_deref())
            .map(|(parent_run_id, parent_node_id)| scope_id(parent_run_id, parent_node_id));
        if let Some(parent_id) = parent_id.as_deref()
            && self.append_child(parent_id, node.clone(), None)
        {
            let mut delta = PendingDelta::default();
            delta.mark_structure(Some(parent_id), &run_id);
            return delta;
        }
        if parent_id.is_none() || fallback_to_root {
            self.append_root(node, None);
            let mut delta = PendingDelta::default();
            delta.mark_structure(None, &run_id);
            return delta;
        }
        PendingDelta::default()
    }

    fn insert_flow_node(
        &mut self,
        run_id: &str,
        node_id: &str,
        node_kind: &crate::nodegraph::NodeKind,
        label: &str,
        parent_node_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> PendingDelta {
        let id = scope_id(run_id, node_id);
        if self.index.node_paths.contains_key(&id) {
            return PendingDelta::default();
        }
        let parent_id = parent_node_id
            .map(|parent| scope_id(run_id, parent))
            .unwrap_or_else(|| run_id.to_string());
        let kind = parse_branch_index(node_id).map_or_else(
            || WorkflowNodeKind::Stmt {
                node_kind: node_kind.clone(),
            },
            |branch_index| WorkflowNodeKind::FanoutBranch { branch_index },
        );
        let parallel = matches!(kind, WorkflowNodeKind::FanoutBranch { .. });
        let node = WorkflowNode {
            id: id.clone(),
            kind,
            label: label.to_string(),
            status: NodeStatus::Running,
            started_at: Some(now),
            ended_at: None,
            output_preview: None,
            children: Vec::new(),
            parallelism: Parallelism::Serial,
            approval: None,
            llm_stats: None,
        };
        if !self.append_child(&parent_id, node, None) {
            return PendingDelta::default();
        }
        if parallel {
            self.mutate_node(&parent_id, |parent| {
                if parent.parallelism == Parallelism::Parallel {
                    false
                } else {
                    parent.parallelism = Parallelism::Parallel;
                    true
                }
            });
        }
        let mut delta = PendingDelta::default();
        delta.mark_structure(Some(&parent_id), &id);
        delta
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_tool(
        &mut self,
        run_id: &str,
        parent_node_id: &str,
        tool_use_id: &str,
        tool: &str,
        args_preview: &str,
        call_intent: Option<crate::message::ToolCallIntent>,
        now: DateTime<Utc>,
    ) -> PendingDelta {
        let id = tool_node_id(run_id, tool_use_id);
        if self.index.node_paths.contains_key(&id) {
            return PendingDelta::default();
        }
        let parent_id = scope_id(run_id, parent_node_id);
        let tool_key = (run_id.to_string(), tool_use_id.to_string());
        let node = WorkflowNode {
            id: id.clone(),
            kind: WorkflowNodeKind::ToolCall {
                tool_use_id: tool_use_id.to_string(),
                tool: tool.to_string(),
                args_preview: args_preview.to_string(),
                call_intent,
                result_preview: None,
            },
            label: tool.to_string(),
            status: NodeStatus::Running,
            started_at: Some(now),
            ended_at: None,
            output_preview: None,
            children: Vec::new(),
            parallelism: Parallelism::Serial,
            approval: self.permissions.approval_for_tool(&self.graph, &tool_key),
            llm_stats: None,
        };
        if !self.append_child(&parent_id, node, Some((run_id, tool_use_id))) {
            return PendingDelta::default();
        }
        let mut delta = PendingDelta::default();
        delta.mark_structure(Some(&parent_id), &id);
        delta
    }

    fn finish_node(
        &mut self,
        id: &str,
        status: NodeStatus,
        output_preview: Option<&str>,
        now: DateTime<Utc>,
        recursive: bool,
    ) -> PendingDelta {
        let Some(path) = self.index.node_paths.get(id).cloned() else {
            return PendingDelta::default();
        };
        let Some(node) = node_at_path_mut(&mut self.graph.root, &path) else {
            return PendingDelta::default();
        };
        let changed = {
            let before = (node.status, node.ended_at, node.output_preview.clone());
            if recursive {
                cascade_terminate(node, status, now);
            } else {
                node.status = status;
                node.ended_at = Some(now);
                for child in &mut node.children {
                    if matches!(child.status, NodeStatus::Running | NodeStatus::Pending) {
                        child.status = status;
                        child.ended_at = Some(now);
                    }
                }
            }
            if let Some(output_preview) = output_preview {
                node.output_preview = Some(output_preview.to_string());
            }
            before != (node.status, node.ended_at, node.output_preview.clone())
        };
        let summary_changed = if recursive {
            self.summary.sync_subtree(node, path.len() == 1)
        } else {
            let mut changed = self.summary.sync_node(node, path.len() == 1);
            for child in &node.children {
                changed |= self.summary.sync_node(child, false);
            }
            changed
        };
        let mut delta = PendingDelta::default();
        if changed || summary_changed {
            delta.mark(id);
        }
        delta
    }

    fn set_llm_stats(&mut self, id: &str, stats: LlmStats) -> PendingDelta {
        let changed = self.mutate_node(id, |node| {
            if node.llm_stats.as_ref() == Some(&stats) {
                false
            } else {
                node.llm_stats = Some(stats);
                true
            }
        });
        let mut delta = PendingDelta::default();
        if changed {
            delta.mark(id);
        }
        delta
    }

    fn apply_tool_results(
        &mut self,
        run_id: Option<&str>,
        message: &crate::message::Message,
        now: Option<DateTime<Utc>>,
    ) -> PendingDelta {
        let mut delta = PendingDelta::default();
        for part in &message.parts {
            let crate::message::MessagePart::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = part
            else {
                continue;
            };
            delta.merge(self.finish_tool(run_id, tool_use_id, !*is_error, content, now, true));
        }
        delta
    }

    fn finish_tool(
        &mut self,
        run_id: Option<&str>,
        tool_use_id: &str,
        ok: bool,
        preview: &str,
        now: Option<DateTime<Utc>>,
        set_kind_preview: bool,
    ) -> PendingDelta {
        let path = match run_id {
            Some(run_id) => self
                .index
                .tool_paths
                .get(&(run_id.to_string(), tool_use_id.to_string())),
            None => self.index.first_tool_paths.get(tool_use_id),
        }
        .cloned();
        let Some(path) = path else {
            return PendingDelta::default();
        };
        let Some(node) = node_at_path_mut(&mut self.graph.root, &path) else {
            return PendingDelta::default();
        };
        let content = if set_kind_preview {
            preview.chars().take(300).collect::<String>()
        } else {
            preview.to_string()
        };
        let status = if ok { NodeStatus::Ok } else { NodeStatus::Err };
        let ended_at = now.or(node.ended_at);
        let changed = node.status != status
            || node.ended_at != ended_at
            || node.output_preview.as_deref() != Some(content.as_str());
        node.status = status;
        node.ended_at = ended_at;
        node.output_preview = Some(content.clone());
        if set_kind_preview
            && let WorkflowNodeKind::ToolCall { result_preview, .. } = &mut node.kind
        {
            *result_preview = Some(content);
        }
        let node_id = node.id.clone();
        let summary_changed = self.summary.sync_node(node, path.len() == 1);
        let mut delta = PendingDelta::default();
        if changed || summary_changed {
            delta.mark(node_id);
        }
        delta
    }

    fn set_tool_approval(
        &mut self,
        run_id: &str,
        tool_use_id: &str,
        approval: ApprovalState,
    ) -> PendingDelta {
        let id = tool_node_id(run_id, tool_use_id);
        let changed = self.mutate_node(&id, |node| {
            if node.approval.as_ref() == Some(&approval) {
                false
            } else {
                node.approval = Some(approval);
                true
            }
        });
        let mut delta = PendingDelta::default();
        if changed {
            delta.mark(id);
        }
        delta
    }

    fn apply_permission_inner(
        &mut self,
        payload: &PermissionRequestAudit,
        state: WorkflowPermissionState,
    ) -> PendingDelta {
        let Some(request_id) = payload.request_id.clone() else {
            return PendingDelta::default();
        };
        let identity = WorkflowPermissionIdentity::Canonical { request_id };
        self.apply_permission_transition(identity, payload.clone(), state)
    }

    fn apply_permission_group_inner(
        &mut self,
        payload: &PermissionGroupAudit,
        resolved: bool,
    ) -> PendingDelta {
        self.apply_permission_group_update(payload, resolved)
    }

    fn apply_permission_transition(
        &mut self,
        identity: WorkflowPermissionIdentity,
        payload: PermissionRequestAudit,
        state: WorkflowPermissionState,
    ) -> PendingDelta {
        let update = self
            .permissions
            .apply_request(&mut self.graph, identity, payload, state);
        if !update.changed {
            return PendingDelta::default();
        }
        let mut delta = PendingDelta {
            projection_changed: true,
            layout_changed: update.group_progress_changed,
            ..PendingDelta::default()
        };
        for (run_id, tool_use_id) in update.winner_tools {
            let node_id = tool_node_id(&run_id, &tool_use_id);
            if !self.index.node_paths.contains_key(&node_id) {
                continue;
            }
            let approval = self
                .permissions
                .approval_for_tool(&self.graph, &(run_id, tool_use_id));
            self.mutate_node(&node_id, |node| {
                if node.approval == approval {
                    false
                } else {
                    node.approval = approval;
                    true
                }
            });
            delta.mark(node_id);
        }
        delta
    }

    fn apply_permission_group_update(
        &mut self,
        payload: &PermissionGroupAudit,
        resolved: bool,
    ) -> PendingDelta {
        if !self
            .permissions
            .apply_group(&mut self.graph, payload, resolved)
        {
            return PendingDelta::default();
        }
        PendingDelta {
            layout_changed: true,
            projection_changed: true,
            ..PendingDelta::default()
        }
    }

    fn append_root(&mut self, node: WorkflowNode, tool: Option<(&str, &str)>) {
        let path = vec![self.graph.root.len()];
        let id = node.id.clone();
        self.summary.insert_node(&node, &path, true);
        self.graph.root.push(node);
        self.index.node_paths.insert(id, path.clone());
        if let Some((run_id, tool_use_id)) = tool {
            self.index_tool(run_id, tool_use_id, path);
        }
    }

    fn append_child(
        &mut self,
        parent_id: &str,
        node: WorkflowNode,
        tool: Option<(&str, &str)>,
    ) -> bool {
        let Some(mut path) = self.index.node_paths.get(parent_id).cloned() else {
            return false;
        };
        let Some(parent) = node_at_path_mut(&mut self.graph.root, &path) else {
            return false;
        };
        path.push(parent.children.len());
        let id = node.id.clone();
        self.summary.remove_leaf(parent_id);
        self.summary.insert_node(&node, &path, false);
        parent.children.push(node);
        self.index.node_paths.insert(id, path.clone());
        if let Some((run_id, tool_use_id)) = tool {
            self.index_tool(run_id, tool_use_id, path);
        }
        true
    }

    fn index_tool(&mut self, run_id: &str, tool_use_id: &str, path: NodePath) {
        self.index.tool_keys_by_node.insert(
            tool_node_id(run_id, tool_use_id),
            (run_id.to_string(), tool_use_id.to_string()),
        );
        self.index
            .tool_paths
            .entry((run_id.to_string(), tool_use_id.to_string()))
            .and_modify(|current| {
                if path < *current {
                    *current = path.clone();
                }
            })
            .or_insert_with(|| path.clone());
        self.index
            .first_tool_paths
            .entry(tool_use_id.to_string())
            .and_modify(|current| {
                if path < *current {
                    *current = path.clone();
                }
            })
            .or_insert(path);
    }

    fn mutate_node(&mut self, id: &str, mutation: impl FnOnce(&mut WorkflowNode) -> bool) -> bool {
        let Some(path) = self.index.node_paths.get(id).cloned() else {
            return false;
        };
        let Some(node) = node_at_path_mut(&mut self.graph.root, &path) else {
            return false;
        };
        let changed = mutation(node);
        let summary_changed = self.summary.sync_node(node, path.len() == 1);
        changed || summary_changed
    }

    fn observe_edit(&mut self, path: &str, metrics: crate::activity::EditMetrics) -> PendingDelta {
        self.edits.observe_edit(path, metrics);
        PendingDelta {
            layout_changed: true,
            projection_changed: true,
            ..PendingDelta::default()
        }
    }

    fn rebuild_index(&mut self) {
        self.index = WorkflowIndex::default();
        let mut path = Vec::new();
        index_nodes(&self.graph.root, &mut path, None, &mut self.index);
        self.permissions = PermissionProjection::rebuild(&self.graph);
        self.summary = WorkflowSummary::rebuild(&self.graph);
    }

    fn commit(&mut self, pending: PendingDelta) -> ProjectionDelta {
        if pending.changed() {
            self.revision = self.revision.wrapping_add(1);
        }
        ProjectionDelta {
            revision: self.revision,
            dirty_nodes: pending.dirty_nodes,
            structural_changed: pending.structural_changed,
            layout_changed: pending.layout_changed,
        }
    }
}

fn index_nodes(
    nodes: &[WorkflowNode],
    path: &mut NodePath,
    inherited_run_id: Option<&str>,
    index: &mut WorkflowIndex,
) {
    for (child_index, node) in nodes.iter().enumerate() {
        path.push(child_index);
        index
            .node_paths
            .entry(node.id.clone())
            .or_insert_with(|| path.clone());
        let run_id = match &node.kind {
            WorkflowNodeKind::Flow { run_id, .. } | WorkflowNodeKind::Subflow { run_id, .. } => {
                Some(run_id.as_str())
            }
            _ => inherited_run_id,
        };
        if let WorkflowNodeKind::ToolCall { tool_use_id, .. } = &node.kind
            && let Some(run_id) = run_id
        {
            index
                .tool_keys_by_node
                .insert(node.id.clone(), (run_id.to_string(), tool_use_id.clone()));
            index
                .tool_paths
                .entry((run_id.to_string(), tool_use_id.clone()))
                .and_modify(|current| {
                    if path < current {
                        *current = path.clone();
                    }
                })
                .or_insert_with(|| path.clone());
            index
                .first_tool_paths
                .entry(tool_use_id.clone())
                .and_modify(|current| {
                    if path < current {
                        *current = path.clone();
                    }
                })
                .or_insert_with(|| path.clone());
        }
        index_nodes(&node.children, path, run_id, index);
        path.pop();
    }
}

fn node_at_path<'a>(nodes: &'a [WorkflowNode], path: &[usize]) -> Option<&'a WorkflowNode> {
    #[cfg(test)]
    count_indexed_lookup(path);
    let (first, tail) = path.split_first()?;
    let mut node = nodes.get(*first)?;
    for child in tail {
        node = node.children.get(*child)?;
    }
    Some(node)
}

fn node_at_path_mut<'a>(
    nodes: &'a mut [WorkflowNode],
    path: &[usize],
) -> Option<&'a mut WorkflowNode> {
    #[cfg(test)]
    count_indexed_lookup(path);
    let (first, tail) = path.split_first()?;
    let mut node = nodes.get_mut(*first)?;
    for child in tail {
        node = node.children.get_mut(*child)?;
    }
    Some(node)
}

fn cascade_terminate(node: &mut WorkflowNode, status: NodeStatus, now: DateTime<Utc>) {
    if matches!(node.status, NodeStatus::Running | NodeStatus::Pending) {
        node.status = status;
        node.ended_at = Some(now);
    }
    for child in &mut node.children {
        cascade_terminate(child, status, now);
    }
}

fn collect_flow_run_ids(node: &WorkflowNode, out: &mut Vec<String>) {
    match &node.kind {
        WorkflowNodeKind::Flow { run_id, .. } | WorkflowNodeKind::Subflow { run_id, .. } => {
            out.push(run_id.clone());
        }
        _ => {}
    }
    for child in &node.children {
        collect_flow_run_ids(child, out);
    }
}

fn scope_id(run_id: &str, node_id: &str) -> String {
    format!("{run_id}::{node_id}")
}

fn tool_node_id(run_id: &str, tool_use_id: &str) -> String {
    format!("tool:{run_id}:{tool_use_id}")
}

fn parse_branch_index(node_id: &str) -> Option<usize> {
    let start = node_id.rfind(".branch[")?;
    let rest = &node_id[start + ".branch[".len()..];
    let end = rest.find(']')?;
    rest[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::super::workflow_permission::{
        PermissionPerfCounters, perf_counters as permission_perf_counters,
        reset_perf_counters as reset_permission_perf_counters,
    };
    use super::*;
    use crate::event::FlowRunId;
    use crate::permission::{PermissionGroupId, PermissionRequestId};
    use crate::permission_audit::{
        PermissionAuditTarget, PermissionGroupAudit, PermissionGroupAuditOwner,
        PermissionPolicyReference, PermissionRequestAudit,
    };

    fn start_projection() -> WorkflowProjection {
        projection_for_run("root")
    }

    #[test]
    fn applied_edit_facts_share_event_and_stream_accounting_without_creating_nodes() {
        let turn = TurnId::now();
        let mut recorded = WorkflowProjection::new(turn.clone());
        let mut streamed = WorkflowProjection::new(turn);
        let metrics = crate::activity::EditMetrics {
            hunks: 1,
            insertions: 3,
            deletions: 2,
        };
        for (index, path) in ["a.rs", "a.rs", "b.rs"].into_iter().enumerate() {
            let event = Event::FileEditApplied {
                turn_id: None,
                flow_run_id: None,
                tool_use_id: None,
                tool_name: "fs.edit".into(),
                path: path.into(),
                metrics,
            };
            let frame = StreamFrame::FileEditApplied {
                turn_id: None,
                run_id: None,
                tool_use_id: None,
                tool_name: "fs.edit".into(),
                path: path.into(),
                metrics,
            };
            let delta = recorded.apply_recorded_event(&event, Utc::now());
            assert!(delta.changed() && delta.layout_changed);
            assert!(!delta.structural_changed);
            assert_eq!(delta.revision, index as u64 + 1);
            streamed.apply_stream_frame(&frame);
            assert_eq!(recorded, streamed);
        }
        let totals = recorded.applied_edits();
        assert_eq!(
            (
                totals.files,
                totals.applied_edits,
                totals.insertions,
                totals.deletions
            ),
            (2, 3, 9, 6)
        );
        assert_eq!(totals.attempted_calls, 0);
        assert!(recorded.root.is_empty());
        assert_eq!(recorded.clone().applied_edits(), totals);
    }

    fn projection_for_run(run_id: &str) -> WorkflowProjection {
        let mut projection = WorkflowProjection::new(TurnId::now());
        projection.apply_stream_frame(&StreamFrame::FlowStart {
            run_id: run_id.into(),
            flow_name: "root".into(),
            parent_run_id: None,
            parent_node_id: None,
        });
        projection.apply_stream_frame(&StreamFrame::FlowNodeStart {
            run_id: run_id.into(),
            node_id: "dispatch".into(),
            kind: crate::nodegraph::NodeKind::ToolCall {
                path: "dispatch_all".into(),
            },
            label: "dispatch".into(),
            parent_node_id: None,
        });
        projection
    }

    fn permission_payload(
        request_id: PermissionRequestId,
        run_id: &FlowRunId,
        tool_use_id: impl Into<String>,
        at: DateTime<Utc>,
    ) -> PermissionRequestAudit {
        PermissionRequestAudit {
            request_id: Some(request_id),
            revision: 1,
            session_id: "session".into(),
            requesting_run_id: run_id.clone(),
            parent_run_id: None,
            root_run_id: run_id.clone(),
            tool_use_id: tool_use_id.into(),
            tool: "fs.read".into(),
            call_intent: None,
            tier: crate::tool::Tier::Two,
            execution_boundary: None,
            provenance: Default::default(),
            target: PermissionAuditTarget::User,
            group_ids: Vec::new(),
            policy: PermissionPolicyReference {
                snapshot_id: "snapshot".into(),
                rule_id: "rule".into(),
            },
            escalation_path: Vec::new(),
            decision_id: None,
            user_approval: None,
            actor: None,
            scope: None,
            reason: None,
            at,
        }
    }

    fn add_tool(projection: &mut WorkflowProjection, run_id: &str, tool_use_id: &str) {
        projection.apply_stream_frame(&StreamFrame::ToolNode {
            run_id: run_id.into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: tool_use_id.into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        });
    }

    fn permission_group(
        group_id: PermissionGroupId,
        owner: &FlowRunId,
        request_ids: Vec<PermissionRequestId>,
        at: DateTime<Utc>,
    ) -> PermissionGroupAudit {
        PermissionGroupAudit {
            group_id,
            owner: PermissionGroupAuditOwner::Flow {
                run_id: owner.clone(),
            },
            label: "batch".into(),
            request_ids,
            revision: 1,
            at,
        }
    }

    #[test]
    fn instance_permission_updates_keep_turn_ownership_and_early_groups() {
        use crate::flow_store::{
            FlowInstanceId, FlowRef,
            completion::{Completion, InvocationResult, StoredValue},
            trace::{ExecutionEvent, ExecutionScope},
        };
        use crate::projection::{
            flow::{FlowRecord, FlowRecordId, FlowTranscriptEntry},
            flow_workflow::FlowWorkflows,
        };
        let flow = FlowRef {
            session_id: uuid::Uuid::new_v4().into(),
            instance_id: FlowInstanceId::now(),
        };
        let first = atman_rt::TurnLease {
            flow: flow.clone(),
            turn: TurnId::now(),
            run: FlowRunId::now(),
            epoch: 1,
        };
        let second = atman_rt::TurnLease {
            flow: flow.clone(),
            turn: TurnId::now(),
            run: FlowRunId::now(),
            epoch: 2,
        };
        let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let group_id = PermissionGroupId::now();
        let mut one = permission_payload(PermissionRequestId::now(), &first.run, "one", at);
        let mut two = permission_payload(PermissionRequestId::now(), &second.run, "two", at);
        one.group_ids.push(group_id.clone());
        two.group_ids.push(group_id.clone());
        let mut group = permission_group(
            group_id.clone(),
            &first.run,
            vec![
                one.request_id.clone().unwrap(),
                two.request_id.clone().unwrap(),
            ],
            at,
        );
        group.owner = PermissionGroupAuditOwner::User {
            session_id: flow.session_id.to_string(),
        };
        let mut projection = FlowWorkflows::default();
        let mut sequence = 0;
        let mut event = |projection: &mut FlowWorkflows, scope, event| {
            sequence += 1;
            projection.observe(&FlowTranscriptEntry {
                id: FlowRecordId {
                    commit: sequence,
                    fact: 0,
                    item: 0,
                },
                record: FlowRecord::Execution(Box::new(ExecutionEvent {
                    scope,
                    sequence,
                    timestamp: at,
                    event,
                })),
            });
            projection.finish_batch();
        };
        event(
            &mut projection,
            ExecutionScope::Instance(flow.clone()),
            Event::PermissionGroupCreated {
                payload: group.clone(),
            },
        );
        for (lease, payload) in [(&first, &one), (&second, &two)] {
            event(
                &mut projection,
                ExecutionScope::Invocation(lease.clone()),
                Event::FlowStart {
                    run_id: lease.run.clone(),
                    flow_name: "worker".into(),
                    parent_run_id: None,
                    parent_node_id: None,
                    spawned: false,
                },
            );
            event(
                &mut projection,
                ExecutionScope::Instance(flow.clone()),
                Event::PermissionRequestCreated {
                    payload: payload.clone(),
                },
            );
        }
        for turn in projection.turns() {
            assert!(turn.workflow().permission_groups.contains_key(&group_id));
            assert_eq!(turn.workflow().permission_requests.len(), 1);
        }
        projection.observe(&FlowTranscriptEntry {
            id: FlowRecordId {
                commit: 99,
                fact: 0,
                item: 0,
            },
            record: FlowRecord::Completion(Box::new(Completion {
                lease: first.clone(),
                finished_at: at,
                outcome: atman_rt::TurnOutcome::Completed,
                result: InvocationResult::Returned(StoredValue::Unit),
            })),
        });
        projection.finish_batch();
        one.revision += 1;
        event(
            &mut projection,
            ExecutionScope::Instance(flow.clone()),
            Event::PermissionRequestApproved {
                payload: one.clone(),
            },
        );
        assert_eq!(
            projection
                .turns()
                .next()
                .unwrap()
                .workflow()
                .permission_requests
                .values()
                .next()
                .unwrap()
                .state,
            WorkflowPermissionState::Approved
        );
        assert_eq!(
            projection
                .turns()
                .next_back()
                .unwrap()
                .workflow()
                .permission_requests
                .values()
                .next()
                .unwrap()
                .state,
            WorkflowPermissionState::Pending
        );
        assert_eq!(
            projection.turns().next().unwrap().workflow().root[0].status,
            NodeStatus::Ok
        );
        assert_eq!(
            projection.turns().next_back().unwrap().workflow().root[0].status,
            NodeStatus::Running
        );
        event(
            &mut projection,
            ExecutionScope::Instance(flow.clone()),
            Event::PermissionGroupResolved { payload: group },
        );
        assert!(projection.turns().all(|turn| {
            turn.workflow()
                .resolved_permission_groups
                .contains(&group_id)
        }));
        let reused = atman_rt::TurnLease {
            turn: TurnId::now(),
            epoch: 3,
            ..first.clone()
        };
        event(
            &mut projection,
            ExecutionScope::Invocation(reused.clone()),
            Event::FlowStart {
                run_id: reused.run.clone(),
                flow_name: "worker".into(),
                parent_run_id: None,
                parent_node_id: None,
                spawned: false,
            },
        );
        one.revision += 1;
        event(
            &mut projection,
            ExecutionScope::Instance(flow.clone()),
            Event::PermissionRequestDenied { payload: one },
        );
        event(
            &mut projection,
            ExecutionScope::Instance(flow),
            Event::PermissionRequestCreated {
                payload: permission_payload(PermissionRequestId::now(), &reused.run, "unknown", at),
            },
        );
        assert_eq!(
            projection
                .turns()
                .next()
                .unwrap()
                .workflow()
                .permission_requests
                .values()
                .next()
                .unwrap()
                .state,
            WorkflowPermissionState::Denied
        );
        assert!(
            projection
                .turns()
                .next_back()
                .unwrap()
                .workflow()
                .permission_requests
                .is_empty()
        );
    }

    fn without_timestamps(mut graph: WorkflowGraph) -> WorkflowGraph {
        fn clear(nodes: &mut [WorkflowNode]) {
            for node in nodes {
                node.started_at = None;
                node.ended_at = None;
                clear(&mut node.children);
            }
        }
        clear(&mut graph.root);
        graph
    }

    #[test]
    fn indexed_tool_updates_are_depth_bounded_after_large_append() {
        let mut projection = start_projection();
        for idx in 0..10_000 {
            let delta = projection.apply_stream_frame(&StreamFrame::ToolNode {
                run_id: "root".into(),
                parent_node_id: "dispatch".into(),
                tool_use_id: format!("tool-{idx}"),
                tool: "fs.read".into(),
                args_preview: "{}".into(),
                call_intent: None,
            });
            assert!(delta.structural_changed);
        }
        assert_eq!(projection.index.node_paths.len(), 10_002);
        assert_eq!(projection.index.node_paths["tool:root:tool-9999"].len(), 3);

        reset_perf_counters();
        let delta = projection.apply_stream_frame(&StreamFrame::ToolUseDone {
            tool: "fs.read".into(),
            id: "tool-9999".into(),
            ok: true,
            preview: "done".into(),
        });
        assert_eq!(
            perf_counters(),
            PerfCounters {
                indexed_lookups: 1,
                path_steps: 3,
            }
        );
        assert_eq!(delta.dirty_nodes, ["tool:root:tool-9999"]);
        assert_eq!(
            projection.find_node("tool:root:tool-9999").unwrap().status,
            NodeStatus::Ok
        );
    }

    #[test]
    fn duplicate_structural_frames_preserve_revision_and_paths() {
        let mut projection = start_projection();
        let frame = StreamFrame::ToolNode {
            run_id: "root".into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: "same".into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        };
        let first = projection.apply_stream_frame(&frame);
        let revision = first.revision;
        let duplicate = projection.apply_stream_frame(&frame);
        assert!(!duplicate.changed());
        assert_eq!(duplicate.revision, revision);
        assert_eq!(
            projection
                .find_node("root::dispatch")
                .unwrap()
                .children
                .len(),
            1
        );
    }

    #[test]
    fn append_only_mutations_preserve_existing_paths() {
        let mut projection = start_projection();
        projection.apply_stream_frame(&StreamFrame::ToolNode {
            run_id: "root".into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: "first".into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        });
        let path = projection.index.node_paths["tool:root:first"].clone();

        projection.apply_stream_frame(&StreamFrame::ToolNode {
            run_id: "root".into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: "second".into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        });

        assert_eq!(projection.index.node_paths["tool:root:first"], path);
        assert_eq!(
            projection.find_node("tool:root:first").unwrap().label,
            "fs.read"
        );
    }

    #[test]
    fn batch_commits_one_revision_and_reports_all_dirty_nodes() {
        let run_id = crate::event::FlowRunId::now();
        let events = vec![
            Event::FlowStart {
                run_id: run_id.clone(),
                flow_name: "root".into(),
                parent_run_id: None,
                parent_node_id: None,
                spawned: false,
            },
            Event::FlowNodeStart {
                run_id: run_id.clone(),
                node_id: "dispatch".into(),
                kind: crate::nodegraph::NodeKind::ToolCall {
                    path: "dispatch_all".into(),
                },
                label: "dispatch".into(),
                parent_node_id: None,
            },
        ];
        let mut projection = WorkflowProjection::new(TurnId::now());
        let delta = projection.apply_batch(&events);
        assert_eq!(delta.revision, 1);
        assert!(delta.structural_changed);
        assert_eq!(delta.dirty_nodes.len(), 2);
        assert!(
            projection
                .find_node(&scope_id(&run_id.0.to_string(), "dispatch"))
                .is_some()
        );
    }

    #[test]
    fn serialization_preserves_graph_shape_and_rebuilds_indices() {
        let mut projection = start_projection();
        projection.apply_stream_frame(&StreamFrame::ToolNode {
            run_id: "root".into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: "tool".into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        });
        let graph_json = serde_json::to_value(projection.graph()).unwrap();
        let projection_json = serde_json::to_value(&projection).unwrap();
        assert_eq!(projection_json, graph_json);

        let mut restored: WorkflowProjection = serde_json::from_value(projection_json).unwrap();
        assert!(restored.find_node("tool:root:tool").is_some());
        let delta = restored.apply_stream_frame(&StreamFrame::ToolUseDone {
            tool: "fs.read".into(),
            id: "tool".into(),
            ok: true,
            preview: "done".into(),
        });
        assert!(delta.changed());
        assert_eq!(
            restored.find_node("tool:root:tool").unwrap().status,
            NodeStatus::Ok
        );
    }

    #[test]
    fn indexed_stream_application_matches_recursive_graph_semantics() {
        let run_id = crate::event::FlowRunId::now().0.to_string();
        let now = Utc::now();
        let tool_result = crate::message::Message {
            role: crate::message::MessageRole::Tool,
            parts: vec![crate::message::MessagePart::ToolResult {
                tool_use_id: "tool".into(),
                content: "contents".into(),
                is_error: false,
            }],
            turn_id: TurnId::now(),
            origin: crate::message::MessageOrigin::User,
        };
        let frames = vec![
            StreamFrame::FlowStart {
                run_id: run_id.clone(),
                flow_name: "root".into(),
                parent_run_id: None,
                parent_node_id: None,
            },
            StreamFrame::FlowNodeStart {
                run_id: run_id.clone(),
                node_id: "dispatch".into(),
                kind: crate::nodegraph::NodeKind::ToolCall {
                    path: "dispatch_all".into(),
                },
                label: "dispatch".into(),
                parent_node_id: None,
            },
            StreamFrame::ToolNode {
                run_id: run_id.clone(),
                parent_node_id: "dispatch".into(),
                tool_use_id: "tool".into(),
                tool: "fs.read".into(),
                args_preview: "{}".into(),
                call_intent: None,
            },
            StreamFrame::ToolPendingApproval {
                run_id: run_id.clone(),
                tool_use_id: "tool".into(),
                tool_name: "fs.read".into(),
                args_preview: "{}".into(),
                level: "two".into(),
                preview: Some("read a file".into()),
            },
            StreamFrame::ToolResultMsg {
                flow_run_id: Some(run_id.clone()),
                message: tool_result,
            },
            StreamFrame::FlowNodeEnd {
                run_id: run_id.clone(),
                node_id: "dispatch".into(),
                status: FlowNodeStatus::Ok,
                output_preview: Some("done".into()),
                parent_node_id: None,
            },
            StreamFrame::FlowDone {
                run_id: run_id.clone(),
                flow_name: "root".into(),
                ok: true,
                cancelled: false,
                suicide: false,
            },
        ];
        let mut recursive = WorkflowGraph::new(TurnId::now());
        let mut indexed = WorkflowProjection::new(recursive.turn_id.clone());

        for frame in frames {
            recursive.apply_stream_frame_at(&frame, Some(now));
            indexed.apply_stream_frame_at(&frame, Some(now));
            assert_eq!(
                without_timestamps(recursive.clone()),
                without_timestamps(indexed.graph().clone())
            );
        }
    }

    #[test]
    fn scoped_tool_result_never_falls_back_to_a_different_run() {
        let mut projection = start_projection();
        projection.apply_stream_frame(&StreamFrame::ToolNode {
            run_id: "root".into(),
            parent_node_id: "dispatch".into(),
            tool_use_id: "shared".into(),
            tool: "fs.read".into(),
            args_preview: "{}".into(),
            call_intent: None,
        });
        let message = crate::message::Message {
            role: crate::message::MessageRole::Tool,
            parts: vec![crate::message::MessagePart::ToolResult {
                tool_use_id: "shared".into(),
                content: "wrong run".into(),
                is_error: false,
            }],
            turn_id: TurnId::now(),
            origin: crate::message::MessageOrigin::User,
        };

        let delta = projection.apply_stream_frame(&StreamFrame::ToolResultMsg {
            flow_run_id: Some("other".into()),
            message,
        });

        assert!(!delta.changed());
        assert_eq!(
            projection.find_node("tool:root:shared").unwrap().status,
            NodeStatus::Running
        );
    }

    #[test]
    fn unscoped_tool_completion_preserves_depth_first_selection() {
        let mut graph = WorkflowGraph::new(TurnId::now());
        for run_id in ["first", "second"] {
            let mut flow = WorkflowNode {
                id: run_id.into(),
                kind: WorkflowNodeKind::Flow {
                    run_id: run_id.into(),
                    flow_name: run_id.into(),
                },
                label: run_id.into(),
                status: NodeStatus::Running,
                started_at: None,
                ended_at: None,
                output_preview: None,
                children: Vec::new(),
                parallelism: Parallelism::Serial,
                approval: None,
                llm_stats: None,
            };
            flow.children.push(WorkflowNode {
                id: tool_node_id(run_id, "shared"),
                kind: WorkflowNodeKind::ToolCall {
                    tool_use_id: "shared".into(),
                    tool: "fs.read".into(),
                    args_preview: "{}".into(),
                    call_intent: None,
                    result_preview: None,
                },
                label: "fs.read".into(),
                status: NodeStatus::Running,
                started_at: None,
                ended_at: None,
                output_preview: None,
                children: Vec::new(),
                parallelism: Parallelism::Serial,
                approval: None,
                llm_stats: None,
            });
            graph.root.push(flow);
        }
        let mut projection = WorkflowProjection::from(graph);

        projection.apply_stream_frame(&StreamFrame::ToolUseDone {
            tool: "fs.read".into(),
            id: "shared".into(),
            ok: true,
            preview: "done".into(),
        });

        assert_eq!(
            projection.find_node("tool:first:shared").unwrap().status,
            NodeStatus::Ok
        );
        assert_eq!(
            projection.find_node("tool:second:shared").unwrap().status,
            NodeStatus::Running
        );
    }

    #[test]
    fn indexed_permission_transition_is_bounded_after_large_rebuild() {
        const ENTRIES: usize = 10_000;
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let at = Utc::now();
        let mut projection = projection_for_run(&run_id_text);
        for idx in 0..ENTRIES {
            add_tool(&mut projection, &run_id_text, &format!("tool-{idx}"));
        }
        let mut graph = projection.into_graph();
        let mut final_request = None;
        for idx in 0..ENTRIES {
            let request_id = PermissionRequestId::now();
            let identity = WorkflowPermissionIdentity::Canonical {
                request_id: request_id.clone(),
            };
            let payload = permission_payload(request_id, &run_id, format!("tool-{idx}"), at);
            graph.permission_requests.insert(
                identity.clone(),
                WorkflowPermissionRequest {
                    payload: payload.clone(),
                    state: WorkflowPermissionState::Pending,
                },
            );
            if idx + 1 == ENTRIES {
                final_request = Some((identity, payload));
            }
        }
        let mut projection = WorkflowProjection::from(graph);
        assert_eq!(projection.permissions.pending_tool_count(), ENTRIES);
        let (identity, mut payload) = final_request.unwrap();
        payload.reason = Some("approved".into());
        payload.at += chrono::Duration::seconds(1);

        reset_perf_counters();
        reset_permission_perf_counters();
        let delta = projection.apply_permission_request_with_identity(
            identity,
            &payload,
            WorkflowPermissionState::Approved,
        );
        let workflow_counters = perf_counters();
        let permission_counters = permission_perf_counters();

        assert_eq!(
            workflow_counters,
            PerfCounters {
                indexed_lookups: 1,
                path_steps: 3,
            }
        );
        assert_eq!(
            permission_counters,
            PermissionPerfCounters {
                winner_selections: 1,
                group_member_visits: 0,
            }
        );
        assert_eq!(delta.dirty_nodes, [format!("tool:{run_id_text}:tool-9999")]);
        assert_eq!(projection.permissions.pending_tool_count(), ENTRIES - 1);
    }

    #[test]
    fn permission_before_tool_attaches_without_refreshing_other_nodes() {
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let request_id = PermissionRequestId::now();
        let payload = permission_payload(request_id, &run_id, "late-tool", Utc::now());
        let mut projection = projection_for_run(&run_id_text);

        projection.apply_permission_request(&payload, WorkflowPermissionState::Pending);
        reset_perf_counters();
        add_tool(&mut projection, &run_id_text, "late-tool");

        assert_eq!(
            perf_counters(),
            PerfCounters {
                indexed_lookups: 1,
                path_steps: 2,
            }
        );
        let node_id = format!("tool:{run_id_text}:late-tool");
        assert!(matches!(
            projection.find_node(&node_id).unwrap().approval,
            Some(ApprovalState::Pending { .. })
        ));
        assert_eq!(
            projection
                .permission_request_for_node(&node_id)
                .unwrap()
                .payload
                .tool_use_id,
            "late-tool"
        );
    }

    #[test]
    fn indexed_permission_winner_matches_recursive_canonical_and_legacy_semantics() {
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let at = Utc::now();
        let canonical_id = PermissionRequestId::now();
        let legacy_request_id = PermissionRequestId::now();
        let canonical_identity = WorkflowPermissionIdentity::Canonical {
            request_id: canonical_id.clone(),
        };
        let legacy_identity = WorkflowPermissionIdentity::Legacy {
            seq: 7,
            run_id: run_id_text.clone(),
            tool_use_id: "shared".into(),
        };
        let mut canonical = permission_payload(canonical_id, &run_id, "shared", at);
        canonical.reason = Some("canonical".into());
        let mut legacy = permission_payload(legacy_request_id, &run_id, "shared", at);
        legacy.reason = Some("legacy".into());
        let mut indexed = projection_for_run(&run_id_text);
        add_tool(&mut indexed, &run_id_text, "shared");
        let mut recursive = indexed.graph().clone();

        for (identity, payload, state) in [
            (
                canonical_identity.clone(),
                canonical.clone(),
                WorkflowPermissionState::Denied,
            ),
            (
                legacy_identity.clone(),
                legacy.clone(),
                WorkflowPermissionState::Denied,
            ),
        ] {
            recursive.apply_permission_request_with_identity(identity.clone(), &payload, state);
            indexed.apply_permission_request_with_identity(identity, &payload, state);
        }
        assert_eq!(indexed.graph(), &recursive);
        let node_id = format!("tool:{run_id_text}:shared");
        assert_eq!(
            indexed
                .permission_request_for_node(&node_id)
                .unwrap()
                .payload
                .reason
                .as_deref(),
            Some("canonical")
        );

        legacy.at -= chrono::Duration::seconds(1);
        recursive.apply_permission_request_with_identity(
            legacy_identity.clone(),
            &legacy,
            WorkflowPermissionState::Pending,
        );
        indexed.apply_permission_request_with_identity(
            legacy_identity.clone(),
            &legacy,
            WorkflowPermissionState::Pending,
        );
        canonical.at += chrono::Duration::seconds(10);
        recursive.apply_permission_request_with_identity(
            canonical_identity.clone(),
            &canonical,
            WorkflowPermissionState::Approved,
        );
        indexed.apply_permission_request_with_identity(
            canonical_identity,
            &canonical,
            WorkflowPermissionState::Approved,
        );
        assert_eq!(indexed.graph(), &recursive);
        assert!(matches!(
            indexed.find_node(&node_id).unwrap().approval,
            Some(ApprovalState::Pending { .. })
        ));

        recursive.apply_permission_request_with_identity(
            legacy_identity.clone(),
            &legacy,
            WorkflowPermissionState::Denied,
        );
        indexed.apply_permission_request_with_identity(
            legacy_identity,
            &legacy,
            WorkflowPermissionState::Denied,
        );
        assert_eq!(indexed.graph(), &recursive);
        assert_eq!(
            indexed.find_node(&node_id).unwrap().approval,
            Some(ApprovalState::Approved)
        );
    }

    #[test]
    fn repeated_tool_use_ids_remain_scoped_by_run() {
        let run_a = FlowRunId::now();
        let run_b = FlowRunId::now();
        let run_a_text = run_a.0.to_string();
        let run_b_text = run_b.0.to_string();
        let mut projection = projection_for_run(&run_a_text);
        projection.apply_stream_frame(&StreamFrame::FlowStart {
            run_id: run_b_text.clone(),
            flow_name: "second".into(),
            parent_run_id: None,
            parent_node_id: None,
        });
        projection.apply_stream_frame(&StreamFrame::FlowNodeStart {
            run_id: run_b_text.clone(),
            node_id: "dispatch".into(),
            kind: crate::nodegraph::NodeKind::ToolCall {
                path: "dispatch_all".into(),
            },
            label: "dispatch".into(),
            parent_node_id: None,
        });
        add_tool(&mut projection, &run_a_text, "shared");
        add_tool(&mut projection, &run_b_text, "shared");
        let payload_a =
            permission_payload(PermissionRequestId::now(), &run_a, "shared", Utc::now());
        let payload_b =
            permission_payload(PermissionRequestId::now(), &run_b, "shared", Utc::now());

        projection.apply_permission_request(&payload_a, WorkflowPermissionState::Pending);
        projection.apply_permission_request(&payload_b, WorkflowPermissionState::Approved);

        assert!(matches!(
            projection
                .find_node(&format!("tool:{run_a_text}:shared"))
                .unwrap()
                .approval,
            Some(ApprovalState::Pending { .. })
        ));
        assert_eq!(
            projection
                .find_node(&format!("tool:{run_b_text}:shared"))
                .unwrap()
                .approval,
            Some(ApprovalState::Approved)
        );
    }

    #[test]
    fn policy_resolved_creation_never_projects_a_pending_approval() {
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let request_id = PermissionRequestId::now();
        let mut payload = permission_payload(request_id, &run_id, "tool", Utc::now());
        payload.decision_id = Some("policy-decision".into());
        let node_id = format!("tool:{run_id_text}:tool");

        let mut live = projection_for_run(&run_id_text);
        add_tool(&mut live, &run_id_text, "tool");
        live.apply_stream_frame(&StreamFrame::PermissionRequestCreated {
            run_id: run_id_text.clone(),
            payload: payload.clone(),
        });
        assert_eq!(live.find_node(&node_id).unwrap().approval, None);
        live.apply_stream_frame(&StreamFrame::PermissionRequestApproved {
            run_id: run_id_text.clone(),
            payload: payload.clone(),
        });
        assert_eq!(
            live.find_node(&node_id).unwrap().approval,
            Some(ApprovalState::Approved)
        );

        let mut replay = projection_for_run(&run_id_text);
        add_tool(&mut replay, &run_id_text, "tool");
        replay.apply_event(&Event::PermissionRequestCreated {
            payload: payload.clone(),
        });
        assert_eq!(replay.find_node(&node_id).unwrap().approval, None);
        replay.apply_event(&Event::PermissionRequestApproved { payload });
        assert_eq!(
            replay.find_node(&node_id).unwrap().approval,
            Some(ApprovalState::Approved)
        );
    }

    #[test]
    fn group_progress_updates_incrementally_and_rebuilds_from_graph_dto() {
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let at = Utc::now();
        let group_id = PermissionGroupId(uuid::Uuid::now_v7());
        let request_a_id = PermissionRequestId::now();
        let request_b_id = PermissionRequestId::now();
        let mut request_a = permission_payload(request_a_id.clone(), &run_id, "a", at);
        let mut request_b = permission_payload(request_b_id.clone(), &run_id, "b", at);
        request_a.group_ids.push(group_id.clone());
        request_b.group_ids.push(group_id.clone());
        let group = permission_group(
            group_id.clone(),
            &run_id,
            vec![request_a_id.clone(), request_a_id, request_b_id],
            at,
        );
        let mut projection = projection_for_run(&run_id_text);
        add_tool(&mut projection, &run_id_text, "a");
        add_tool(&mut projection, &run_id_text, "b");
        projection.apply_permission_request(&request_a, WorkflowPermissionState::Pending);
        projection.apply_permission_request(&request_b, WorkflowPermissionState::Pending);
        projection.apply_permission_group(&group, false);
        assert_eq!(
            projection.permission_group_progress(&group_id),
            Some((0, 3))
        );

        request_a.at += chrono::Duration::seconds(1);
        reset_permission_perf_counters();
        projection.apply_permission_request(&request_a, WorkflowPermissionState::Approved);
        assert_eq!(
            projection.permission_group_progress(&group_id),
            Some((2, 3))
        );
        assert_eq!(
            permission_perf_counters(),
            PermissionPerfCounters {
                winner_selections: 1,
                group_member_visits: 0,
            }
        );

        let restored = WorkflowProjection::from(projection.into_graph());
        assert_eq!(restored.permission_group_progress(&group_id), Some((2, 3)));
        assert_eq!(restored.descendant_pending_permissions(&run_id_text), 1);
    }

    #[test]
    fn interrupt_updates_canonical_and_legacy_pending_indices_then_becomes_noop() {
        let run_id = FlowRunId::now();
        let run_id_text = run_id.0.to_string();
        let canonical_id = PermissionRequestId::now();
        let canonical = permission_payload(canonical_id.clone(), &run_id, "canonical", Utc::now());
        let legacy = permission_payload(PermissionRequestId::now(), &run_id, "legacy", Utc::now());
        let mut projection = projection_for_run(&run_id_text);
        add_tool(&mut projection, &run_id_text, "canonical");
        add_tool(&mut projection, &run_id_text, "legacy");
        projection.apply_permission_request_with_identity(
            WorkflowPermissionIdentity::Canonical {
                request_id: canonical_id,
            },
            &canonical,
            WorkflowPermissionState::Pending,
        );
        projection.apply_permission_request_with_identity(
            WorkflowPermissionIdentity::Legacy {
                seq: 11,
                run_id: run_id_text.clone(),
                tool_use_id: "legacy".into(),
            },
            &legacy,
            WorkflowPermissionState::Pending,
        );
        assert_eq!(projection.descendant_pending_permissions(&run_id_text), 2);
        assert_eq!(projection.permissions.pending_tool_count(), 2);

        let interrupted = projection.interrupt_pending_permissions();
        assert!(interrupted.changed());
        assert_eq!(interrupted.dirty_nodes.len(), 2);
        assert_eq!(projection.descendant_pending_permissions(&run_id_text), 0);
        assert_eq!(projection.permissions.pending_tool_count(), 0);
        assert!(
            projection
                .graph
                .permission_requests
                .values()
                .all(|request| {
                    request.state == WorkflowPermissionState::Interrupted
                        && request.payload.reason.as_deref()
                            == Some("interrupted at end of persisted history")
                })
        );

        let revision = projection.revision();
        let noop = projection.interrupt_pending_permissions();
        assert!(!noop.changed());
        assert_eq!(noop.revision, revision);
        assert_eq!(projection.revision(), revision);
    }

    #[test]
    fn summary_tracks_incremental_structure_status_time_and_llm_usage() {
        let now = Utc::now();
        let mut projection = WorkflowProjection::new(TurnId::now());
        projection.apply_stream_frame_at(
            &StreamFrame::FlowStart {
                run_id: "root".into(),
                flow_name: "root".into(),
                parent_run_id: None,
                parent_node_id: None,
            },
            Some(now),
        );
        projection.apply_stream_frame_at(
            &StreamFrame::FlowNodeStart {
                run_id: "root".into(),
                node_id: "dispatch".into(),
                kind: crate::nodegraph::NodeKind::ToolCall {
                    path: "dispatch_all".into(),
                },
                label: "dispatch".into(),
                parent_node_id: None,
            },
            Some(now + chrono::Duration::seconds(1)),
        );
        assert_eq!(projection.summary().counts().nodes, 2);
        assert_eq!(projection.summary().collapsed_leaf_paths(8), [vec![0, 0]]);

        for (tool_use_id, tool) in [
            ("read", "fs.read"),
            ("agent", "flow.spawn"),
            ("edit", "fs.write"),
        ] {
            projection.apply_stream_frame_at(
                &StreamFrame::ToolNode {
                    run_id: "root".into(),
                    parent_node_id: "dispatch".into(),
                    tool_use_id: tool_use_id.into(),
                    tool: tool.into(),
                    args_preview: "{}".into(),
                    call_intent: None,
                },
                Some(now + chrono::Duration::seconds(2)),
            );
        }
        assert_eq!(
            projection.summary().counts(),
            WorkflowCounts {
                nodes: 5,
                agents: 1,
                tools: 3,
                edits: 1,
            }
        );
        assert_eq!(
            projection.summary().status(),
            WorkflowAggregateStatus::Running
        );
        assert!(
            projection
                .summary()
                .collapsed_leaf_paths(8)
                .iter()
                .all(|path| path.len() == 3)
        );

        projection.apply_stream_frame_at(
            &StreamFrame::LlmCallStats {
                model: "reasoning-model".into(),
                provider: "openai-compatible".into(),
                context_call_purpose: crate::context_plan::ContextCallPurpose::General,
                context_call_scope: crate::context_plan::ContextCallScope::Root,
                input_tokens: 100,
                output_tokens: 20,
                cache_read: 300,
                cache_write: 40,
                ttft_ms: 50,
                tokens_per_second: 60.0,
                wallclock_ms: 70,
                run_id: Some("root".into()),
                node_id: Some("dispatch".into()),
            },
            Some(now + chrono::Duration::seconds(3)),
        );
        let aggregate = projection
            .summary()
            .llm_routes()
            .values()
            .next()
            .expect("LLM route summary");
        assert_eq!(aggregate.calls, 1);
        assert_eq!(aggregate.total_in, 440);
        assert_eq!(aggregate.total_out, 20);

        projection.apply_stream_frame_at(
            &StreamFrame::FlowDone {
                run_id: "root".into(),
                flow_name: "root".into(),
                ok: true,
                cancelled: false,
                suicide: false,
            },
            Some(now + chrono::Duration::seconds(5)),
        );
        assert_eq!(projection.summary().status(), WorkflowAggregateStatus::Ok);
        assert_eq!(projection.summary().started_at(), Some(now));
        assert_eq!(
            projection.summary().ended_at(),
            Some(now + chrono::Duration::seconds(5))
        );
        assert_eq!(
            projection
                .summary()
                .elapsed_secs(now + chrono::Duration::seconds(100)),
            5
        );

        let restored = WorkflowProjection::from(projection.graph().clone());
        assert_eq!(restored.summary().counts(), projection.summary().counts());
        assert_eq!(restored.summary().status(), projection.summary().status());
        assert_eq!(
            restored.summary().collapsed_leaf_paths(8),
            projection.summary().collapsed_leaf_paths(8)
        );
        assert_eq!(
            restored.summary().llm_routes(),
            projection.summary().llm_routes()
        );
    }
}

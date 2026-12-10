//! Typed conversation and draft observations from an authenticated host.

use std::{io, sync::Arc};

use atman_proto::{
    composer::{ComposerReasoning, FlowComposerResponse},
    conversation::{
        ConversationBody, ConversationPage, ConversationRole, ConversationUsageLocator,
    },
    history::HistoryHead as WireHistoryHead,
    live::FlowDraftSnapshot,
    overview::{
        FlowGoalEdit, FlowOverviewResponse, OverviewPlanning, OverviewTodoStatus,
        WorkbenchGoalAction,
    },
};
use atman_runtime::{
    flow_store::branches::HistoryHead,
    memory::{
        MemoryId,
        plan::{Plan, PlanStep},
        todo::{Todo, TodoStatus},
    },
    projection::workflow::WorkflowProjection,
    provider::ReasoningSelection,
};
use tokio::sync::watch;

use super::FlowViewContent;
use crate::control::ViewAddress;

#[derive(Clone)]
pub struct RemoteConversation {
    pub page: ConversationPage,
    pub generation: String,
    /// Observed execution state and the number of execution pauses, for the header chip.
    pub state: atman_rt::InstanceState<atman_runtime::event::AtmanUuid>,
    pub pauses: usize,
    pub turn_active: bool,
    pub waiting_for_reply: bool,
    pub completion: Option<(atman_proto::flows::FlowCursor, atman_rt::TurnOutcome)>,
    pub goal: Arc<RemoteGoal>,
    pub overview: Option<Arc<FlowOverviewResponse>>,
    pub inbox: Option<Arc<atman_proto::inbox::ReadFlowInboxResponse>>,
    pub inbox_offset: usize,
    pub context: Option<RemoteResources>,
    pub disconnected: Option<String>,
}

#[derive(Clone)]
pub struct RemoteGoal {
    pub flow: atman_proto::flows::FlowAddress,
    pub head: WireHistoryHead,
    pub record: Option<atman_runtime::memory::goal::GoalRecord>,
    pub editable: bool,
}

impl RemoteGoal {
    pub(crate) fn edit(
        &self,
        expected_head: WireHistoryHead,
        expected_revision: Option<(String, u64)>,
        action: atman_runtime::goal::GoalAction,
    ) -> FlowGoalEdit {
        use atman_runtime::goal::GoalAction;
        let (action, text) = match action {
            GoalAction::Set { text } => (WorkbenchGoalAction::Set, Some(text)),
            GoalAction::Create { text } => (WorkbenchGoalAction::Create, Some(text)),
            GoalAction::Pause => (WorkbenchGoalAction::Pause, None),
            GoalAction::Resume => (WorkbenchGoalAction::Resume, None),
            GoalAction::Clear => (WorkbenchGoalAction::Clear, None),
        };
        let (goal_id, expected_revision) = expected_revision.unzip();
        FlowGoalEdit {
            flow: self.flow.clone(),
            head: expected_head,
            request_id: uuid::Uuid::now_v7(),
            goal_id,
            expected_revision,
            action,
            text,
        }
    }
}

#[derive(Clone)]
pub struct RemoteResources {
    pub context: atman_runtime::ContextSnapshot,
    pub mcp_counts: Option<(usize, usize)>,
    pub composer: Option<Arc<FlowComposerResponse>>,
}

#[derive(Clone, Default)]
pub struct RemoteLive {
    pub drafts: Option<Arc<FlowDraftSnapshot>>,
    pub workflow: Option<Arc<RemoteWorkflow>>,
    pub workflows: Vec<Arc<RemoteWorkflow>>,
    pub approvals: Option<Arc<RemoteApprovals>>,
    pub waiting_interaction: Option<(String, WireHistoryHead)>,
    pub terminals: Option<Arc<crate::remote_terminal::RemoteTerminals>>,
}

pub struct RemoteApprovals {
    pub head: WireHistoryHead,
    pub generation: String,
    pub requests: Vec<crate::app::PendingPermission>,
    pub groups: Vec<crate::app::PendingPermissionGroup>,
}

#[derive(Debug)]
pub struct RemoteWorkflow {
    pub locator: ConversationUsageLocator,
    pub graph: WorkflowProjection,
}

pub(crate) fn reasoning_selection(choice: &ComposerReasoning) -> Option<ReasoningSelection> {
    Some(match choice {
        ComposerReasoning::ProviderDefault => return None,
        ComposerReasoning::Disabled => ReasoningSelection::Disabled,
        ComposerReasoning::Auto { execution_mode } => ReasoningSelection::Auto {
            execution_mode: execution_mode.as_deref().map(str::parse).transpose().ok()?,
        },
        ComposerReasoning::Effort {
            effort,
            execution_mode,
        } => ReasoningSelection::Effort {
            effort: effort.parse().ok()?,
            execution_mode: execution_mode.as_deref().map(str::parse).transpose().ok()?,
        },
        ComposerReasoning::BudgetTokens { tokens } => {
            ReasoningSelection::BudgetTokens { tokens: *tokens }
        }
    })
}

pub(super) fn planning(planning: &OverviewPlanning) -> (Vec<Plan>, Vec<Todo>) {
    let plans = planning
        .plan
        .iter()
        .map(|plan| Plan {
            id: plan.id.text.clone(),
            title: plan.title.text.clone(),
            // Older hosts omit dates. Only one plan is projected, so the fallback never orders two plans.
            created_at: plan.created_at.unwrap_or(chrono::DateTime::UNIX_EPOCH),
            updated_at: plan.updated_at.unwrap_or(chrono::DateTime::UNIX_EPOCH),
            steps: plan
                .steps
                .iter()
                .map(|step| PlanStep {
                    index: step.index,
                    text: step.text.text.clone(),
                    done: step.done,
                    done_at: None,
                })
                .collect(),
        })
        .collect();
    let todos = planning
        .todos
        .iter()
        .map(|todo| Todo {
            id: MemoryId(todo.id),
            where_: todo.where_.text.clone(),
            why: todo.why.text.clone(),
            how: todo.how.text.clone(),
            expected_result: todo.expected_result.text.clone(),
            status: match todo.status {
                OverviewTodoStatus::Pending => TodoStatus::Pending,
                OverviewTodoStatus::InProgress => TodoStatus::InProgress,
                OverviewTodoStatus::Done => TodoStatus::Done,
                OverviewTodoStatus::Cancelled => TodoStatus::Cancelled,
            },
        })
        .collect();
    (plans, todos)
}

impl RemoteConversation {
    pub(crate) fn head(&self) -> HistoryHead {
        HistoryHead {
            branch: self.page.head.branch.into(),
            version: self.page.head.version.into(),
        }
    }

    pub fn workflow_locator(&self) -> Option<ConversationUsageLocator> {
        self.workflow_locators().pop()
    }

    pub fn workflow_locators(&self) -> Vec<ConversationUsageLocator> {
        let mut seen = std::collections::HashSet::new();
        let mut locators = Vec::new();
        for item in &self.page.items {
            if item.id.item != 0 || item.imported_from.is_some() {
                continue;
            }
            let Some(work) = &item.work else {
                continue;
            };
            if !matches!(&item.body, ConversationBody::Message { role, .. } if *role != ConversationRole::System)
            {
                continue;
            }
            let key = (work.lease.turn, work.lease.epoch);
            if seen.insert(key) {
                locators.push(ConversationUsageLocator {
                    source: self.page.source.clone(),
                    head: self.page.head.clone(),
                    item: item.id,
                    lease: work.lease.clone(),
                });
            }
        }
        locators
    }
}

pub struct RemoteSource {
    pub(super) address: ViewAddress,
    latest: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Receiver<RemoteLive>,
    live_open: bool,
    delivered: bool,
}

#[derive(Clone)]
pub struct RemoteQuestionView {
    pub position: atman_proto::questions::QuestionPosition,
    pub batches: Arc<Vec<Arc<atman_proto::questions::QuestionTranscriptBatch>>>,
    pub drafts: Option<Arc<atman_proto::questions::QuestionDraftSnapshot>>,
    pub running: bool,
    pub disconnected: Option<String>,
}

pub struct RemoteQuestionSource {
    pub(super) address: ViewAddress,
    latest: watch::Receiver<Arc<RemoteQuestionView>>,
    delivered: bool,
}

impl RemoteQuestionSource {
    pub(super) fn new(
        address: ViewAddress,
        latest: watch::Receiver<Arc<RemoteQuestionView>>,
    ) -> Self {
        Self {
            address,
            latest,
            delivered: false,
        }
    }

    pub(super) fn current(&mut self) -> FlowViewContent<'static> {
        self.delivered = true;
        FlowViewContent::RemoteQuestion {
            address: self.address.clone(),
            view: self.latest.borrow_and_update().clone(),
        }
    }

    pub(super) async fn next(&mut self) -> io::Result<FlowViewContent<'static>> {
        if self.delivered {
            self.latest.changed().await.map_err(io::Error::other)?;
        }
        Ok(self.current())
    }
}

impl RemoteSource {
    pub(super) fn new(
        address: ViewAddress,
        latest: watch::Receiver<Arc<RemoteConversation>>,
        live: watch::Receiver<RemoteLive>,
    ) -> Self {
        Self {
            address,
            latest,
            live,
            live_open: true,
            delivered: false,
        }
    }

    pub(super) fn current(&mut self) -> FlowViewContent<'static> {
        self.delivered = true;
        FlowViewContent::Remote {
            address: self.address.clone(),
            conversation: self.latest.borrow_and_update().clone(),
            live: if self.live_open {
                self.live.borrow_and_update().clone()
            } else {
                Default::default()
            },
        }
    }

    pub(super) async fn next(&mut self) -> io::Result<FlowViewContent<'static>> {
        if self.delivered {
            tokio::select! {
                updated = self.latest.changed() => updated.map_err(io::Error::other)?,
                updated = self.live.changed(), if self.live_open => {
                    self.live_open = updated.is_ok();
                }
            }
        }
        Ok(self.current())
    }
}

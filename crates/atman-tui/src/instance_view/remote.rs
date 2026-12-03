//! Typed conversation and draft observations from an authenticated host.

use std::{io, sync::Arc};

use atman_proto::{
    composer::{ComposerReasoning, FlowComposerResponse},
    conversation::{
        ConversationBody, ConversationPage, ConversationRole, ConversationUsageLocator,
    },
    live::FlowDraftSnapshot,
};
use atman_runtime::{
    flow_store::branches::HistoryHead, projection::workflow::WorkflowProjection,
    provider::ReasoningSelection,
};
use tokio::sync::watch;

use super::FlowViewContent;
use crate::control::ViewAddress;

#[derive(Clone)]
pub struct RemoteConversation {
    pub page: ConversationPage,
    pub activity: String,
    pub turn_active: bool,
    pub goal: Option<String>,
    pub context: Option<RemoteResources>,
    pub disconnected: Option<String>,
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
}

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

impl RemoteConversation {
    pub(crate) fn head(&self) -> HistoryHead {
        HistoryHead {
            branch: self.page.head.branch.into(),
            version: self.page.head.version.into(),
        }
    }

    pub fn workflow_locator(&self) -> Option<ConversationUsageLocator> {
        let item = self.page.items.iter().rev().find(|item| {
            item.id.item == 0
                && item.work.is_some()
                && item.imported_from.is_none()
                && matches!(&item.body, ConversationBody::Message { role, .. }
                    if *role != ConversationRole::System)
        })?;
        Some(ConversationUsageLocator {
            source: self.page.source.clone(),
            head: self.page.head.clone(),
            item: item.id,
            lease: item.work.as_ref()?.lease.clone(),
        })
    }
}

pub struct RemoteSource {
    pub(super) address: ViewAddress,
    latest: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Receiver<RemoteLive>,
    live_open: bool,
    delivered: bool,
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
            conversation: self.latest.borrow_and_update().clone(),
            live: self
                .live_open
                .then(|| self.live.borrow_and_update().clone())
                .unwrap_or_default(),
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

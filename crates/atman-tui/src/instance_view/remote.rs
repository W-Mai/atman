//! Typed conversation and draft observations from an authenticated host.

use std::{io, sync::Arc};

use atman_proto::{conversation::ConversationPage, live::FlowDraftSnapshot};
use atman_runtime::flow_store::branches::HistoryHead;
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
}

impl RemoteConversation {
    pub(crate) fn head(&self) -> HistoryHead {
        HistoryHead {
            branch: self.page.head.branch.into(),
            version: self.page.head.version.into(),
        }
    }
}

pub struct RemoteSource {
    pub(super) address: ViewAddress,
    latest: watch::Receiver<Arc<RemoteConversation>>,
    drafts: watch::Receiver<Option<Arc<FlowDraftSnapshot>>>,
    drafts_open: bool,
    delivered: bool,
}

impl RemoteSource {
    pub(super) fn new(
        address: ViewAddress,
        latest: watch::Receiver<Arc<RemoteConversation>>,
        drafts: watch::Receiver<Option<Arc<FlowDraftSnapshot>>>,
    ) -> Self {
        Self {
            address,
            latest,
            drafts,
            drafts_open: true,
            delivered: false,
        }
    }

    pub(super) fn current(&mut self) -> FlowViewContent<'static> {
        self.delivered = true;
        FlowViewContent::Remote {
            conversation: self.latest.borrow_and_update().clone(),
            drafts: self
                .drafts_open
                .then(|| self.drafts.borrow_and_update().clone())
                .flatten(),
        }
    }

    pub(super) async fn next(&mut self) -> io::Result<FlowViewContent<'static>> {
        if self.delivered {
            tokio::select! {
                updated = self.latest.changed() => updated.map_err(io::Error::other)?,
                updated = self.drafts.changed(), if self.drafts_open => {
                    self.drafts_open = updated.is_ok();
                }
            }
        }
        Ok(self.current())
    }
}

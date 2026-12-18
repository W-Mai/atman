//! Shared session and instance discovery without opening execution owners.

mod conversation;
pub use conversation::{
    ConversationArtifactRequest, ConversationArtifactResult, ConversationArtifactSources,
    ConversationArtifactVerification, ConversationDiffRequest, ConversationDiffResult,
    ConversationImageRequest, ConversationImageResult, ConversationLogRequest,
    ConversationRecordResult, ConversationUsageRequest, ConversationUsageResult,
};
mod overview;
mod scan;
mod watches;
mod workspaces;
pub use overview::{
    ActivityCatalogSnapshot, OverviewCatalogPage, OverviewCatalogSnapshot, OverviewExecution,
};
pub use scan::{FlowCatalogCursor, FlowCatalogEntry, FlowCatalogPage};
pub use watches::{WatchCatalogEntry, WatchCatalogPage, WatchCatalogSnapshot};
pub use workspaces::{
    FlowWorkspaceInspection, WorkspaceCatalogEntry, WorkspaceCatalogPage, WorkspaceCatalogSnapshot,
};

use std::{io, path::PathBuf, sync::Arc};

use atman_rt::{InstanceActivity, InstanceState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    access::{InstanceObservation, InstancePage, instance_page},
    host::{RuntimeHost, SessionHandle, SessionObservation, SessionSnapshot},
};
use crate::{
    event_log::journal::CommitReceipt,
    flow_store::{
        FlowInstanceId, FlowRef, RuntimeStore, SessionProjection, invalid, relation::FlowRelation,
    },
};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogStatus {
    Running,
    Idle,
    Closed,
    Detached,
    Unavailable,
}

/// Discoverable metadata; conversation, goal bodies, and configuration are excluded.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionSummary {
    pub session_id: Uuid,
    pub title: Option<String>,
    pub project_root: Option<PathBuf>,
    pub status: CatalogStatus,
    pub flow_count: Option<usize>,
    pub default_flow: Option<FlowInstanceId>,
    pub loaded_flows: Option<usize>,
    pub catalog: Option<CommitReceipt>,
    pub trailing_bytes: Option<u64>,
    pub unavailable: Option<String>,
}

/// Trusted operator overview. Peer discovery exposes only `summary`.
pub struct SessionOverview {
    pub summary: SessionSummary,
    pub default_goal: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionPage {
    pub sessions: Vec<SessionSummary>,
    pub next: Option<Uuid>,
    pub total: usize,
}

/// A bounded page of shared final-answer publications read from a recorded Flow.
pub use crate::flow_store::view::{PublishedMessageDetail, PublishedMessagePage};

/// One Session's independently sampled relation records. Failure does not hide other Sessions.
pub struct SessionRelations {
    pub session_id: Uuid,
    pub relations: Result<Vec<FlowRelation>, String>,
}

/// Incremental relation discovery, bounded by the number of inspected Sessions.
pub struct RelationCatalogPage {
    pub sessions: Vec<SessionRelations>,
    pub next: Option<Uuid>,
    pub total: usize,
}

#[derive(Clone)]
pub struct SessionCatalog {
    host: Option<RuntimeHost>,
    data_dir: Option<PathBuf>,
}

impl SessionCatalog {
    /// Host-only source selection. A missing data directory restricts discovery to attached owners.
    pub fn new(host: Option<RuntimeHost>, data_dir: Option<PathBuf>) -> Self {
        Self { host, data_dir }
    }

    pub(crate) fn data_dir(&self) -> Option<&std::path::Path> {
        self.data_dir.as_deref()
    }

    /// Resolve a Session's storage directory without acquiring execution or writer locks.
    pub fn session_storage_dir(&self, session_id: Uuid) -> Option<PathBuf> {
        self.host
            .as_ref()
            .and_then(|host| host.session_storage_dir(session_id))
            .or_else(|| {
                self.data_dir.as_ref().map(|data| {
                    data.join("runtime-v1")
                        .join("sessions")
                        .join(session_id.to_string())
                })
            })
    }

    /// Read persisted cross-Host mesh watchers owned by `owner` without opening execution owners.
    pub async fn remote_mesh_watchers(
        &self,
        owner: &FlowRef,
    ) -> Vec<crate::remote_host::PersistedMeshWatcher> {
        let Some(session_dir) = self.session_storage_dir(owner.session_id.0) else {
            return Vec::new();
        };
        crate::remote_host::list_remote_mesh_watchers_async(
            session_dir,
            owner.instance_id.0.0,
            false,
        )
        .await
    }

    pub async fn ids(&self) -> io::Result<Vec<Uuid>> {
        let mut ids = match self.data_dir.clone() {
            Some(data) => crate::read_work::capture(move || RuntimeStore::session_ids(&data))
                .await
                .map_err(io::Error::other)??,
            None => Vec::new(),
        };
        if let Some(host) = &self.host {
            ids.extend(host.sessions());
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// Page authorized metadata without opening execution owners. Authorization is rechecked before returning counts or rows.
    pub async fn page(
        &self,
        before: Option<Uuid>,
        limit: usize,
        visible: impl Fn(Uuid) -> io::Result<bool>,
    ) -> io::Result<SessionPage> {
        if !(1..=50).contains(&limit) {
            return Err(invalid("session page limit must be between 1 and 50"));
        }
        let mut ids = Vec::new();
        for id in self.ids().await? {
            if visible(id)? {
                ids.push(id);
            }
        }
        let eligible: Vec<_> = ids
            .iter()
            .rev()
            .copied()
            .filter(|id| before.is_none_or(|before| *id < before))
            .collect();
        let mut sessions = Vec::new();
        for &id in eligible.iter().take(limit) {
            sessions.push(match self.overview(id).await {
                Ok(view) => view.summary,
                Err(error) => SessionSummary::unavailable(id, error),
            });
        }
        for &id in &ids {
            if !visible(id)? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "session discovery authority changed",
                ));
            }
        }
        Ok(SessionPage {
            next: (eligible.len() > limit).then(|| eligible[limit - 1]),
            total: ids.len(),
            sessions,
        })
    }

    /// Scan authorized Session relations without creating execution owners. The cursor advances past failed and empty Sessions as well.
    pub async fn relation_page(
        &self,
        before: Option<Uuid>,
        limit: usize,
        visible: impl Fn(Uuid) -> io::Result<bool>,
    ) -> io::Result<RelationCatalogPage> {
        if !(1..=50).contains(&limit) {
            return Err(invalid(
                "relation page limit must be between 1 and 50 Sessions",
            ));
        }
        let mut ids = Vec::new();
        for id in self.ids().await? {
            if visible(id)? {
                ids.push(id);
            }
        }
        let eligible: Vec<_> = ids
            .iter()
            .rev()
            .copied()
            .filter(|id| before.is_none_or(|before| *id < before))
            .collect();
        let mut sessions = Vec::new();
        for &session_id in eligible.iter().take(limit) {
            // A changing policy must not authorize disk access using an earlier snapshot.
            require_visible(session_id, &visible)?;
            sessions.push(SessionRelations {
                session_id,
                relations: self
                    .relations(session_id)
                    .await
                    .map_err(|error| error.to_string()),
            });
        }
        for &id in &ids {
            require_visible(id, &visible)?;
        }
        Ok(RelationCatalogPage {
            sessions,
            next: (eligible.len() > limit).then(|| eligible[limit - 1]),
            total: ids.len(),
        })
    }

    fn attached(&self, id: Uuid) -> io::Result<Option<SessionHandle>> {
        match self.host.as_ref().map(|host| host.session(id)) {
            Some(Ok(session)) => Ok(Some(session)),
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(None),
        }
    }

    fn recorded_root(&self) -> io::Result<PathBuf> {
        self.data_dir.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "session is not attached and no catalog directory is bound",
            )
        })
    }

    async fn recorded(&self, id: Uuid) -> io::Result<crate::flow_store::SessionInspection> {
        let data = self.recorded_root()?;
        crate::read_work::capture(move || RuntimeStore::inspect_session(&data, id))
            .await
            .map_err(io::Error::other)?
    }

    /// The overview of a Session an owner already holds, with its default Flow's goal. `None` when no owner holds it: this never reads a journal, so a recorded Session has no goal here.
    pub async fn attached_overview(&self, id: Uuid) -> io::Result<Option<SessionOverview>> {
        match self.attached(id)? {
            Some(session) => Ok(Some(SessionOverview::live(session.observe().await?))),
            None => Ok(None),
        }
    }

    pub async fn overview(&self, id: Uuid) -> io::Result<SessionOverview> {
        if let Some(view) = self.attached_overview(id).await? {
            return Ok(view);
        }
        let read = self.recorded(id).await;
        // Prefer an owner which attached during disk inspection.
        if let Some(view) = self.attached_overview(id).await? {
            return Ok(view);
        }
        let read = read?;
        Ok(SessionOverview {
            summary: SessionSummary::recorded(
                &read.projection,
                read.journal
                    .cursor
                    .ok_or_else(|| invalid("session journal has no creation"))?,
                Some(read.journal.trailing_bytes),
            ),
            default_goal: None,
        })
    }

    /// Read the durable relation projection without opening a flow writer or scheduler.
    pub async fn relations(&self, id: Uuid) -> io::Result<Vec<FlowRelation>> {
        let read = self.recorded(id).await?;
        let mut relations = crate::read_work::capture(move || read.relations())
            .await
            .map_err(io::Error::other)??;
        if let Some(host) = &self.host
            && let Some(view) = host.management_view().await
            && view.unavailable.is_none()
            && view
                .profile
                .management
                .as_ref()
                .is_some_and(|binding| binding.session.id == id)
        {
            let grants = view
                .profile
                .management
                .as_ref()
                .map(|binding| binding.grants.iter())
                .into_iter()
                .flatten();
            relations.extend(crate::flow_store::relation::grant_relations(grants));
        }
        relations.sort_by_key(|relation| {
            (
                format!("{:?}", relation.source),
                format!("{:?}", relation.target),
                relation.kind,
                relation.id,
            )
        });
        relations.dedup();
        Ok(relations)
    }

    /// Inspect one registered flow's committed facts without attaching an execution owner. Recorded activity does not imply a live worker.
    pub async fn inspect_flow(
        &self,
        flow: &FlowRef,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<crate::flow_store::FlowInspection> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let inspected = crate::read_work::capture(move || read.inspect_flow(&instance))
            .await
            .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(inspected)
    }

    /// Observe authorized recorded or attached facts without opening an execution owner.
    pub async fn describe_flow(
        &self,
        flow: &FlowRef,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<InstanceObservation> {
        authorize(flow)?;
        if let Some(session) = self.attached(flow.session_id.0)? {
            let result = session.describe_flow(flow.instance_id.clone()).await?;
            authorize(flow)?;
            return Ok(result);
        }
        let recorded = self.inspect_flow(flow, &authorize).await?;
        if let Some(session) = self.attached(flow.session_id.0)? {
            let result = session.describe_flow(flow.instance_id.clone()).await?;
            authorize(flow)?;
            return Ok(result);
        }
        authorize(flow)?;
        Ok(InstanceObservation::recorded(recorded))
    }

    /// Observe a single operator control without opening an execution owner.
    pub async fn observe_execution_control(
        &self,
        flow: &FlowRef,
        sender: crate::flow_store::inbox::SenderIdentity,
        request_id: Option<Uuid>,
    ) -> io::Result<crate::flow_store::control::ExecutionControlObservation> {
        let live = || {
            Ok::<_, io::Error>(
                self.attached(flow.session_id.0)?
                    .and_then(|session| session.loaded_flow(&flow.instance_id)),
            )
        };
        let worker = if let Some(worker) = live()? {
            worker
        } else {
            let recorded = async {
                let read = self.recorded(flow.session_id.0).await?;
                let instance = flow.instance_id.clone();
                let sender = sender.clone();
                crate::read_work::capture(move || {
                    read.execution_controls(&instance, &sender, request_id)
                })
                .await
                .map_err(io::Error::other)?
            }
            .await;
            let Some(worker) = live()? else {
                return recorded;
            };
            worker
        };
        let original = worker.context();
        let observed = worker
            .request(move |store| Ok(store.execution_controls(&sender, request_id)))
            .await?;
        if !live()?.is_some_and(|worker| Arc::ptr_eq(&original, &worker.context())) {
            return Err(io::Error::other(
                "execution owner changed during observation",
            ));
        }
        Ok(observed)
    }

    /// Read the authenticated operator's pending queue without attaching or starting execution.
    pub async fn operator_inbox_page(
        &self,
        flow: &FlowRef,
        operator: crate::flow_store::local_operator::LocalOperator,
        offset: usize,
    ) -> io::Result<crate::flow_store::inbox::OperatorInboxPage> {
        let live = || {
            Ok::<_, io::Error>(
                self.attached(flow.session_id.0)?
                    .and_then(|session| session.loaded_flow(&flow.instance_id)),
            )
        };
        let worker = if let Some(worker) = live()? {
            worker
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            let id = flow.instance_id.clone();
            let page =
                crate::read_work::capture(move || read.operator_inbox_page(&id, operator, offset))
                    .await
                    .map_err(io::Error::other)?;
            let Some(worker) = live()? else {
                return page;
            };
            worker
        };
        let page = worker
            .request(move |store| store.operator_inbox_page(operator, offset))
            .await?;
        if !live()?.is_some_and(|current| current.commands.same_channel(&worker.commands)) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "flow owner changed during queue observation",
            ));
        }
        Ok(page)
    }

    /// Observe retained local operator input from one owner or read-only snapshot.
    pub async fn observe_operator_input(
        &self,
        flow: &FlowRef,
        operator: crate::flow_store::local_operator::LocalOperator,
        request_id: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::flow_store::input_observation::InputObservation>> {
        authorize(flow)?;
        let result = if let Some(session) = self.attached(flow.session_id.0)? {
            session
                .observe_operator_input(flow.instance_id.clone(), operator, request_id)
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let id = flow.instance_id.clone();
            crate::read_work::capture(move || {
                read.observe_operator_input(&id, operator, request_id)
            })
            .await
            .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Observe one authenticated sender's body-free input status without attaching execution. The host supplies sender identity and authorizes the target before and after reading.
    pub async fn observe_input_request(
        &self,
        flow: &FlowRef,
        sender: crate::flow_store::inbox::SenderIdentity,
        request_id: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::flow_store::input_observation::InputObservation>> {
        authorize(flow)?;
        let result = if let Some(session) = self.attached(flow.session_id.0)? {
            session
                .observe_input_request(flow.instance_id.clone(), sender, request_id)
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let id = flow.instance_id.clone();
            crate::read_work::capture(move || read.inspect_input_request(&id, &sender, request_id))
                .await
                .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Read the original scoped User decision from committed instance audit events without attaching execution.
    pub async fn observe_approval_receipt(
        &self,
        flow: &FlowRef,
        principal: Uuid,
        operation_id: Uuid,
    ) -> io::Result<Option<Vec<crate::flow_store::trace::RecordedApprovalDecision>>> {
        static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let scan = SCANS
            .try_acquire()
            .map_err(|_| io::Error::other("approval receipt readers are busy"))?;
        let read = self.recorded(flow.session_id.0).await?;
        let flow = flow.clone();
        crate::read_work::capture(move || {
            let _scan = scan;
            read.observe_approval_receipt(&flow, principal, operation_id)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Verify without opening an execution owner that a Flow's committed journal actually emitted
    /// a `preview.push` result for `(project_id, topic_id, block_id)`.
    pub async fn flow_references_preview_block(
        &self,
        flow: &FlowRef,
        project_id: String,
        topic_id: String,
        block_id: String,
    ) -> io::Result<bool> {
        let read = self.recorded(flow.session_id.0).await?;
        let flow = flow.clone();
        crate::read_work::capture(move || {
            read.flow_references_preview_block(&flow, &project_id, &topic_id, &block_id)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Recover the original scoped FormReply receipt without opening an execution owner.
    pub async fn observe_form_reply(
        &self,
        flow: &FlowRef,
        lookup: crate::form::FormReplyLookup,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::form::DeferredFormReceipt>> {
        authorize(flow)?;
        let worker = self
            .attached(flow.session_id.0)?
            .and_then(|session| session.loaded_flow(&flow.instance_id));
        let result = if let Some(worker) = worker {
            worker
                .request(move |store| store.observe_form_reply(&lookup))
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let flow = flow.clone();
            crate::read_work::capture(move || read.observe_form_reply(&flow, &lookup))
                .await
                .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Observe an original local operator history receipt without opening execution or advancing its stage.
    pub async fn observe_operator_history_operation(
        &self,
        flow: &FlowRef,
        operator: crate::flow_store::local_operator::LocalOperator,
        request_id: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::flow_store::history_operation::HistoryOperationRecord>> {
        authorize(flow)?;
        let result = if let Some(session) = self.attached(flow.session_id.0)? {
            session
                .observe_operator_history_operation(flow.instance_id.clone(), operator, request_id)
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let id = flow.instance_id.clone();
            crate::read_work::capture(move || {
                read.operator_history_operation(&id, operator, request_id)
            })
            .await
            .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Read one authored body without creating or changing an execution owner.
    pub async fn recover_operator_history_input(
        &self,
        flow: &FlowRef,
        operator: crate::flow_store::local_operator::LocalOperator,
        operation: Uuid,
        input: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<crate::flow_store::history_operation::RecoveredHistoryInput> {
        authorize(flow)?;
        let result = if let Some(worker) = self
            .attached(flow.session_id.0)?
            .and_then(|session| session.loaded_flow(&flow.instance_id))
        {
            worker
                .operator_history_recovered_input(operator, operation, input, |_| Ok(()))
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let id = flow.instance_id.clone();
            crate::read_work::capture(move || {
                read.operator_history_recovered_input(&id, operator, operation, input)
            })
            .await
            .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Query an authenticated user's history receipt without opening execution or advancing its stage.
    pub async fn observe_history_operation(
        &self,
        flow: &FlowRef,
        sender: crate::flow_store::inbox::SenderIdentity,
        request_id: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::flow_store::history_operation::HistoryOperationRecord>> {
        authorize(flow)?;
        let result = if let Some(session) = self.attached(flow.session_id.0)? {
            session
                .observe_history_operation(flow.instance_id.clone(), sender, request_id)
                .await?
        } else {
            let read = self.recorded(flow.session_id.0).await?;
            authorize(flow)?;
            let id = flow.instance_id.clone();
            crate::read_work::capture(move || read.history_operation(&id, &sender, request_id))
                .await
                .map_err(io::Error::other)??
        };
        authorize(flow)?;
        Ok(result)
    }

    /// Read a bounded delivery-history page without attaching execution services. Authorization is checked before reading and before returning any contents or counts.
    pub async fn inbox_page(
        &self,
        flow: &FlowRef,
        side: crate::flow_store::inbox_view::InboxSide,
        before: Option<crate::flow_store::inbox_view::InboxHistoryCursor>,
        limit: usize,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<crate::flow_store::inbox_view::InboxHistoryPage> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let page = crate::read_work::capture(move || {
            read.inspect_inbox(&instance, side, before.as_ref(), limit)
        })
        .await
        .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(page)
    }

    pub async fn instances(
        &self,
        id: Uuid,
        before: Option<FlowInstanceId>,
        limit: usize,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<InstancePage> {
        if let Some(session) = self.attached(id)? {
            return session.instances(before, limit, authorize).await;
        }
        let read = self.recorded(id).await;
        if let Some(session) = self.attached(id)? {
            return session.instances(before, limit, authorize).await;
        }
        let read = Arc::new(read?);
        let snapshot = SessionSnapshot {
            catalog: read.projection.clone(),
            cursor: read
                .journal
                .cursor
                .clone()
                .ok_or_else(|| invalid("session journal has no creation"))?,
        };
        instance_page(snapshot, before, limit, authorize, move |instance| {
            let read = read.clone();
            async move {
                crate::read_work::capture(move || {
                    read.inspect_flow(&instance)
                        .map(InstanceObservation::recorded)
                })
                .await
                .map_err(io::Error::other)?
            }
        })
        .await
    }

    /// Read shared final answers through the read-only worker. This path never opens a new Flow
    /// owner and only materializes the requested page of message bodies.
    pub async fn output_page(
        &self,
        flow: &FlowRef,
        after: Option<Uuid>,
        limit: NonZeroUsize,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<PublishedMessagePage> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let page =
            crate::read_work::capture(move || read.read_flow_output_page(&instance, after, limit))
                .await
                .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(page)
    }

    /// Read all shared final-answer publications without opening an execution owner.
    pub async fn read_published_output(
        &self,
        flow: &FlowRef,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Vec<crate::flow_store::publication::PublishedMessage>> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let messages = crate::read_work::capture(move || read.read_flow_output(&instance))
            .await
            .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(messages)
    }

    /// Read one committed entry result without opening an execution owner.
    pub async fn read_result(
        &self,
        flow: &FlowRef,
        turn: Option<crate::event::TurnId>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<crate::flow_store::completion::CommittedCompletion>> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let result =
            crate::read_work::capture(move || read.read_flow_result(&instance, turn.as_ref()))
                .await
                .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(result)
    }

    /// Read a Flow's display title and name snapshot without opening an execution owner.
    pub async fn read_name(
        &self,
        flow: &FlowRef,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<(String, crate::flow_store::name::NameSnapshot)> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let name = crate::read_work::capture(move || read.read_flow_name(&instance))
            .await
            .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(name)
    }

    /// Read one shared publication's identity and bounded registered artifact metadata through
    /// the read-only worker. No execution owner is opened or recovered.
    pub async fn output_detail(
        &self,
        flow: &FlowRef,
        publication_id: Uuid,
        expected_receipt: Option<CommitReceipt>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<PublishedMessageDetail> {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let detail = crate::read_work::capture(move || {
            read.read_flow_output_detail(&instance, publication_id, expected_receipt.as_ref())
        })
        .await
        .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(detail)
    }

    /// Read a bounded typed journal page through the read-only worker. Retained bodies are
    /// resolved only for the selected batches and execution ownership is never acquired.
    pub async fn events_page(
        &self,
        flow: &FlowRef,
        after: Option<crate::flow_store::position::FlowPosition>,
        limit: NonZeroUsize,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<crate::flow_store::position::FlowPage<crate::flow_store::view::FlowUpdate>>
    {
        authorize(flow)?;
        let read = self.recorded(flow.session_id.0).await?;
        authorize(flow)?;
        let instance = flow.instance_id.clone();
        let page =
            crate::read_work::capture(move || read.read_flow_events_page(&instance, after, limit))
                .await
                .map_err(io::Error::other)??;
        authorize(flow)?;
        Ok(page)
    }

    /// Observe publication positions without resolving private journal bodies or opening a writer.
    pub async fn event_receipts_page(
        &self,
        flow: &FlowRef,
        after: Option<crate::flow_store::position::FlowPosition>,
        limit: NonZeroUsize,
    ) -> io::Result<crate::flow_store::position::FlowPage<()>> {
        if let Some(worker) = self
            .attached(flow.session_id.0)?
            .and_then(|session| session.loaded_flow(&flow.instance_id))
        {
            return worker.read_event_receipts(after, limit).await;
        }
        let read = self.recorded(flow.session_id.0).await?;
        let instance = flow.instance_id.clone();
        crate::read_work::capture(move || read.read_flow_receipts_page(&instance, after, limit))
            .await
            .map_err(io::Error::other)?
    }

    /// Reconcile notification candidates after their journal writer retires.
    /// A racing writer returns WouldBlock and retains its own publication authority.
    pub async fn read_detached_notification_events(
        &self,
        flow: &FlowRef,
        after: Option<crate::flow_store::position::FlowPosition>,
        limit: NonZeroUsize,
    ) -> io::Result<
        crate::flow_store::position::FlowPage<crate::flow_store::notification::FlowNotification>,
    > {
        let read = self.recorded(flow.session_id.0).await?;
        let flow = flow.clone();
        crate::read_work::capture(move || {
            read.read_detached_notification_events(&flow, after, limit)
        })
        .await
        .map_err(io::Error::other)?
    }
}

fn require_visible(id: Uuid, visible: &impl Fn(Uuid) -> io::Result<bool>) -> io::Result<()> {
    if visible(id)? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "catalog discovery authority changed",
        ))
    }
}

impl SessionOverview {
    fn live(view: SessionObservation) -> Self {
        let default_goal = view.loaded.iter().find_map(|flow| {
            (view.snapshot.catalog.default_flow.as_ref()
                == Some(&flow.execution.address().instance_id))
            .then(|| flow.goal.as_ref().map(|goal| goal.objective.clone()))
            .flatten()
        });
        let loaded: Vec<_> = view.loaded.into_iter().map(|flow| flow.execution).collect();
        let summary = SessionSummary::observed(view.snapshot, &loaded);
        Self {
            summary,
            default_goal,
        }
    }
}

impl SessionSummary {
    pub(crate) fn observed(
        snapshot: SessionSnapshot,
        loaded: &[atman_rt::FlowInstance<crate::event::AtmanUuid>],
    ) -> Self {
        let mut summary = Self::recorded(&snapshot.catalog, snapshot.cursor, None);
        summary.status = if loaded.iter().any(|state| {
            matches!(
                state.state(),
                InstanceState::Open(InstanceActivity::Active(_))
                    | InstanceState::Closing { active: Some(_) }
            )
        }) {
            CatalogStatus::Running
        } else if loaded.len() < snapshot.catalog.flows.len() {
            CatalogStatus::Detached
        } else if !loaded.is_empty()
            && loaded
                .iter()
                .all(|state| matches!(state.state(), InstanceState::Closed))
        {
            CatalogStatus::Closed
        } else {
            CatalogStatus::Idle
        };
        summary.loaded_flows = Some(loaded.len());
        summary
    }
    fn recorded(
        catalog: &SessionProjection,
        cursor: CommitReceipt,
        trailing_bytes: Option<u64>,
    ) -> Self {
        Self {
            session_id: catalog.descriptor.id,
            title: catalog.title.clone(),
            project_root: catalog
                .project
                .as_ref()
                .map(|project| project.root().to_owned()),
            status: CatalogStatus::Detached,
            flow_count: Some(catalog.flows.len()),
            default_flow: catalog.default_flow.clone(),
            loaded_flows: None,
            catalog: Some(cursor),
            trailing_bytes,
            unavailable: None,
        }
    }

    pub fn unavailable(id: Uuid, error: impl std::fmt::Display) -> Self {
        Self {
            session_id: id,
            title: None,
            project_root: None,
            status: CatalogStatus::Unavailable,
            flow_count: None,
            default_flow: None,
            loaded_flows: None,
            catalog: None,
            trailing_bytes: None,
            unavailable: Some(error.to_string()),
        }
    }
}

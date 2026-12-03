//! Bounded overview of committed Flow facts and independently acknowledged execution.

use std::{io, path::PathBuf};

use atman_rt::FlowInstance;
use uuid::Uuid;

use super::{FlowCatalogCursor, FlowCatalogPage, SessionCatalog};
use crate::{
    event::AtmanUuid,
    event_log::journal::CommitReceipt,
    flow_store::{
        FlowRef, invalid,
        relation::{FlowRelation, access_relations, grant_relations},
    },
    memory::goal::GoalRecord,
};

pub type OverviewCatalogPage = FlowCatalogPage<OverviewCatalogSnapshot>;

#[derive(Debug)]
pub struct OverviewCatalogSnapshot {
    pub archived: bool,
    pub title: String,
    pub project_root: Option<PathBuf>,
    pub default_flow: bool,
    pub cursor: CommitReceipt,
    pub trailing_bytes: u64,
    pub recorded_state: FlowInstance<AtmanUuid>,
    pub goal: Option<GoalRecord>,
    pub pending_inputs: usize,
    pub activity: Option<crate::flow_store::activity::RecordedActivity>,
    pub relations: Vec<FlowRelation>,
    /// Sampled after the journal read, without replacing its state or receipt.
    pub execution: OverviewExecution,
}

#[derive(Debug)]
pub enum OverviewExecution {
    Detached,
    Loaded { state: FlowInstance<AtmanUuid> },
    Unavailable { reason: String },
}

pub struct ActivityCatalogSnapshot {
    pub title: String,
    pub archived: bool,
    pub recorded_state: FlowInstance<AtmanUuid>,
    pub execution: OverviewExecution,
    pub awaits_user: bool,
}

impl SessionCatalog {
    pub async fn activity_page(
        &self,
        cursor: Option<FlowCatalogCursor>,
        limit: usize,
        awaits_user: impl Fn(&crate::flow_runtime::FlowWorker) -> bool + Sync,
    ) -> io::Result<FlowCatalogPage<ActivityCatalogSnapshot>> {
        let awaits_user = &awaits_user;
        self.scan_page_observed(
            cursor,
            limit,
            |_| Ok(true),
            |_| Ok(()),
            |flow, session| {
                Ok(ActivityCatalogSnapshot {
                    title: flow.descriptor.content.title().into(),
                    archived: session
                        .archived_flows
                        .contains(&flow.descriptor.address.instance_id),
                    recorded_state: flow.state,
                    execution: OverviewExecution::Detached,
                    awaits_user: false,
                })
            },
            |owner, mut snapshot| async move {
                snapshot.execution = self.observe_execution(&owner).await;
                if matches!(snapshot.execution, OverviewExecution::Loaded { .. }) {
                    snapshot.awaits_user = self
                        .attached(owner.session_id.0)?
                        .and_then(|session| session.loaded_flow(&owner.instance_id))
                        .is_some_and(|worker| awaits_user(&worker));
                }
                Ok(snapshot)
            },
        )
        .await
    }

    async fn observe_execution(&self, owner: &FlowRef) -> OverviewExecution {
        match self.attached(owner.session_id.0) {
            Ok(Some(session)) => match session.describe_loaded_flow(&owner.instance_id).await {
                Ok(Some(observed)) => OverviewExecution::Loaded {
                    state: observed.state,
                },
                Ok(None) => OverviewExecution::Detached,
                Err(error) => OverviewExecution::Unavailable {
                    reason: error.to_string(),
                },
            },
            Ok(None) => OverviewExecution::Detached,
            Err(error) => OverviewExecution::Unavailable {
                reason: error.to_string(),
            },
        }
    }
    /// Observe the loaded Flow's own context without reopening a cold execution owner.
    pub fn flow_context<T>(
        &self,
        flow: &FlowRef,
        project: impl FnOnce(&crate::ContextSnapshot) -> T,
    ) -> io::Result<Option<T>> {
        let loaded = || {
            self.attached(flow.session_id.0).map(|session| {
                session
                    .and_then(|session| session.loaded_flow(&flow.instance_id))
                    .filter(|worker| !worker.is_stopping() && !worker.is_stopped())
            })
        };
        let Some(worker) = loaded()? else {
            return Ok(None);
        };
        let context = worker.context().subscribe_context();
        let result = project(&context.borrow());
        Ok(loaded()?
            .filter(|current| current.commands.same_channel(&worker.commands))
            .map(|_| result))
    }

    /// Project committed facts without creating an execution owner or building a conversation view.
    pub async fn flow_overview<T: Send + 'static>(
        &self,
        flow: &FlowRef,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
        project: impl Fn(crate::flow_store::FlowOverviewFacts<'_>) -> io::Result<T>
        + Clone
        + Send
        + 'static,
    ) -> io::Result<T> {
        let live = || {
            Ok::<_, io::Error>(
                self.attached(flow.session_id.0)?
                    .and_then(|session| session.loaded_flow(&flow.instance_id)),
            )
        };
        authorize(flow)?;
        let worker = if let Some(worker) = live()? {
            worker
        } else {
            let recorded = async {
                let read = self.recorded(flow.session_id.0).await?;
                authorize(flow)?;
                let id = flow.instance_id.clone();
                let project = project.clone();
                crate::read_work::capture(move || read.flow_overview(&id, project))
                    .await
                    .map_err(io::Error::other)?
            }
            .await;
            let Some(worker) = live()? else {
                authorize(flow)?;
                return recorded;
            };
            worker
        };
        authorize(flow)?;
        let result = worker
            .query(move |store| project(store.overview_facts()))
            .await?;
        if !live()?.is_some_and(|current| current.commands.same_channel(&worker.commands)) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "flow owner changed during overview observation",
            ));
        }
        authorize(flow)?;
        Ok(result)
    }

    /// Inspect bounded, independently committed Flow snapshots without opening execution owners. Includes Goal content: callers must authorize content inspection, not only metadata discovery. Host execution observations and management grants are sampled independently; neither implies a global atomic snapshot or permission to control a target.
    pub async fn overview_page(
        &self,
        cursor: Option<FlowCatalogCursor>,
        limit: usize,
        visible: impl Fn(Uuid) -> io::Result<bool>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<OverviewCatalogPage> {
        self.scan_page_observed(
            cursor,
            limit,
            visible,
            authorize,
            |flow, session| {
                let owner = &flow.descriptor.address;
                let mut relations = flow.relations;
                relations.extend(
                    access_relations(session)
                        .into_iter()
                        .filter(|relation| &relation.source == owner),
                );
                Ok(OverviewCatalogSnapshot {
                    archived: session.archived_flows.contains(&owner.instance_id),
                    title: flow.descriptor.content.title().into(),
                    project_root: flow
                        .project
                        .as_ref()
                        .map(|project| project.root().to_owned()),
                    default_flow: session.default_flow.as_ref() == Some(&owner.instance_id),
                    cursor: flow
                        .journal
                        .cursor
                        .ok_or_else(|| invalid("flow journal has no creation"))?,
                    trailing_bytes: flow.journal.trailing_bytes,
                    recorded_state: flow.state,
                    goal: flow.goal,
                    pending_inputs: flow.pending_inputs,
                    activity: flow.activity,
                    relations,
                    execution: OverviewExecution::Detached,
                })
            },
            |owner, mut snapshot| async move {
                snapshot.execution = self.observe_execution(&owner).await;
                if let Some(host) = &self.host
                    && let Some(view) = host.management_view().await
                    && view.unavailable.is_none()
                    && let Some(binding) = &view.profile.management
                    && binding.session.id == owner.session_id.0
                {
                    snapshot.relations.extend(grant_relations(
                        binding.grants.iter().filter(|grant| grant.grantee == owner),
                    ));
                }
                snapshot.relations.sort_by_key(|relation| {
                    (
                        format!("{:?}", relation.source),
                        format!("{:?}", relation.target),
                        relation.kind,
                        relation.id,
                    )
                });
                snapshot.relations.dedup();
                Ok(snapshot)
            },
        )
        .await
    }
}

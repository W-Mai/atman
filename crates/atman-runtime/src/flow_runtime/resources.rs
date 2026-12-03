//! Execution and process resources owned by a persistent flow.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::task_registry::{TaskFilter, TaskKind, TaskRegistry};
use crate::tools::{bash_bg::BgRegistry, term::TermRegistry};

pub struct InstanceResources {
    pub(super) observers: super::process_watch::ProcessObservers,
    pub(super) lifetime: CancellationToken,
    pub(super) executions: TaskTracker,
    pub(super) redirects: super::redirect::RedirectControl,
    pub(super) provider_routes: Mutex<HashMap<uuid::Uuid, Arc<crate::provider::ProviderOverrides>>>,
    tasks: TaskRegistry,
    background: Arc<BgRegistry>,
    terminals: Arc<TermRegistry>,
}

impl Default for InstanceResources {
    fn default() -> Self {
        let tasks = TaskRegistry::new();
        let lifetime = CancellationToken::new();
        Self {
            observers: Default::default(),
            lifetime: lifetime.clone(),
            executions: TaskTracker::new(),
            redirects: Default::default(),
            provider_routes: Default::default(),
            background: Arc::new(
                BgRegistry::new()
                    .with_task_registry(tasks.clone())
                    .with_lifetime(lifetime.clone()),
            ),
            terminals: Arc::new(
                TermRegistry::new()
                    .with_task_registry(tasks.clone())
                    .with_lifetime(lifetime),
            ),
            tasks,
        }
    }
}

impl InstanceResources {
    /// Cross-process ownership can move only when no live process or execution handle is retained.
    pub(super) fn handoff_ready(&self) -> bool {
        self.executions.is_empty()
            && self.provider_routes.lock().unwrap().is_empty()
            && self
                .tasks
                .list(&TaskFilter::all())
                .iter()
                .all(|task| task.kind == TaskKind::Flow || task.status.is_terminal())
    }

    pub fn tasks(&self) -> &TaskRegistry {
        &self.tasks
    }

    pub fn background(&self) -> &Arc<BgRegistry> {
        &self.background
    }

    pub fn terminals(&self) -> &Arc<TermRegistry> {
        &self.terminals
    }

    pub(super) fn bind(&self, ctx: &mut crate::tool::ToolCtx) {
        ctx.bg_registry = Some(self.background.clone());
        ctx.term_registry = Some(self.terminals.clone());
        ctx.task_registry = Some(self.tasks.clone());
    }

    pub(super) fn close(&self) {
        self.lifetime.cancel();
        self.provider_routes.lock().unwrap().clear();
        self.executions.close();
        self.background.close();
        self.terminals.close();
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.observers.stopped()
            && self
                .tasks
                .list(&TaskFilter::all())
                .iter()
                .all(|task| task.kind == TaskKind::Flow || task.status.is_terminal())
    }

    pub(super) async fn shutdown(&self) {
        let mut changes = self.tasks.subscribe();
        self.close();
        self.observers.join().await;
        while !self.is_stopped() {
            if matches!(
                changes.recv().await,
                Err(tokio::sync::broadcast::error::RecvError::Closed)
            ) {
                break;
            }
        }
    }
}

pub(super) struct ResourceOwner(pub Arc<InstanceResources>);

impl Drop for ResourceOwner {
    fn drop(&mut self) {
        self.0.close();
    }
}

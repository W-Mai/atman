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
        ctx.instance_lifetime = Some(self.lifetime.clone());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_registry::TaskStatus;
    use crate::tool::{ToolArgs, ToolCtx, ToolRegistry};
    use crate::value::Value;
    use std::time::Duration;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A running video job must not hold the Flow open: shutdown cancels it, returns promptly,
    /// and the task ends as killed with no notice queued.
    #[tokio::test]
    async fn shutdown_cancels_a_running_video_job_and_leaves_no_notice() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "j1"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": "running"})),
            )
            .mount(&server)
            .await;
        let config: crate::tools::media::MediaConfig = toml::from_str(&format!(
            "[video]\nbase_url = \"{}\"\nmodel = \"v\"\nurl_field = \"url\"\n\
             poll_interval_ms = 20\njob_timeout_secs = 600\n",
            server.uri()
        ))
        .unwrap();
        let registry = ToolRegistry::new();
        crate::tools::media::register_media(&registry, &config, &[]);
        let tool = registry.get("video.generate").unwrap();

        let dir = tempfile::tempdir().unwrap();
        let resources = InstanceResources::default();
        let hub = Arc::new(crate::watch::WatchHub::new());
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.watch_hub = Some(hub.clone());
        resources.bind(&mut ctx);
        let args = ToolArgs {
            positional: Vec::new(),
            named: vec![("prompt".into(), Value::Str("a boat".into()))],
        };
        tool.call(args, &ctx).await.unwrap();
        let running = resources.tasks().list(&TaskFilter::all());
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].status, TaskStatus::Running);

        tokio::time::timeout(Duration::from_secs(5), resources.shutdown())
            .await
            .expect("shutdown must not wait for the video job");
        let ended = resources.tasks().list(&TaskFilter::all());
        assert_eq!(ended[0].status, TaskStatus::Killed);
        assert!(
            hub.take_pending_prompt().is_none(),
            "a closed Flow gets no notice"
        );
        assert!(resources.handoff_ready());
    }
}

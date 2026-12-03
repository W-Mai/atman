use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use atman_rt::{FlowInstanceId, InstanceState};
use atman_runtime::{
    config_hub::ConfigHub,
    flow_runtime::{FlowWorker, host::SessionHandle},
    session::FormRegistry,
    user_input::HumanInputService,
};
use uuid::Uuid;

use crate::DaemonState;

/// Services of an already loaded daemon-owned Flow. The caller holds the
/// Session operation pin and authenticates its operator before borrowing.
pub struct OperatorSession {
    pub owner: SessionHandle,
    pub worker: FlowWorker,
    pub input: HumanInputService,
    pub config: ConfigHub,
    pub forms: Vec<Arc<FormRegistry>>,
}

impl DaemonState {
    pub async fn borrow_operator_session(
        self: &Arc<Self>,
        owner: SessionHandle,
        instance: Option<Uuid>,
    ) -> Result<OperatorSession> {
        let service = super::service(self);
        let registered = service.host.session(owner.id())?;
        ensure!(
            !self.is_stopping() && registered.same_owner(&owner),
            "Session owner changed"
        );
        let catalog = owner.snapshot().await?.catalog;
        let instance = instance
            .map(|id| FlowInstanceId(id.into()))
            .or(catalog.default_flow)
            .context("Session has no default Flow")?;
        let worker = owner
            .loaded_flow(&instance)
            .filter(|worker| !worker.is_transient() && !worker.is_stopped())
            .context("Selected Flow is not loaded by this daemon")?;
        ensure!(
            matches!(
                worker.status().await?.execution.state(),
                InstanceState::Open(_)
            ),
            "Selected Flow is not open"
        );
        let project = worker.project().await?;
        let config = super::execution::config(&catalog.descriptor)?;
        let executor = service
            .executor(
                self,
                &catalog.descriptor,
                project.as_ref(),
                super::execution::launcher_home(self),
            )
            .await?;
        let forms = super::interactions::registries(self, service, worker.context().forms());
        let input = HumanInputService::new(
            service.host.clone(),
            owner.clone(),
            worker.clone(),
            executor,
            config.clone(),
            project,
            super::execution::YIELD_INTERVAL,
        );
        Ok(OperatorSession {
            owner,
            worker,
            input,
            config,
            forms,
        })
    }
}

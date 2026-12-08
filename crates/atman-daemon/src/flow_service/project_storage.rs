use super::*;
use atman_proto::settings::{
    FlowProjectStorage, ProjectStorageScope as Scope, ProjectStorageSetting,
    SetProjectStorageRequest,
};
use atman_runtime::storage::StorageScope;

pub(crate) fn wire(scope: StorageScope) -> Scope {
    match scope {
        StorageScope::Global => Scope::Global,
        StorageScope::Local => Scope::Local,
    }
}

fn core(scope: Scope) -> StorageScope {
    match scope {
        Scope::Global => StorageScope::Global,
        Scope::Local => StorageScope::Local,
    }
}

pub(super) async fn setting(
    service: &SessionService,
    flow: FlowAddress,
    change: Option<SetProjectStorageRequest>,
) -> Result<Value> {
    let (descriptor, worker) = config_target(service, &flow).await?;
    let binding_project = worker.project().await?;
    let project = tokio::task::spawn_blocking(move || -> Result<_> {
        let Some(project) = binding_project.as_ref() else {
            anyhow::ensure!(change.is_none(), "Flow has no project");
            return Ok(None);
        };
        let hub = execution::config(&descriptor)?;
        let root = project.root();
        let binding = blake3::hash(&serde_json::to_vec(&(&descriptor.configuration, project))?)
            .to_hex()
            .to_string();
        let new_session_scope = if let Some(edit) = change {
            anyhow::ensure!(
                binding == edit.binding,
                "Flow project changed. Refresh the setting."
            );
            let applied = hub
                .set_project_storage_if_current(root, Some(core(edit.expected)), core(edit.scope))
                .map_err(|_| anyhow::anyhow!("Could not save the project storage setting"))?;
            anyhow::ensure!(applied, "Project storage changed. Refresh the setting.");
            edit.scope
        } else {
            wire(
                hub.try_storage_config(Some(root))
                    .map_err(|_| anyhow::anyhow!("Could not read the project storage setting"))?
                    .scope
                    .unwrap_or_default(),
            )
        };
        Ok(Some(ProjectStorageSetting {
            binding,
            project_root: root.display().to_string(),
            storage_root: project.storage_root().display().to_string(),
            session_scope: wire(project.scope()),
            new_session_scope,
        }))
    })
    .await??;
    Ok(serde_json::to_value(FlowProjectStorage { flow, project })?)
}

//! ACP fork requests carried through the original native source review and publication.

use super::{
    ConfigHub, FlowWorker, Host, OPERATOR, ProjectContext, RuntimeHost, Session, SessionAttachment,
    directory, disconnected_prompts, execution, recorded_session, runtime_host,
};
use anyhow::{Context, Result, bail, ensure};
use atman_runtime::{
    flow_runtime::{
        host::ForkPublicationRequest,
        source_capture::{
            ConversationCutoff, FORK_STAGING_CAPACITY_BYTES, ForkBoundaryRequest, ForkReadBudget,
            SourceCaptureControl, SourceSelection,
        },
    },
    flow_store::{
        FlowDescriptor, FlowRef, SessionConfiguration, SessionDescriptor,
        launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
        source_capture::{
            ForkConfirmation, ForkCutoff, ForkImportPlan, ForkOperation, ForkOperationStatus,
        },
    },
    mcp::McpServerConfig,
    permission::PermissionClients,
    user_input::prepare_conversation_entry,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

impl Host {
    pub(crate) async fn fork(
        &self,
        source_id: Uuid,
        cwd: &Path,
        client_mcp: Vec<McpServerConfig>,
        cutoff: Option<ConversationCutoff>,
    ) -> Result<Session> {
        ensure!(
            !self.is_native(),
            "Forking creates a new Session outside this native attachment"
        );
        let cwd = directory(cwd).await?;
        let host = self.clone();
        tokio::spawn(async move { host.fork_owned(source_id, cwd, client_mcp, cutoff).await })
            .await?
    }

    async fn fork_owned(
        &self,
        source_id: Uuid,
        cwd: PathBuf,
        client_mcp: Vec<McpServerConfig>,
        cutoff: Option<ConversationCutoff>,
    ) -> Result<Session> {
        let mut attached = self.attached.lock().await;
        ensure!(!self.stopping.is_cancelled(), "ACP host is shutting down");
        let (source_host, worker, temporary) = if let Some(session) = attached.get(&source_id) {
            let SessionAttachment::Local(attachment) = &session.attachment else {
                bail!("Fork requires an ACP-owned Session");
            };
            (attachment.host.clone(), session.worker.clone(), false)
        } else {
            let data = self.root.clone();
            let source =
                tokio::task::spawn_blocking(move || recorded_session(&data, source_id)).await??;
            let host = runtime_host(None);
            let result = async {
                let session = host.open_session(&self.root, source_id).await?;
                session.open_flow(source.entry).await
            }
            .await;
            match result {
                Ok(worker) => (host, worker, true),
                Err(error) => {
                    host.shutdown()
                        .await
                        .context("retiring detached ACP Fork source")?;
                    return Err(error.into());
                }
            }
        };
        let permissions = Arc::new(PermissionClients::disconnected());
        let destination_host = runtime_host(Some(&permissions));
        let result = self
            .publish_fork(
                &source_host,
                &worker,
                &destination_host,
                permissions,
                cwd,
                client_mcp,
                cutoff,
            )
            .await;
        if temporary {
            let cleanup = source_host.shutdown().await;
            if result.is_ok()
                && let Err(error) = cleanup
            {
                destination_host
                    .shutdown()
                    .await
                    .context("retiring ACP Fork destination")?;
                return Err(error).context("retiring detached ACP Fork source");
            }
        }
        match result {
            Ok(session) => {
                attached.insert(session.id, session.clone());
                Ok(session)
            }
            Err(error) => {
                destination_host
                    .shutdown()
                    .await
                    .context("retiring failed ACP Fork destination")?;
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_fork(
        &self,
        source_host: &RuntimeHost,
        worker: &FlowWorker,
        destination_host: &RuntimeHost,
        permissions: Arc<PermissionClients>,
        cwd: PathBuf,
        client_mcp: Vec<McpServerConfig>,
        cutoff: Option<ConversationCutoff>,
    ) -> Result<Session> {
        let selected = worker.status().await?;
        let head = selected
            .history_head
            .context("ACP Fork source has no conversation head")?;
        let flow = worker.address().clone();
        let boundary = ForkBoundaryRequest {
            observed: SourceSelection {
                flow: flow.clone(),
                branch: head.branch,
                cursor: selected.cursor.require_durable()?.clone(),
            },
            expected_head: head,
            cutoff: cutoff.map_or(ForkCutoff::LatestSafe, |cutoff| {
                ForkCutoff::At(Box::new(cutoff))
            }),
        };
        let check_source = {
            let flow = flow.clone();
            move |candidate: &FlowRef| {
                if candidate == &flow {
                    Ok(())
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            }
        };
        let budget = ForkReadBudget::default();
        let review = source_host
            .review_fork_source(
                boundary.clone(),
                budget,
                FORK_STAGING_CAPACITY_BYTES,
                SourceCaptureControl::default(),
                check_source.clone(),
            )
            .await?;
        let captured = source_host
            .prepare_fork_import(
                boundary.clone(),
                budget,
                self.root.join("runtime-v1/host/fork-staging"),
                review.product.asset_bytes,
                SourceCaptureControl::default(),
                check_source,
            )
            .await?;
        ensure!(
            captured.source == review.source && captured.origin.catalog == review.origin.catalog,
            "ACP Fork source changed after review"
        );
        let entry = captured.product.entry();
        let original = entry
            .execution
            .as_ref()
            .context("ACP Fork source has no execution binding")?;
        if let Some(root) = original.authority.filesystem_root() {
            ensure!(
                cwd.starts_with(root),
                "ACP Fork destination is outside the original filesystem scope"
            );
        }
        let SessionConfiguration::Atman(source_config) = &captured.origin.configuration else {
            bail!("ACP Fork source has no Atman configuration");
        };
        let config = ConfigHub::from_source(source_config)?;
        let project = match captured
            .origin
            .flow_project
            .as_ref()
            .filter(|project| project.root() == cwd.as_path())
        {
            Some(project) => project.clone(),
            None => ProjectContext::resolve(&config, &cwd, &self.root)?,
        };
        let request_id = Uuid::now_v7();
        let operation = ForkOperation::new(&self.root, OPERATOR, request_id)?;
        let destination = operation.destination();
        let descriptor = SessionDescriptor {
            id: destination.session_id.0,
            title: "Forked session".into(),
            project: Some(project),
            configuration: captured.origin.configuration.clone(),
        };
        let prepared = prepare_conversation_entry(
            &config,
            &descriptor,
            descriptor.project.as_ref(),
            Some(entry.descriptor.entry()?),
            false,
            Some(&cwd),
        )?;
        let mut authority = original
            .authority
            .for_child(&prepared.authority, prepared.authority.shell, None)
            .map_err(anyhow::Error::msg)?;
        authority.workspace_root = Some(cwd.clone());
        ensure!(
            directory(&cwd).await? == cwd,
            "ACP Fork working directory has changed"
        );
        let plan = ForkImportPlan::from_retained_snapshot(
            request_id,
            destination.clone(),
            descriptor.project.clone(),
            cwd.clone(),
            captured.product.snapshot(),
        )?;
        let request_digest = blake3::hash(&serde_json::to_vec(&(
            &boundary,
            &review.source,
            &review.origin.catalog,
            &descriptor,
            &cwd,
        ))?)
        .to_hex()
        .to_string();
        let guard = operation.try_lock().await?;
        let _guard = guard
            .accept(ForkConfirmation {
                request_digest,
                source: flow,
                descriptor: descriptor.clone(),
                working_directory: cwd.clone(),
            })
            .await?;
        let prompts = disconnected_prompts();
        let executors = self.executors(client_mcp);
        execution::executor(&executors, &config, descriptor.project.as_ref(), &prompts).await?;
        let owner = destination_host
            .create_session(&self.root, descriptor.clone())
            .await?;
        execution::configure(&owner, &executors, &config, &prompts)?;

        let expected_entry = FlowDescriptor {
            address: destination.clone(),
            creation_request: request_id,
            content: entry.descriptor.content.clone(),
            created_by: None,
        };
        let user_routes = original.user_routes;
        destination_host
            .publish_fork_import_from(
                source_host,
                ForkPublicationRequest {
                    expected_source_catalog: review.origin.catalog,
                    captured,
                    plan,
                    input: LaunchInput {
                        name: None,
                        display_label: None,
                        scope: None,
                        workspace: None,
                        initial_goal: None,
                        request: EntryRequest {
                            request_id,
                            sender: operation.sender(),
                            recipient: destination.clone(),
                            arguments: Default::default(),
                            invocation: Default::default(),
                            start: EntryStart::Waiting,
                        },
                        inherited_context: Vec::new(),
                        inherited_outputs: Vec::new(),
                        continued_from: None,
                        result_route: None,
                        execution: Some(EntryBinding {
                            user_routes,
                            session_start: false,
                            first_turn: atman_rt::TurnId(destination.instance_id.0),
                            first_run: atman_rt::RunId(destination.instance_id.0),
                            authority,
                        }),
                    },
                },
                move |entry, _| {
                    if entry == &expected_entry {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                },
            )
            .await?;
        ensure!(
            matches!(
                operation.observe().await?,
                ForkOperationStatus::Ready { .. }
            ),
            "ACP Fork publication is pending reconciliation"
        );
        self.mark_session(&destination).await?;
        self.attach(
            destination_host.clone(),
            permissions,
            prompts,
            destination.session_id.0,
            destination.instance_id,
            &cwd,
            executors,
        )
        .await
    }
}

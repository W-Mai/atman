use super::*;
use KnowledgeOrganizationAction as Action;
use KnowledgeOrganizationOutcome as Outcome;
use atman_runtime::memory::{
    organization::suggest_confession_organization, organization_review::Stage,
};

pub(in crate::flow_service) fn validate(
    request: &KnowledgeOrganizationRequest,
) -> Result<(), JsonRpcError> {
    let valid = match &request.action {
        Action::Inspect => true,
        Action::Generate { previous, request } => {
            !previous.is_nil() && !request.is_nil() && previous != request
        }
        Action::Cancel { revision } => !revision.is_nil(),
        Action::Apply {
            revision,
            except,
            ids,
        } => {
            !revision.is_nil()
                && (*except || !ids.is_empty())
                && ids.len() <= 500
                && ids.iter().all(|id| !id.is_nil())
                && ids.iter().collect::<std::collections::HashSet<_>>().len() == ids.len()
        }
    };
    if !valid
        || request.store.is_empty()
        || request.store.len() > 8192
        || request.query.len() > 1024
        || request.offset >= 500
    {
        return Err(JsonRpcError::invalid_params(
            "Invalid knowledge organization request",
        ));
    }
    Ok(())
}

pub(in crate::flow_service) async fn handle(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: KnowledgeOrganizationRequest,
) -> Result<Value> {
    let (session, worker) = interactions::loaded_flow(service, &request.flow)
        .context("The original Flow is unavailable")?;
    let owner = session.retain_operation().await?;
    let project = worker.project().await?.context("Project is unavailable")?;
    anyhow::ensure!(
        project.storage_root().to_str() == Some(&request.store),
        "Project changed. Reopen Knowledge."
    );
    let context = worker.context();
    match request.action {
        Action::Inspect => (),
        Action::Cancel { revision } => context.organization.cancel(&request.store, revision)?,
        action => {
            let descriptor = session.snapshot().await?.catalog.descriptor;
            let config = execution::config(&descriptor)?;
            let executor = service
                .executor(
                    state,
                    &descriptor,
                    Some(&project),
                    execution::launcher_home(state),
                )
                .await?;
            let store = crate::bootstrap::project_confessions(&project, &executor, &config);
            let ctx = context.clone();
            let host = service.host.retain_host_operation()?;
            anyhow::ensure!(!state.is_stopping(), "daemon is stopping");
            match action {
                Action::Generate {
                    previous,
                    request: id,
                } => {
                    if let Some((revision, cancel)) =
                        context.organization.begin(&request.store, previous, id)?
                    {
                        let shutdown = state.shutdown_signal();
                        tokio::spawn(atman_runtime::operator_work::background(async move {
                            let (_owner, _host) = (owner, host);
                            let run = suggest_confession_organization(
                                &executor,
                                &ctx,
                                &store,
                                |done, total| ctx.organization.progress(revision, done, total),
                            );
                            let result = tokio::select! {
                                biased;
                                _ = shutdown.cancelled() => None,
                                _ = cancel.cancelled() => None,
                                result = run => result.ok(),
                            };
                            ctx.organization.finish(revision, result);
                        }));
                    }
                }
                Action::Apply {
                    revision,
                    except,
                    ids,
                } => {
                    if let Some(changes) = context.organization.apply(
                        &request.store,
                        revision,
                        except,
                        ids.into_iter().map(MemoryId).collect(),
                    )? {
                        tokio::spawn(atman_runtime::operator_work::background(async move {
                            let (_owner, _host) = (owner, host);
                            let count = store.organize(changes).await.ok().map(|rows| rows.len());
                            ctx.organization.applied(revision, count);
                        }));
                    }
                }
                _ => unreachable!(),
            }
        }
    }
    let offset = request.offset;
    let query = request.query.trim().to_lowercase();
    let (revision, issued, outcome) = context.organization.inspect(&request.store, |record| {
        let outcome = match &record.stage {
            Stage::Idle => Outcome::Idle,
            Stage::Generating {
                completed, total, ..
            } => Outcome::Generating {
                completed: *completed,
                total: *total,
            },
            Stage::Review(proposals) => {
                let matching = proposals.iter().filter(|p| {
                    query.is_empty()
                        || [&p.category, &p.reason, &p.title]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&query))
                });
                Outcome::Review {
                    matches: matching.clone().count(),
                    total: proposals.len(),
                    rows: matching
                        .skip(offset)
                        .take(25)
                        .map(|p| KnowledgeProposal {
                            id: p.id.0,
                            title: p.title.clone(),
                            revision: p.base_revision,
                            category: p.category.clone(),
                            reason: p.reason.clone(),
                            related_ids: p.related_ids.iter().map(|id| id.0).collect(),
                        })
                        .collect(),
                }
            }
            Stage::Applying => Outcome::Applying,
            Stage::Applied(count) => Outcome::Applied { count: *count },
            Stage::Cancelled => Outcome::Cancelled,
            Stage::GenerationFailed => Outcome::GenerationFailed,
            Stage::ApplyFailed => Outcome::ApplyFailed,
        };
        (record.revision, record.request, outcome)
    })?;
    Ok(serde_json::to_value(KnowledgeOrganizationPage {
        request: issued,
        query: request.query,
        flow: request.flow,
        store: request.store,
        revision,
        offset,
        outcome,
    })?)
}

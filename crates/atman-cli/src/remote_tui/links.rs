//! Read original relation records through the configured Host.

use anyhow::{Context, Result};
use atman_proto::{
    directories::{FlowLink, LinkKind, LinkTarget, ReadLinks},
    flows::FlowAddress,
};
use atman_runtime::flow_runtime::catalog::SessionCatalog;
use atman_runtime::flow_store::{
    FlowRef,
    access::AccessTarget,
    relation::{FlowRelation, RelationKind},
};
use atman_tui::flow_hub::{
    FlowHubPage, LinkBatch, LinkHost, RelationProgress, RelationRange, RemoteLinksSource,
    SelectedLinksPage, SelectedLinksRequest,
};
use futures::StreamExt;
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn read(
    source: RemoteLinksSource,
    focus: Option<FlowRef>,
    range: RelationRange,
) -> Result<Box<FlowHubPage>> {
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &source.host.alias,
        Some(source.host.profile),
    )
    .await?;
    let (global, before) = match range {
        RelationRange::Session => (false, None),
        RelationRange::Catalog { before } => (true, before),
    };
    let page = client
        .links(ReadLinks {
            flow: source.flow.clone(),
            global,
            before,
        })
        .await?;
    let progress = if global {
        let errors = relation_errors(page.failures)?;
        Some(RelationProgress {
            scanned: page.inspected,
            total: page.total_sessions,
            next: page.next,
            errors,
        })
    } else {
        None
    };
    let scope = if global {
        "Host links"
    } else {
        "Session links"
    };
    let title = format!("{} / {scope}", source.host.alias);
    Ok(Box::new(FlowHubPage::Relations {
        session: source.flow.session_id.0,
        remote: Some(source),
        title,
        focus,
        relations: page.links.into_iter().map(project).collect(),
        range,
        progress,
    }))
}

pub(crate) async fn read_selected(
    request: SelectedLinksRequest,
    local: Option<&SessionCatalog>,
) -> Result<Box<FlowHubPage>> {
    let catalog = HostCatalog::load()?;
    let first = request.after.is_empty();
    let remote = if first {
        catalog
            .aliases()
            .filter(|alias| !request.hidden.contains(*alias))
            .map(|alias| (alias.to_owned(), None, None))
            .collect::<Vec<_>>()
    } else {
        request
            .after
            .iter()
            .filter_map(|(source, cursor)| match source {
                LinkHost::Remote(host) => {
                    Some((host.alias.to_string(), Some(host.profile), Some(*cursor)))
                }
                LinkHost::Local => None,
            })
            .collect()
    };
    let local_cursor = request
        .after
        .iter()
        .find_map(|(source, cursor)| (*source == LinkHost::Local).then_some(*cursor));
    let local_selected = !request.hidden.contains("local") && (first || local_cursor.is_some());
    let local = async {
        if !local_selected {
            return None;
        }
        Some(("local".into(), read_local(local, local_cursor).await))
    };
    let remote = futures::stream::iter(remote)
        .map(|(alias, profile, before)| {
            let catalog = &catalog;
            async move {
                let result = async {
                    let (client, host, _) = connect(catalog, &alias, profile).await?;
                    let page = client
                        .host_links(atman_proto::directories::ReadHostLinks { before })
                        .await?;
                    Ok(LinkBatch {
                        source: LinkHost::Remote(host),
                        relations: page.links.into_iter().map(project).collect(),
                        progress: RelationProgress {
                            scanned: page.inspected,
                            total: page.total_sessions,
                            next: page.next,
                            errors: relation_errors(page.failures)?,
                        },
                    })
                }
                .await;
                (alias, result)
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>();
    let (local, mut results) = tokio::join!(local, remote);
    results.extend(local);
    results.sort_by(|left, right| left.0.cmp(&right.0));
    let mut page = SelectedLinksPage {
        request,
        batches: Vec::new(),
        failures: Vec::new(),
    };
    for (alias, result) in results {
        match result {
            Ok(batch) => page.batches.push(batch),
            Err(error) => page.failures.push((alias, format!("{error:#}"))),
        }
    }
    Ok(Box::new(FlowHubPage::SelectedHostLinks(page)))
}

async fn read_local(catalog: Option<&SessionCatalog>, before: Option<Uuid>) -> Result<LinkBatch> {
    let local;
    let catalog = if let Some(catalog) = catalog {
        catalog
    } else {
        local = SessionCatalog::new(None, Some(atman_runtime::storage::data_dir()?));
        &local
    };
    let page = catalog.relation_page(before, 8, |_| Ok(true)).await?;
    let mut batch = LinkBatch {
        source: LinkHost::Local,
        relations: Vec::new(),
        progress: RelationProgress {
            scanned: page.sessions.len(),
            total: page.total,
            next: page.next,
            errors: Vec::new(),
        },
    };
    for session in page.sessions {
        match session.relations {
            Ok(relations) => batch.relations.extend(relations),
            Err(error) => batch.progress.errors.push((session.session_id, error)),
        }
    }
    Ok(batch)
}

fn relation_errors(failures: Vec<String>) -> Result<Vec<(Uuid, String)>> {
    failures
        .into_iter()
        .map(|error| {
            let (session, reason) = error
                .split_once(": ")
                .context("Host returned an invalid link directory error")?;
            Ok((session.parse()?, reason.to_owned()))
        })
        .collect()
}

fn core(flow: FlowAddress) -> FlowRef {
    FlowRef {
        session_id: flow.session_id.0.into(),
        instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
    }
}

fn project(link: FlowLink) -> FlowRelation {
    FlowRelation {
        source: core(link.source),
        target: match link.target {
            LinkTarget::Flow(flow) => AccessTarget::Flow(core(flow)),
            LinkTarget::Session(session) => AccessTarget::Session(session),
            LinkTarget::AllSessions => AccessTarget::AllSessions,
        },
        kind: match link.kind {
            LinkKind::Created => RelationKind::Created,
            LinkKind::Read => RelationKind::Read,
            LinkKind::Watch => RelationKind::Watch,
            LinkKind::Interject => RelationKind::Interject,
        },
        id: link.id,
        active: link.active,
    }
}

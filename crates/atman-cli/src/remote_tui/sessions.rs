use std::path::PathBuf;

use anyhow::Result;
use atman_client::HttpClient;
use atman_proto::{SessionId, SessionStatus, SessionSummary, responses::ReadHostSessions};
use atman_runtime::flow_runtime::catalog::SessionCatalog;
use atman_tui::{
    control::RemoteHost,
    flow_hub::{
        CatalogHost, FlowHubPage, SelectedSessionsPage, SelectedSessionsRequest, SessionDirectory,
        SessionRow,
    },
    project_hub::SessionTarget,
};
use futures::StreamExt;

use super::{HostCatalog, connect};

pub(crate) async fn read(host: RemoteHost, before: Option<SessionId>) -> Result<Box<FlowHubPage>> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let directory = remote_directory(&client, &host, before).await?;
    let title = format!("Sessions / {}", host.alias);
    Ok(Box::new(FlowHubPage::RemoteSessions {
        host,
        title,
        directory,
    }))
}

async fn remote_directory(
    client: &HttpClient,
    host: &RemoteHost,
    before: Option<SessionId>,
) -> Result<SessionDirectory> {
    let page = client
        .host_sessions(ReadHostSessions { before, limit: 20 })
        .await?;
    Ok(SessionDirectory {
        sessions: page
            .sessions
            .into_iter()
            .map(|row| remote_row(host, row))
            .collect(),
        next: page.next.map(|session| SessionTarget::Remote {
            host: host.clone(),
            session: session.0,
        }),
        total: page.total,
    })
}

pub(crate) async fn read_selected(
    request: SelectedSessionsRequest,
    local: Option<(&SessionCatalog, PathBuf)>,
) -> Result<Box<FlowHubPage>> {
    let catalog = HostCatalog::load()?;
    let remotes = match &request.after {
        Some(cursor) if cursor.remotes.is_empty() => Vec::new(),
        Some(cursor) => super::catalog_targets(&catalog, &request.hidden, &cursor.remotes),
        None => super::catalog_targets(&catalog, &request.hidden, &[]),
    };
    let before = request
        .after
        .as_ref()
        .and_then(|cursor| cursor.local.clone());
    let local_selected =
        !request.hidden.contains("local") && (request.after.is_none() || before.is_some());
    let local = async {
        if !local_selected {
            return None;
        }
        let result = async {
            let fallback;
            let (catalog, root) = match local {
                Some(local) => local,
                None => {
                    let root = atman_runtime::storage::data_dir()?;
                    fallback = SessionCatalog::new(None, Some(root.clone()));
                    (&fallback, root)
                }
            };
            let page = crate::peer_repl::directory::sessions(catalog, &root, before, 20).await?;
            Ok((CatalogHost::Local, page))
        }
        .await;
        Some(("local".to_owned(), result))
    };
    let remotes = futures::stream::iter(remotes)
        .map(|(alias, profile, before)| {
            let catalog = &catalog;
            async move {
                let result: Result<_> = async {
                    let (client, host, _) = connect(catalog, &alias, profile).await?;
                    let directory = remote_directory(&client, &host, before).await?;
                    Ok((CatalogHost::Remote(host), directory))
                }
                .await;
                (alias, result)
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>();
    let (local, mut results) = tokio::join!(local, remotes);
    results.extend(local);
    results.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let mut page = SelectedSessionsPage {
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
    Ok(Box::new(FlowHubPage::SelectedSessions(page)))
}

fn remote_row(host: &RemoteHost, row: SessionSummary) -> SessionRow {
    let status = match row.status {
        SessionStatus::Running => "Running",
        SessionStatus::Finished => "Finished",
        SessionStatus::Pending => "Pending",
        SessionStatus::Idle => "Idle",
        SessionStatus::Detached => "Detached",
        SessionStatus::Unavailable => "Unavailable",
    };
    let summary = row.persistent;
    let project = row.project_root.as_deref().unwrap_or("No project");
    let detail = summary
        .as_ref()
        .and_then(|summary| summary.unavailable.clone())
        .unwrap_or_else(|| {
            let flows = summary
                .and_then(|value| value.flow_count)
                .map_or_else(|| "?".into(), |flows| flows.to_string());
            format!("{} · {status} · {flows} flows · {project}", row.id.0)
        });
    SessionRow {
        target: SessionTarget::Remote {
            host: host.clone(),
            session: row.id.0,
        },
        title: row.title,
        detail,
        cleanup_pending: false,
    }
}

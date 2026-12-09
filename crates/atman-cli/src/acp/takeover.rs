//! Transparent editor stdio bridge to the Session's authenticated host.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use atman_daemon::{config::DaemonConfig, host_directory, host_gateway::GENERATION_HEADER};
use futures::AsyncWriteExt;
use reqwest::header::{CONNECTION, UPGRADE};
use serde::{Deserialize, Serialize};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;

use crate::host_catalog::HostCatalog;

pub(crate) const PATH: &str = "/native/acp";
pub(crate) const PROTOCOL: &str = "atman-acp";

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct AttachTarget {
    pub session: Uuid,
    pub flow: Option<Uuid>,
}

pub(crate) async fn connect_native(root: &Path, target: AttachTarget) -> Result<()> {
    validate_target(target)?;
    let root = root.to_owned();
    let (record, config) = tokio::task::spawn_blocking(move || -> Result<_> {
        let records = host_directory::discover(&root)?;
        let mut owners = records
            .into_iter()
            .filter(|record| record.sessions.contains(&target.session));
        let record = owners
            .next()
            .context("No running host owns the selected Session")?;
        ensure!(
            owners.next().is_none(),
            "Multiple hosts claim the selected Session"
        );
        Ok((
            record,
            DaemonConfig::load_or_init(&atman_daemon::config::default_config_path()?)?,
        ))
    })
    .await??;
    let url = reqwest::Url::parse(&format!("http://{}{PATH}", record.endpoint))?;
    let client = atman_runtime::tls::client_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()?;
    connect(
        client,
        url,
        &config.auth_token,
        &record.generation.to_string(),
        target,
    )
    .await
}

pub(crate) async fn connect_configured(name: &str, target: AttachTarget) -> Result<()> {
    validate_target(target)?;
    let connection = HostCatalog::load()?.connect(name).await?;
    let description = connection.rpc.describe_host().await?;
    let url = connection.endpoint.join(PATH.trim_start_matches('/'))?;
    connect(
        connection.transport,
        url,
        &connection.token,
        &description.generation,
        target,
    )
    .await
}

fn validate_target(target: AttachTarget) -> Result<()> {
    ensure!(
        !target.session.is_nil() && !target.flow.is_some_and(|id| id.is_nil()),
        "Session and Flow identities must not be nil"
    );
    Ok(())
}

async fn connect(
    client: reqwest::Client,
    mut url: reqwest::Url,
    token: &str,
    generation: &str,
    target: AttachTarget,
) -> Result<()> {
    url.query_pairs_mut()
        .append_pair("session", &target.session.to_string());
    if let Some(flow) = target.flow {
        url.query_pairs_mut().append_pair("flow", &flow.to_string());
    }
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .post(url)
            .bearer_auth(token)
            .header(GENERATION_HEADER, generation)
            .header(CONNECTION, "upgrade")
            .header(UPGRADE, PROTOCOL)
            .send(),
    )
    .await
    .context("Timed out opening the ACP transport")??;
    if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS {
        let (status, message) = upgrade_error(response).await;
        anyhow::bail!("ACP attach failed ({status}): {message}");
    }
    ensure!(
        response
            .headers()
            .get(GENERATION_HEADER)
            .and_then(|header| header.to_str().ok())
            == Some(generation)
            && response
                .headers()
                .get(UPGRADE)
                .and_then(|header| header.to_str().ok())
                == Some(PROTOCOL),
        "ACP transport identity changed"
    );
    let (read, write) = tokio::io::split(response.upgrade().await?);
    let incoming = async {
        let mut write = write.compat_write();
        futures::io::copy(blocking::Unblock::new(std::io::stdin()), &mut write).await?;
        write.close().await
    };
    let outgoing = async {
        let mut stdout = blocking::Unblock::new(std::io::stdout());
        let mut source = read.compat();
        // Each JSON-RPC frame must reach the editor without waiting for EOF.
        let mut buffer = [0; 8192];
        loop {
            let count = futures::AsyncReadExt::read(&mut source, &mut buffer).await?;
            if count == 0 {
                break;
            }
            stdout.write_all(&buffer[..count]).await?;
            stdout.flush().await?;
        }
        Ok::<_, std::io::Error>(())
    };
    tokio::pin!(outgoing);
    tokio::select! {
        result = incoming => { result?; outgoing.await?; }
        result = &mut outgoing => result?,
    }
    Ok(())
}

pub(crate) async fn upgrade_error(
    mut response: reqwest::Response,
) -> (reqwest::StatusCode, String) {
    let status = response.status();
    let chunk = tokio::time::timeout(Duration::from_secs(2), response.chunk()).await;
    let message = match chunk {
        Ok(Ok(Some(bytes))) => {
            String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned()
        }
        _ => String::new(),
    };
    (status, message)
}

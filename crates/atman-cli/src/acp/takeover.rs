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
    let owner = discover(root, target.session)
        .await?
        .context("No running host owns the selected Session")?;
    bridge(open(owner, target).await?).await
}

pub(super) async fn resume(
    state: &super::State,
    session: Uuid,
    cwd: &Path,
) -> Result<Option<reqwest::Upgraded>> {
    let Some(owner) = discover(&state.data_root, session).await? else {
        return Ok(None);
    };
    let flow = state.host.resume_entry(session, cwd).await?;
    let target = AttachTarget {
        session,
        flow: Some(flow),
    };
    validate_target(target)?;
    match open(owner, target).await {
        Ok(socket) => Ok(Some(socket)),
        Err(error) => {
            // A retiring listener may disappear before its registration. Only
            // fall back to normal exclusive acquisition after the lease is gone.
            if error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_connect)
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if discover(&state.data_root, session).await?.is_none() {
                    return Ok(None);
                }
            }
            Err(error)
        }
    }
}

struct Owner {
    record: host_directory::HostRecord,
    config: DaemonConfig,
}

async fn discover(root: &Path, id: Uuid) -> Result<Option<Owner>> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut owners = host_directory::discover(&root)?
            .into_iter()
            .filter(|record| record.sessions.contains(&id));
        let Some(record) = owners.next() else {
            return Ok(None);
        };
        ensure!(
            owners.next().is_none(),
            "Multiple hosts claim the selected Session"
        );
        let config = DaemonConfig::load_or_init(&atman_daemon::config::default_config_path()?)?;
        Ok(Some(Owner { record, config }))
    })
    .await?
}

async fn open(owner: Owner, target: AttachTarget) -> Result<reqwest::Upgraded> {
    let Owner { record, config } = owner;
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
    let socket = connect(
        connection.transport,
        url,
        &connection.token,
        &description.generation,
        target,
    )
    .await?;
    bridge(socket).await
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
) -> Result<reqwest::Upgraded> {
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
    Ok(response.upgrade().await?)
}

async fn bridge(socket: reqwest::Upgraded) -> Result<()> {
    let (read, write) = tokio::io::split(socket);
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

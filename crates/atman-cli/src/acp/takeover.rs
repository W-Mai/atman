//! Transparent editor stdio bridge to the Session's authenticated native host.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use atman_daemon::{
    config::DaemonConfig,
    host_directory::{self, HostRole},
    host_gateway::GENERATION_HEADER,
};
use futures::AsyncWriteExt;
use reqwest::header::{CONNECTION, UPGRADE};
use serde::Deserialize;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;

pub(crate) const PATH: &str = "/native/acp";
pub(crate) const PROTOCOL: &str = "atman-acp";

#[derive(Clone, Copy, Deserialize)]
pub(crate) struct AttachTarget {
    pub session: Uuid,
    pub flow: Option<Uuid>,
}

pub(crate) async fn connect_native(root: &Path, target: AttachTarget) -> Result<()> {
    ensure!(
        !target.session.is_nil() && !target.flow.is_some_and(|id| id.is_nil()),
        "Session and Flow identities must not be nil"
    );
    let root = root.to_owned();
    let (record, config) = tokio::task::spawn_blocking(move || -> Result<_> {
        let records = host_directory::discover(&root)?;
        let mut owners = records.into_iter().filter(|record| {
            record.role == HostRole::Tui && record.sessions.contains(&target.session)
        });
        let record = owners
            .next()
            .context("No native TUI host owns the selected Session")?;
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
    let mut url = reqwest::Url::parse(&format!("http://{}{PATH}", record.endpoint))?;
    url.query_pairs_mut()
        .append_pair("session", &target.session.to_string());
    if let Some(flow) = target.flow {
        url.query_pairs_mut().append_pair("flow", &flow.to_string());
    }
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(3))
        .build()?
        .post(url)
        .bearer_auth(config.auth_token)
        .header(GENERATION_HEADER, record.generation.to_string())
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, PROTOCOL)
        .send()
        .await?;
    if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS {
        let status = response.status();
        anyhow::bail!(
            "Native ACP attach failed ({status}): {}",
            response.text().await?
        );
    }
    ensure!(
        response
            .headers()
            .get(GENERATION_HEADER)
            .and_then(|header| header.to_str().ok())
            == Some(record.generation.to_string().as_str())
            && response
                .headers()
                .get(UPGRADE)
                .and_then(|header| header.to_str().ok())
                == Some(PROTOCOL),
        "Native ACP transport identity changed"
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

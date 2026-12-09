//! Optional direct HTTPS listener for operator access (`operator_remote.toml`).
//!
//! Strictly excludes `/internal/peer/*`, which remains loopback-only.

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use axum::Router;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::remote::tls::TlsListener;

pub const CONFIG_FILE: &str = "operator_remote.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorRemoteConfig {
    listen: SocketAddr,
    certificate: PathBuf,
    private_key: PathBuf,
}

pub(crate) struct OperatorTls {
    listen: SocketAddr,
    listener: TlsListener,
}

impl OperatorTls {
    pub(crate) async fn prepare(daemon_config: &Path) -> Result<Option<Self>> {
        let directory = daemon_config
            .parent()
            .context("daemon.toml has no parent directory")?;
        let path = directory.join(CONFIG_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
        };
        let config: OperatorRemoteConfig =
            toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        if config.listen.port() == 0 {
            bail!("{}: listen port must be non-zero", path.display());
        }
        let resolve = |p: &Path| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                directory.join(p)
            }
        };
        let cert = resolve(&config.certificate);
        let key = resolve(&config.private_key);
        let listener = TlsListener::bind(config.listen, &cert, &key)
            .await
            .with_context(|| format!("prepare operator HTTPS listener from {}", path.display()))?;
        Ok(Some(Self {
            listen: config.listen,
            listener,
        }))
    }

    pub(crate) fn listen_addr(&self) -> SocketAddr {
        self.listen
    }

    pub(crate) async fn serve(self, router: Router, shutdown: CancellationToken) -> Result<()> {
        crate::http::serve(self.listener, router, shutdown)
            .await
            .map_err(anyhow::Error::from)
    }
}

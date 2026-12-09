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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    #[tokio::test]
    async fn prepare_skips_when_absent_and_validates_config() {
        let dir = tempfile::tempdir().unwrap();
        let daemon_cfg = dir.path().join("daemon.toml");
        assert!(OperatorTls::prepare(&daemon_cfg).await.unwrap().is_none());

        let remote_cfg = dir.path().join(CONFIG_FILE);
        std::fs::write(
            &remote_cfg,
            "listen = \"127.0.0.1:0\"\ncertificate = \"cert.pem\"\nprivate_key = \"key.pem\"\n",
        )
        .unwrap();
        let err = OperatorTls::prepare(&daemon_cfg).await.err().unwrap();
        assert!(err.to_string().contains("non-zero"));

        std::fs::write(
            &remote_cfg,
            "listen = \"127.0.0.1:8443\"\ncertificate = \"cert.pem\"\nprivate_key = \"key.pem\"\nunknown = true\n",
        )
        .unwrap();
        let err = OperatorTls::prepare(&daemon_cfg).await.err().unwrap();
        assert!(err.to_string().contains("parse"));
    }

    #[tokio::test]
    async fn remote_operator_router_excludes_internal_peer_routes() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::http::HttpState {
            daemon: Arc::new(crate::DaemonState::new(dir.path().to_path_buf())),
            auth_token: "operator-tls-test-token".into(),
        });
        let app = crate::http::remote_operator_router(state, Router::new());

        // Public web shell is mounted.
        let index = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(index.status(), StatusCode::OK);

        // Loopback-only internal peer transport endpoints must NOT be mounted on remote TLS router.
        for path in ["/internal/peer/handshake", "/internal/peer/call"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{path} must not be exposed on remote operator router"
            );
        }
    }
}

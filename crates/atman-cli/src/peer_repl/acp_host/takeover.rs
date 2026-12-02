//! Bind the ACP transport to exactly one Session on the original native host.

use std::{collections::HashSet, sync::Mutex as SyncMutex, time::Duration};

use agent_client_protocol::ByteStreams;
use atman_daemon::{host_gateway::GENERATION_HEADER, http::HttpState};
use axum::{
    extract::{Query, Request},
    http::{
        StatusCode,
        header::{CONNECTION, UPGRADE},
    },
    response::{IntoResponse, Response},
    routing::post,
};
use tokio_util::{
    compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt},
    task::TaskTracker,
};

use super::*;
use crate::acp::{
    AttachTarget,
    takeover::{PATH, PROTOCOL},
};

#[derive(Clone)]
pub(in crate::peer_repl) struct Takeover {
    root: PathBuf,
    host: RuntimeHost,
    scopes: Arc<Mutex<HashMap<Uuid, Attachment>>>,
    leased: Arc<SyncMutex<HashSet<Uuid>>>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Takeover {
    pub(in crate::peer_repl) fn new(
        root: PathBuf,
        host: RuntimeHost,
        scopes: Arc<Mutex<HashMap<Uuid, Attachment>>>,
    ) -> Self {
        Self {
            root,
            host,
            scopes,
            leased: Default::default(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }
    }

    pub(in crate::peer_repl) fn router(&self) -> axum::Router<Arc<HttpState>> {
        let service = self.clone();
        axum::Router::new().route(
            PATH,
            post(move |target, request| async move { service.accept(target, request).await }),
        )
    }

    pub(in crate::peer_repl) fn retire(&self) {
        self.stop.cancel();
    }

    pub(in crate::peer_repl) async fn shutdown(self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    async fn accept(self, Query(target): Query<AttachTarget>, mut request: Request) -> Response {
        if self.stop.is_cancelled() {
            return (StatusCode::SERVICE_UNAVAILABLE, "native host is retiring").into_response();
        }
        // This handler is inside the native operator bearer middleware. Require the exact
        // advertised generation and the dedicated transport before looking up a Session.
        let generation = self.host.generation().to_string();
        let headers = request.headers();
        if headers
            .get(GENERATION_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(&generation)
            || headers.get(UPGRADE).and_then(|value| value.to_str().ok()) != Some(PROTOCOL)
            || request
                .extensions()
                .get::<hyper::upgrade::OnUpgrade>()
                .is_none()
        {
            return (
                StatusCode::BAD_REQUEST,
                "native ACP upgrade requires the host generation",
            )
                .into_response();
        }
        let Some(lease) = EditorLease::try_acquire(self.leased.clone(), target.session) else {
            return (
                StatusCode::CONFLICT,
                "an ACP editor already holds this Session",
            )
                .into_response();
        };
        let acquired = async {
            let owner = self.host.session(target.session)?;
            let operation = owner.retain_operation().await?;
            let attachment = self
                .scopes
                .lock()
                .await
                .get(&target.session)
                .cloned()
                .filter(|source| source.session.same_owner(&owner))
                .context("The selected Session has no native TUI attachment")?;
            let session = Session::from_native(attachment, target.flow).await?;
            Result::<_>::Ok((operation, session))
        }
        .await;
        let (operation, session) = match acquired {
            Ok(value) => value,
            Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
        };

        let upgrade = hyper::upgrade::on(&mut request);
        let host = Host::with_native(&self.root, session);
        let task = self.clone();
        self.tasks.spawn(async move {
            let (_lease, _operation) = (lease, operation);
            let upgraded = tokio::select! {
                _ = task.stop.cancelled() => return,
                upgraded = tokio::time::timeout(Duration::from_secs(5), upgrade) => upgraded,
            };
            let Ok(Ok(stream)) = upgraded else {
                return;
            };
            let (read, write) = tokio::io::split(hyper_util::rt::TokioIo::new(stream));
            let stream = ByteStreams::new(write.compat_write(), read.compat());
            if let Err(error) = crate::acp::run_connected(&task.root, host, stream, task.stop).await
            {
                atman_runtime::notify!(warn, "Native ACP attachment retired: {error}");
            }
        });
        (
            StatusCode::SWITCHING_PROTOCOLS,
            [(CONNECTION, "upgrade"), (UPGRADE, PROTOCOL)],
            "",
        )
            .into_response()
    }
}

struct EditorLease {
    session: Uuid,
    owners: Arc<SyncMutex<HashSet<Uuid>>>,
}

impl EditorLease {
    fn try_acquire(owners: Arc<SyncMutex<HashSet<Uuid>>>, session: Uuid) -> Option<Self> {
        if !owners.lock().unwrap().insert(session) {
            return None;
        }
        Some(Self { session, owners })
    }
}

impl Drop for EditorLease {
    fn drop(&mut self) {
        self.owners.lock().unwrap().remove(&self.session);
    }
}

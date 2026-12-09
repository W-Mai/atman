//! Bind the ACP transport to one Session on its original host.

use std::{collections::HashSet, sync::Mutex as SyncMutex, time::Duration};

use agent_client_protocol::ByteStreams;
use atman_daemon::{
    host_gateway::{FORWARDED_HEADER, GENERATION_HEADER},
    http::HttpState,
};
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
    source: Source,
    generation: String,
    leased: Arc<SyncMutex<HashSet<Uuid>>>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

#[derive(Clone)]
enum Source {
    Native(Arc<Mutex<HashMap<Uuid, Attachment>>>),
    Daemon(std::sync::Weak<atman_daemon::DaemonState>),
}

pub(crate) fn daemon_routes(
    state: &Arc<atman_daemon::DaemonState>,
) -> axum::Router<Arc<HttpState>> {
    Takeover {
        root: state.data_dir().to_owned(),
        host: state.runtime_host(),
        source: Source::Daemon(Arc::downgrade(state)),
        generation: state.daemon_generation().to_owned(),
        leased: Default::default(),
        stop: state.shutdown_signal(),
        tasks: TaskTracker::new(),
    }
    .router()
}

impl Takeover {
    pub(in crate::peer_repl) fn new(
        root: PathBuf,
        host: RuntimeHost,
        scopes: Arc<Mutex<HashMap<Uuid, Attachment>>>,
    ) -> Self {
        Self {
            root,
            generation: host.generation().to_string(),
            host,
            source: Source::Native(scopes),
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
            return (StatusCode::SERVICE_UNAVAILABLE, "ACP host is retiring").into_response();
        }
        // This handler is inside the operator bearer middleware. Require the exact
        // advertised generation and the dedicated transport before looking up a Session.
        let headers = request.headers();
        if headers
            .get(GENERATION_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(self.generation.as_str())
        {
            return (
                StatusCode::BAD_REQUEST,
                "ACP upgrade requires the host generation",
            )
                .into_response();
        }
        if headers.get(UPGRADE).and_then(|value| value.to_str().ok()) != Some(PROTOCOL) {
            return (
                StatusCode::BAD_REQUEST,
                "ACP upgrade requires Upgrade: atman-acp",
            )
                .into_response();
        }
        if request
            .extensions()
            .get::<hyper::upgrade::OnUpgrade>()
            .is_none()
        {
            return (
                StatusCode::BAD_REQUEST,
                "ACP upgrade was not negotiated; ensure proxies forward Upgrade: atman-acp",
            )
                .into_response();
        }
        if let Source::Daemon(state) = &self.source
            && !self.host.sessions().contains(&target.session)
            && !headers.contains_key(FORWARDED_HEADER)
        {
            let Some(state) = state.upgrade() else {
                return (StatusCode::SERVICE_UNAVAILABLE, "ACP host is retiring").into_response();
            };
            return self.forward(&state, target, request).await;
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
            let session = match &self.source {
                Source::Native(scopes) => {
                    let attachment = scopes
                        .lock()
                        .await
                        .get(&target.session)
                        .cloned()
                        .filter(|source| source.session.same_owner(&owner))
                        .context("The selected Session has no native TUI attachment")?;
                    Session::from_native(attachment, target.flow).await?
                }
                Source::Daemon(state) => {
                    let state = state.upgrade().context("The selected daemon has retired")?;
                    let attachment = state.borrow_operator_session(owner, target.flow).await?;
                    Session::from_daemon(attachment).await?
                }
            };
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
                atman_runtime::notify!(warn, "Borrowed ACP attachment retired: {error}");
            }
        });
        switching_protocols()
    }

    async fn forward(
        self,
        state: &Arc<atman_daemon::DaemonState>,
        target: AttachTarget,
        mut request: Request,
    ) -> Response {
        let response = match state
            .forward_operator_upgrade(target.session, PATH, PROTOCOL, &target)
            .await
        {
            Ok(Some(response)) => response,
            Ok(None) => {
                return (
                    StatusCode::CONFLICT,
                    "No running host owns the selected Session",
                )
                    .into_response();
            }
            Err(error) => return error.into_response(),
        };
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return crate::acp::takeover::upgrade_error(response)
                .await
                .into_response();
        }
        let Ok(mut owner) = response.upgrade().await else {
            return (StatusCode::BAD_GATEWAY, "ACP owner upgrade failed").into_response();
        };
        let upgrade = hyper::upgrade::on(&mut request);
        let stop = self.stop;
        self.tasks.spawn(async move {
            let upgraded = tokio::select! {
                _ = stop.cancelled() => return,
                upgraded = tokio::time::timeout(Duration::from_secs(5), upgrade) => upgraded,
            };
            let Ok(Ok(client)) = upgraded else {
                return;
            };
            let mut client = hyper_util::rt::TokioIo::new(client);
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = tokio::io::copy_bidirectional(&mut client, &mut owner) => {},
            }
        });
        switching_protocols()
    }
}

fn switching_protocols() -> Response {
    (
        StatusCode::SWITCHING_PROTOCOLS,
        [(CONNECTION, "upgrade"), (UPGRADE, PROTOCOL)],
        "",
    )
        .into_response()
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

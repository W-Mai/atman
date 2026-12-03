//! A pending browser sign-in belongs to the Flow that opened the loopback callback.
use super::*;
use atman_proto::providers::{
    ProviderLoginAttempt, ProviderLoginReceipt, ProviderLoginSource, ProviderLoginState as Stage,
    StartProviderLogin,
};
use atman_runtime::{oauth_login::PreparedLogin, providers::codex::CodexProvider};
use futures::FutureExt;
use std::time::{Duration, Instant};

mod relay;
pub(crate) use relay::{HostLogins, host_login};

pub(super) fn source(source: &ProviderLoginSource) -> Result<(Uuid, Option<Uuid>), JsonRpcError> {
    if source.scope.len() != 64 || !source.scope.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(JsonRpcError::invalid_params(
            "Invalid sign-in configuration",
        ));
    }
    Ok((source.flow.session_id.0, Some(source.flow.instance_id)))
}

struct Entry {
    flow: FlowAddress,
    scope: String,
    attempt: ProviderLoginAttempt,
    ended: Option<Instant>,
}
impl Entry {
    fn belongs(&self, source: &ProviderLoginSource) -> bool {
        self.flow == source.flow && self.scope == source.scope
    }
}
#[derive(Default)]
pub(super) struct Logins(Vec<Entry>);
impl Logins {
    fn prune(&mut self) {
        self.0.retain(|e| {
            e.ended
                .is_none_or(|end| end.elapsed() < Duration::from_secs(300))
        });
    }
    fn update(&mut self, id: Uuid, stage: Stage, ended: Option<Instant>) {
        if let Some(entry) = self.0.iter_mut().find(|e| e.attempt.request_id == id) {
            entry.attempt.status = stage;
            entry.ended = ended;
        }
    }
}

pub(super) async fn status(service: &SessionService, source: ProviderLoginSource) -> Result<Value> {
    let (_, scope, _) = config_scope(service, &source.flow).await?;
    anyhow::ensure!(scope == source.scope, "Configuration source changed");
    let mut book = service
        .provider_logins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    book.prune();
    let attempt = book
        .0
        .iter()
        .rev()
        .find(|e| e.belongs(&source))
        .map(|e| e.attempt.clone());
    Ok(serde_json::to_value(ProviderLoginReceipt {
        source,
        attempt,
    })?)
}

pub(super) async fn start(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: StartProviderLogin,
) -> Result<Value> {
    let StartProviderLogin {
        source,
        request_id,
        name,
    } = request;
    let owner = service
        .session(source.flow.session_id.0)?
        .retain_operation()
        .await?;
    let lifecycle = providers::lifecycle(state, service, &source.flow, &source.scope).await?;
    let receipts = service.provider_logins.clone();
    let mut book = receipts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    book.prune();
    if let Some(entry) = book.0.iter().find(|e| e.attempt.request_id == request_id) {
        anyhow::ensure!(
            entry.belongs(&source) && entry.attempt.name == name,
            "Sign-in request belongs to another selection"
        );
        return Ok(serde_json::to_value(ProviderLoginReceipt {
            source,
            attempt: Some(entry.attempt.clone()),
        })?);
    }
    anyhow::ensure!(
        book.0.iter().all(|e| e.ended.is_some()),
        "A sign-in is already waiting on this host"
    );
    anyhow::ensure!(book.0.len() < 64, "Too many recent sign-in requests");
    let on_exchange = receipts.clone();
    let login = PreparedLogin::new::<CodexProvider>(lifecycle, name.clone(), move || {
        on_exchange
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update(request_id, Stage::Exchanging, None);
    })
    .context("The local sign-in callback is unavailable")?;
    let attempt = ProviderLoginAttempt {
        request_id,
        name,
        status: Stage::Waiting {
            authorization_url: login.url.clone(),
        },
    };
    book.0.push(Entry {
        flow: source.flow.clone(),
        scope: source.scope.clone(),
        attempt: attempt.clone(),
        ended: None,
    });
    drop(book);
    let shutdown = state.shutdown_signal();
    tokio::spawn(async move {
        let _owner = owner;
        let stage = tokio::select! {
            biased;
            outcome = std::panic::AssertUnwindSafe(login.finish()).catch_unwind() => match outcome {
                Ok(Ok((provider,delta))) => Stage::Installed{provider_id:provider.id,models:delta.total},
                _ => Stage::Failed,
            },
            _ = shutdown.cancelled() => Stage::Failed,
        };
        receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update(request_id, stage, Some(Instant::now()));
    });
    Ok(serde_json::to_value(ProviderLoginReceipt {
        source,
        attempt: Some(attempt),
    })?)
}

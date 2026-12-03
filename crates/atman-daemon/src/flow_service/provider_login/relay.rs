use super::*;
use atman_proto::providers::{
    HostProviderLoginAction as Action, HostProviderLoginReceipt, HostProviderLoginRequest,
    HostProviderLoginState as Status,
};
use atman_runtime::oauth_login::PreparedRelayLogin;

const ATTEMPT_AGE: Duration = Duration::from_secs(300);

struct HostAttempt {
    scope: String,
    name: String,
    status: Status,
    relay: Option<PreparedRelayLogin>,
    changed: Instant,
}

#[derive(Default)]
pub(crate) struct HostLogins(std::collections::HashMap<Uuid, HostAttempt>);

impl HostLogins {
    fn prune(&mut self) {
        self.0.retain(|_, attempt| {
            matches!(attempt.status, Status::Exchanging) || attempt.changed.elapsed() < ATTEMPT_AGE
        });
    }
}

pub(crate) async fn host_login(
    state: Arc<DaemonState>,
    request: HostProviderLoginRequest,
) -> Result<HostProviderLoginReceipt> {
    let HostProviderLoginRequest {
        scope,
        request_id,
        action,
    } = request;
    anyhow::ensure!(!request_id.is_nil(), "Invalid sign-in request");
    anyhow::ensure!(
        scope.len() == 64 && scope.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid sign-in configuration"
    );
    anyhow::ensure!(!state.is_stopping(), "Host is stopping");
    let owner = state.clone();
    let config_dir = state
        .launcher()
        .and_then(|launcher| launcher.config_dir.clone());
    let lifecycle =
        tokio::task::spawn_blocking(move || owner.provider_lifecycle_for(config_dir.as_deref()))
            .await??;
    anyhow::ensure!(
        config_binding(lifecycle.config_hub())? == scope,
        "Configuration source changed"
    );
    let receipts = state.host_provider_logins.clone();
    let mut book = receipts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    book.prune();
    if let Some(attempt) = book.0.get(&request_id) {
        anyhow::ensure!(
            attempt.scope == scope,
            "Sign-in request belongs to another configuration"
        );
    }
    let mut completion = None;
    let status = match action {
        Action::Start { name } => {
            let name = name.trim();
            anyhow::ensure!(
                !name.is_empty() && name.len() <= 120 && name.chars().all(|c| !c.is_control()),
                "Invalid sign-in account name"
            );
            if let Some(attempt) = book.0.get(&request_id) {
                anyhow::ensure!(
                    attempt.name == name,
                    "Sign-in request belongs to another account"
                );
                attempt.status.clone()
            } else {
                anyhow::ensure!(book.0.len() < 64, "Too many recent sign-in attempts");
                anyhow::ensure!(
                    book.0.values().all(|attempt| attempt.scope != scope
                        || !matches!(attempt.status, Status::Waiting { .. } | Status::Exchanging)),
                    "A sign-in is already in progress for this Host"
                );
                let relay = PreparedRelayLogin::new::<CodexProvider>(lifecycle, name.into());
                let status = Status::Waiting {
                    authorization_url: relay.url.clone(),
                };
                book.0.insert(
                    request_id,
                    HostAttempt {
                        scope: scope.clone(),
                        name: name.into(),
                        status: status.clone(),
                        relay: Some(relay),
                        changed: Instant::now(),
                    },
                );
                status
            }
        }
        Action::Status => book
            .0
            .get(&request_id)
            .map_or(Status::Unseen, |entry| entry.status.clone()),
        Action::Cancel => {
            if let Some(attempt) = book.0.get_mut(&request_id) {
                if matches!(attempt.status, Status::Waiting { .. }) {
                    attempt.status = Status::Cancelled;
                    attempt.relay = None;
                    attempt.changed = Instant::now();
                }
                attempt.status.clone()
            } else {
                Status::Unseen
            }
        }
        Action::Complete { code, state } => {
            anyhow::ensure!(
                !code.is_empty() && code.len() <= 4096 && code.chars().all(|c| !c.is_control()),
                "Invalid authorization code"
            );
            let attempt = book
                .0
                .get_mut(&request_id)
                .context("Sign-in attempt expired")?;
            if let Some(relay) = &attempt.relay {
                anyhow::ensure!(relay.state == state, "Invalid authorization state");
                completion = attempt.relay.take().map(|relay| (relay, code));
                attempt.status = Status::Exchanging;
                attempt.changed = Instant::now();
            }
            attempt.status.clone()
        }
    };
    drop(book);
    if let Some((relay, code)) = completion {
        let shutdown = state.shutdown_signal();
        tokio::spawn(async move {
            let status = tokio::select! {
                biased;
                outcome = std::panic::AssertUnwindSafe(relay.finish(code)).catch_unwind() => match outcome {
                    Ok(Ok((provider, delta))) => Status::Installed { provider_id: provider.id, models: delta.total },
                    _ => Status::Failed,
                },
                _ = shutdown.cancelled() => Status::Failed,
            };
            let mut book = receipts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(attempt) = book.0.get_mut(&request_id) {
                attempt.status = status;
                attempt.changed = Instant::now();
            }
        });
    }
    Ok(HostProviderLoginReceipt {
        scope,
        request_id,
        status,
    })
}

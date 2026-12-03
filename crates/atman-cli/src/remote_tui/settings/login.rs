use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::{
    hosts::HostSettingsPage,
    providers::{
        HostProviderLoginAction as Login, HostProviderLoginRequest, HostProviderLoginState as Stage,
    },
};
use atman_runtime::{
    oauth_login::PreparedRelayLogin,
    oauth_server::{bind_oauth_callback_listener, capture_oauth_callback_on_listener},
    providers::codex::{CodexProvider, relay_authorization_state},
};
use atman_tui::{
    control::ControlReplies,
    flow_hub::{FlowHubPage, SettingsHost, SettingsPage, StartHostLogin},
};
use tokio::net::TcpListener;
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn start_login(
    request: StartHostLogin,
    id: Uuid,
    replies: ControlReplies,
) -> Result<Box<FlowHubPage>> {
    let listener = bind_oauth_callback_listener(1455)?;
    let source = &request.source;
    let page = match &source.host {
        SettingsHost::Local => {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            let observed =
                atman_daemon::read_host_settings(hub.clone(), source.read.clone()).await?;
            ensure!(
                matches!(observed, HostSettingsPage::Providers { catalog } if catalog.scope == source.scope),
                "Configuration source changed"
            );
            let lifecycle = tokio::task::spawn_blocking(move || -> Result<_> {
                let providers =
                    atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone());
                Ok(atman_runtime::ProviderLifecycle::new(hub, providers)?)
            })
            .await??;
            let hub = lifecycle.config_hub().clone();
            let relay = PreparedRelayLogin::new::<CodexProvider>(lifecycle, request.name.clone());
            let url = relay.url.clone();
            let state = relay.state.clone();
            browser_exchange(
                listener,
                url,
                state,
                &request,
                &replies,
                move |code| async move {
                    relay
                        .finish(code)
                        .await
                        .map(|_| ())
                        .map_err(|_| anyhow::anyhow!("Could not complete this account sign-in"))
                },
            )
            .await?;
            atman_daemon::read_host_settings(hub, source.read.clone()).await?
        }
        SettingsHost::Remote(host) => {
            let (client, _, _) =
                connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
            remote_login(&client, listener, &request, id, &replies).await?;
            client.host_settings(source.read.clone()).await?
        }
    };
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: source.host.clone(),
        request: source.read.clone(),
        page,
    })))
}

async fn remote_login(
    client: &HttpClient,
    listener: TcpListener,
    request: &StartHostLogin,
    id: Uuid,
    replies: &ControlReplies,
) -> Result<()> {
    let source = &request.source;
    let start = HostProviderLoginRequest {
        scope: source.scope.clone(),
        request_id: id,
        action: Login::Start {
            name: request.name.clone(),
        },
    };
    let result = async {
        let receipt = match client.host_provider_login(&start).await {
            Ok(receipt) => receipt,
            Err(atman_client::ClientError::Transport(_)) => {
                client
                    .host_provider_login(&HostProviderLoginRequest {
                        action: Login::Status,
                        scope: source.scope.clone(),
                        request_id: id,
                    })
                    .await?
            }
            Err(error) => return Err(error.into()),
        };
        let Stage::Waiting { authorization_url } = receipt.status else {
            bail!("Host did not prepare browser sign-in");
        };
        let expected = relay_authorization_state(&authorization_url)
            .context("Host returned an invalid sign-in destination")?;
        let (client, scope, state) = (client.clone(), source.scope.clone(), expected.clone());
        browser_exchange(
            listener,
            authorization_url,
            expected,
            request,
            replies,
            move |code| async move { complete_remote(&client, scope, state, id, code).await },
        )
        .await
    }
    .await;
    if result.is_err() {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            client.host_provider_login(&HostProviderLoginRequest {
                scope: source.scope.clone(),
                request_id: id,
                action: Login::Cancel,
            }),
        )
        .await;
    }
    result
}

async fn complete_remote(
    client: &HttpClient,
    scope: String,
    state: String,
    id: Uuid,
    code: String,
) -> Result<()> {
    let complete = HostProviderLoginRequest {
        scope: scope.clone(),
        request_id: id,
        action: Login::Complete { code, state },
    };
    let inspect = HostProviderLoginRequest {
        scope,
        request_id: id,
        action: Login::Status,
    };
    let mut receipt = match client.host_provider_login(&complete).await {
        Ok(receipt) => receipt,
        Err(atman_client::ClientError::Transport(_)) => {
            let observed = client.host_provider_login(&inspect).await?;
            if matches!(observed.status, Stage::Waiting { .. }) {
                client.host_provider_login(&complete).await?
            } else {
                observed
            }
        }
        Err(error) => return Err(error.into()),
    };
    loop {
        match receipt.status {
            Stage::Installed { .. } => return Ok(()),
            Stage::Exchanging => tokio::time::sleep(Duration::from_millis(300)).await,
            _ => bail!("Host did not install the account"),
        }
        receipt = client.host_provider_login(&inspect).await?;
    }
}

async fn browser_exchange<F, Fut>(
    listener: TcpListener,
    url: String,
    state: String,
    request: &StartHostLogin,
    replies: &ControlReplies,
    exchange: F,
) -> Result<()>
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    ensure!(!request.cancel.is_cancelled(), "Sign-in cancelled");
    tokio::task::spawn_blocking(move || crate::oauth_login::open_authorization_page(&url))
        .await?
        .map_err(|_| anyhow::anyhow!("Could not open the sign-in page"))?;
    const WAITING: u8 = 0;
    const EXCHANGING: u8 = 1;
    const CANCELLED: u8 = 2;
    let phase = Arc::new(AtomicU8::new(WAITING));
    let callback_phase = phase.clone();
    let publication = replies.clone();
    let (result, mut observed) = tokio::sync::oneshot::channel();
    let callback = capture_oauth_callback_on_listener(
        listener,
        state,
        move |code| async move {
            if callback_phase
                .compare_exchange(WAITING, EXCHANGING, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err("Sign-in cancelled".to_owned());
            }
            let Some(_publication) = publication.begin_publication() else {
                return Err("The workspace closed before authorization".to_owned());
            };
            let outcome = exchange(code).await;
            let browser_result = outcome
                .as_ref()
                .map(|_| ())
                .map_err(|_| "Account sign-in did not complete".to_owned());
            let _ = result.send(outcome);
            browser_result
        },
        Duration::from_secs(300),
    );
    tokio::pin!(callback);
    let captured = tokio::select! {
        result = &mut callback => result,
        _ = async {
            tokio::select! {
                _ = replies.closed() => {}
                _ = request.cancel.cancelled() => {}
            }
        } => {
            if phase.compare_exchange(WAITING, CANCELLED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                bail!("Sign-in cancelled");
            }
            callback.await
        }
    };
    observed.try_recv().unwrap_or(captured)
}

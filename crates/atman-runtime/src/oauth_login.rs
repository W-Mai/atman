//! The native and Web operator clients share the same PKCE flow, loopback listener and account installation.
use crate::{
    auth_store::StoredProvider,
    model_registry::CatalogDelta,
    oauth::{OAuthProvider, TokenResult},
    provider::Provider,
    provider_lifecycle::ProviderLifecycle,
};
use anyhow::{Context, Result};
use std::{future::Future, pin::Pin, time::Duration};

type Installed = (StoredProvider, CatalogDelta);
type Exchange =
    Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = Result<Installed>> + Send>> + Send>;

pub struct PreparedRelayLogin {
    pub url: String,
    pub state: String,
    exchange: Exchange,
}

impl PreparedRelayLogin {
    pub fn new<P: OAuthProvider + Provider + 'static>(
        lifecycle: ProviderLifecycle,
        name: String,
    ) -> Self {
        let (url, pkce, state) = P::authorize_url();
        Self {
            url,
            state,
            exchange: Box::new(move |code| {
                Box::pin(async move {
                    let tokens = P::exchange_code(&code, &pkce.verifier).await?;
                    install_oauth_tokens::<P>(&lifecycle, name, tokens).await
                })
            }),
        }
    }

    pub async fn finish(self, code: String) -> Result<Installed> {
        (self.exchange)(code).await
    }
}

pub struct PreparedLogin {
    pub url: String,
    completion: Pin<Box<dyn Future<Output = Result<Installed>> + Send>>,
}

impl PreparedLogin {
    pub fn new<P: OAuthProvider + Provider + 'static>(
        lifecycle: ProviderLifecycle,
        name: String,
        exchanging: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        // Reserve the registered redirect before giving the authorization URL to either client.
        let listener = crate::oauth_server::bind_oauth_callback_listener(1455)?;
        Ok(Self::with_listener::<P>(
            listener, lifecycle, name, exchanging,
        ))
    }

    fn with_listener<P: OAuthProvider + Provider + 'static>(
        listener: tokio::net::TcpListener,
        lifecycle: ProviderLifecycle,
        name: String,
        exchanging: impl FnOnce() + Send + 'static,
    ) -> Self {
        let PreparedRelayLogin {
            url,
            state,
            exchange,
        } = PreparedRelayLogin::new::<P>(lifecycle, name);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let completion = Box::pin(async move {
            let captured = crate::oauth_server::capture_oauth_callback_on_listener(
                listener,
                state,
                move |code| async move {
                    exchanging();
                    let outcome = exchange(code).await;
                    // Provider response bodies and credentials must never be reflected to the browser.
                    let delivered = if outcome.is_ok() {
                        Ok(())
                    } else {
                        Err("Account sign-in did not complete".to_owned())
                    };
                    let _ = tx.send(outcome);
                    delivered
                },
                Duration::from_secs(300),
            )
            .await;
            if let Err(err) = captured {
                return rx.try_recv().unwrap_or(Err(err));
            }
            rx.await.context("No sign-in receipt")?
        });
        Self { url, completion }
    }

    pub async fn finish(self) -> Result<Installed> {
        self.completion.await
    }
}

async fn install_oauth_tokens<P: OAuthProvider + Provider + 'static>(
    lifecycle: &ProviderLifecycle,
    name: String,
    tokens: TokenResult,
) -> Result<(StoredProvider, CatalogDelta)> {
    let provider = StoredProvider {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        kind: P::KIND.clone(),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at,
        account: tokens.account,
        enabled: true,
        model_cache: None,
    };
    let managed = crate::oauth::create_managed_oauth_provider_from_stored::<P>(
        &provider,
        lifecycle.config_hub().clone(),
    )?;
    let snapshot = P::from_stored(&provider);
    let models = snapshot
        .try_discover_models()
        .await
        .map_err(anyhow::Error::new)?;
    let delta = lifecycle
        .install_pre_discovered_provider(provider.clone(), managed, models)
        .await?;
    Ok((provider, delta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::RuntimeError;
    use crate::event::Observable;
    use crate::provider::{
        AssistantMessage, CapabilityKnowledge, DiscoveredModelDetails, LlmRequest,
        ModelDiscoveryError,
    };
    use crate::tool::BoxFut;

    struct TestOAuthProvider {
        id: String,
        discovery_fails: bool,
    }

    impl Provider for TestOAuthProvider {
        fn name(&self) -> &str {
            &self.id
        }

        fn call<'a>(
            &'a self,
            _req: LlmRequest,
        ) -> BoxFut<'a, std::result::Result<AssistantMessage, RuntimeError>> {
            Box::pin(async { Err(RuntimeError::ToolFailed("unused test provider".into())) })
        }

        fn call_streaming(&self, _req: LlmRequest) -> Observable<AssistantMessage> {
            panic!("unused test provider")
        }

        fn try_discover_models(
            &self,
        ) -> BoxFut<'static, std::result::Result<Vec<DiscoveredModelDetails>, ModelDiscoveryError>>
        {
            let discovery_fails = self.discovery_fails;
            Box::pin(async move {
                if discovery_fails {
                    return Err(ModelDiscoveryError::Transport("offline".into()));
                }
                Ok(vec![DiscoveredModelDetails {
                    slug: "test-model".into(),
                    context_budget: Some(64_000),
                    capability_knowledge: CapabilityKnowledge::Legacy { thinking: true },
                }])
            })
        }
    }

    impl OAuthProvider for TestOAuthProvider {
        const KIND: crate::auth_store::ProviderKind =
            crate::auth_store::ProviderKind::AnthropicOauth;

        fn authorize_url() -> (String, crate::oauth::Pkce, String) {
            (
                "https://provider.example/authorize".to_owned(),
                crate::oauth::Pkce {
                    verifier: "test verifier".into(),
                    challenge: "test challenge".into(),
                },
                "fixture-state".into(),
            )
        }

        fn exchange_code(
            code: &str,
            verifier: &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<TokenResult>> + Send>>
        {
            assert_eq!((code, verifier), ("fixture-code", "test verifier"));
            Box::pin(async { Ok(tokens("fixture secret")) })
        }

        fn refresh_token(
            _token: &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<TokenResult>> + Send>>
        {
            Box::pin(async { panic!("unused test provider") })
        }

        fn from_stored(stored: &StoredProvider) -> Self {
            Self {
                id: stored.id.clone(),
                discovery_fails: stored.access_token == "fail",
            }
        }

        fn from_managed_stored(
            stored: &StoredProvider,
            _hub: crate::config_hub::ConfigHub,
        ) -> Option<Self> {
            Some(Self {
                id: stored.id.clone(),
                discovery_fails: false,
            })
        }
    }

    fn tokens(access_token: &str) -> TokenResult {
        TokenResult {
            access_token: access_token.into(),
            refresh_token: Some("refresh".into()),
            expires_at: i64::MAX,
            account: Some("account".into()),
        }
    }

    #[tokio::test]
    async fn loopback_callback_returns_the_installed_account() {
        let directory = tempfile::tempdir().unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(directory.path());
        let lifecycle = ProviderLifecycle::new(
            hub.clone(),
            crate::provider::ProviderRegistry::with_models(hub.models().clone()),
        )
        .unwrap();
        let listener = crate::oauth_server::bind_oauth_callback_listener(0).unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted, receipt) = tokio::sync::oneshot::channel();
        let login = PreparedLogin::with_listener::<TestOAuthProvider>(
            listener,
            lifecycle,
            "Local callback".into(),
            move || {
                let _ = accepted.send(());
            },
        );
        let finishing = tokio::spawn(login.finish());
        let page = reqwest::Client::new()
            .get(format!("http://{addr}/auth/callback"))
            .query(&[("code", "fixture-code"), ("state", "fixture-state")])
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        receipt.await.unwrap();
        let (account, delta) = finishing.await.unwrap().unwrap();
        assert_eq!(delta.total, 1);
        assert_eq!(hub.load_auth().unwrap().providers[0].id, account.id);
        assert!(page.contains("认证成功") && !page.contains(&account.access_token));
    }

    #[test]
    fn token_install_uses_provider_kind_and_commits_runtime_state_atomically() {
        let _registry_lock = crate::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = tempfile::tempdir().unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(config.path());
        let lifecycle = ProviderLifecycle::new(
            hub.clone(),
            crate::provider::ProviderRegistry::with_models(hub.models().clone()),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (provider, delta) = runtime
            .block_on(install_oauth_tokens::<TestOAuthProvider>(
                &lifecycle,
                "Test OAuth".into(),
                tokens("access"),
            ))
            .unwrap();

        assert_eq!(
            provider.kind,
            crate::auth_store::ProviderKind::AnthropicOauth
        );
        assert_eq!(delta.total, 1);
        assert!(lifecycle.provider_registry().contains(&provider.id));
        let stored = lifecycle.config_hub().load_auth().unwrap();
        assert_eq!(stored.providers.len(), 1);
        assert!(stored.providers[0].model_cache.is_some());

        lifecycle.remove_provider(&provider.id).unwrap();
    }

    #[test]
    fn discovery_failure_leaves_no_auth_live_provider_or_catalog_change() {
        let _registry_lock = crate::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = tempfile::tempdir().unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(config.path());
        let lifecycle = ProviderLifecycle::new(
            hub.clone(),
            crate::provider::ProviderRegistry::with_models(hub.models().clone()),
        )
        .unwrap();
        let revision = hub.models().model_catalog_revision();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(install_oauth_tokens::<TestOAuthProvider>(
                &lifecycle,
                "Test OAuth".into(),
                tokens("fail"),
            ))
            .unwrap_err();

        assert!(error.to_string().contains("offline"));
        assert!(
            lifecycle
                .config_hub()
                .load_auth()
                .unwrap()
                .providers
                .is_empty()
        );
        assert_eq!(hub.models().model_catalog_revision(), revision);
    }

    #[test]
    fn supported_managed_factory_rejects_unimplemented_auth_kinds() {
        let config = tempfile::tempdir().unwrap();
        let stored = StoredProvider {
            id: "unsupported".into(),
            name: "Unsupported".into(),
            kind: crate::auth_store::ProviderKind::GitHubCopilot,
            access_token: "access".into(),
            refresh_token: None,
            expires_at: i64::MAX,
            account: None,
            enabled: false,
            model_cache: None,
        };
        let result = crate::oauth::create_supported_managed_oauth_provider(
            &stored,
            crate::config_hub::ConfigHub::from_config_dir(config.path()),
        );

        assert!(
            result
                .err()
                .expect("unsupported kind must fail")
                .to_string()
                .contains("not supported")
        );
    }
}

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use atman_runtime::{
    config_hub::{ConfigHub, ConfigSource},
    config_provider::{build_connection_provider, configured_provider_base_url},
    model_registry::ProviderEntry,
    provider::{Provider, ProviderOverrides},
};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Protocol {
    OpenAi,
    Anthropic,
}

impl Protocol {
    fn configured(entry: &ProviderEntry) -> Option<Self> {
        if entry.enabled == Some(false) {
            return None;
        }
        match entry.kind.as_str() {
            "openai" | "openai-compat" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            _ => None,
        }
    }
}

pub(crate) struct ProviderView {
    pub id: String,
    pub protocol: Protocol,
    pub base_url: Option<String>,
}

pub(crate) struct ProviderSnapshot {
    pub source: ConfigSource,
    pub overrides: Arc<ProviderOverrides>,
}

struct Route {
    base_url: String,
    provider: Arc<dyn Provider>,
}

struct Routes {
    source: ConfigSource,
    entries: BTreeMap<String, Option<Route>>,
}

#[derive(Clone, Default)]
pub(crate) struct ProviderRoutes(Arc<Mutex<Option<Routes>>>);

impl ProviderRoutes {
    pub(crate) fn list(&self) -> anyhow::Result<Vec<ProviderView>> {
        let (source, entries) = definitions()?;
        let routes = self.0.lock().unwrap();
        let scoped = routes.as_ref().filter(|routes| routes.source == source);
        Ok(entries
            .into_iter()
            .filter_map(|(id, entry)| {
                let protocol = Protocol::configured(&entry)?;
                let base_url = match scoped.and_then(|routes| routes.entries.get(&id)) {
                    Some(route) => route.as_ref().map(|route| route.base_url.clone()),
                    None => configured_provider_base_url(&entry).and_then(safe_url),
                };
                Some(ProviderView {
                    id,
                    protocol,
                    base_url,
                })
            })
            .collect())
    }

    pub(crate) fn set(
        &self,
        id: String,
        protocol: Protocol,
        base_url: String,
        headers: impl IntoIterator<Item = (String, String)>,
    ) -> anyhow::Result<()> {
        let (source, entries) = definitions()?;
        let entry = entries
            .get(&id)
            .ok_or_else(|| anyhow::anyhow!("unknown provider"))?;
        anyhow::ensure!(
            Protocol::configured(entry) == Some(protocol),
            "unsupported provider protocol"
        );
        let provider = build_connection_provider(&id, entry, &base_url, headers)
            .map_err(anyhow::Error::msg)?;
        self.update(source, id, Some(Route { base_url, provider }));
        Ok(())
    }

    pub(crate) fn disable(&self, id: String) -> anyhow::Result<()> {
        let (source, entries) = definitions()?;
        if entries.get(&id).and_then(Protocol::configured).is_some() {
            self.update(source, id, None);
        }
        Ok(())
    }

    fn update(&self, source: ConfigSource, id: String, route: Option<Route>) {
        let mut slot = self.0.lock().unwrap();
        if slot.as_ref().is_none_or(|routes| routes.source != source) {
            *slot = Some(Routes {
                source,
                entries: BTreeMap::new(),
            });
        }
        slot.as_mut().unwrap().entries.insert(id, route);
    }

    pub(crate) fn snapshot(&self) -> Option<ProviderSnapshot> {
        let slot = self.0.lock().unwrap();
        let routes = slot.as_ref()?;
        Some(ProviderSnapshot {
            source: routes.source.clone(),
            overrides: Arc::new(
                routes
                    .entries
                    .iter()
                    .map(|(id, route)| {
                        (
                            id.clone(),
                            route.as_ref().map(|route| route.provider.clone()),
                        )
                    })
                    .collect(),
            ),
        })
    }

    pub(crate) fn clear(&self) {
        self.0.lock().unwrap().take();
    }
}

fn definitions() -> anyhow::Result<(ConfigSource, BTreeMap<String, ProviderEntry>)> {
    let hub = ConfigHub::global()
        .map_err(|_| anyhow::anyhow!("provider configuration source is unavailable"))?;
    let (_, config) = hub
        .provider_definitions()
        .map_err(|_| anyhow::anyhow!("could not read provider definitions"))?;
    Ok((hub.source(), config.providers.into_iter().collect()))
}

fn safe_url(url: String) -> Option<String> {
    let parsed = reqwest::Url::parse(&url).ok()?;
    (matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none())
    .then_some(url)
}

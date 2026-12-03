use anyhow::{Context, Result};
use atman_runtime::{
    auth_store::StoredProvider, model_registry::CatalogDelta, oauth::OAuthProvider,
    oauth_login::PreparedLogin, provider::Provider, provider_lifecycle::ProviderLifecycle,
};

pub async fn oauth_login<P: OAuthProvider + Provider + 'static>(
    lifecycle: &ProviderLifecycle,
    name: &str,
) -> Result<(StoredProvider, CatalogDelta)> {
    let login = PreparedLogin::new::<P>(lifecycle.clone(), name.to_owned(), || {})?;
    open_authorization_page(&login.url).context("open OAuth authorization page")?;
    login.finish().await
}

pub(crate) fn open_authorization_page(url: &str) -> std::io::Result<()> {
    let mut last_error = None;
    for mut command in open::commands(url) {
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let status = atman_runtime::platform::with_process_creation(|| command.spawn())
            .and_then(|mut child| child.wait());
        match status {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                return Err(std::io::Error::other(format!(
                    "Launcher {command:?} failed with {status:?}"
                )));
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.expect("no launcher worked, at least one error"))
}

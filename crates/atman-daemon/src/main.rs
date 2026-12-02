use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--push-relay")) {
        let path = std::env::args_os()
            .nth(2)
            .context("usage: atman-daemon --push-relay CONFIG")?;
        anyhow::ensure!(
            std::env::args_os().nth(3).is_none(),
            "usage: atman-daemon --push-relay CONFIG"
        );
        return atman_daemon::remote::push_relay::serve(std::path::Path::new(&path)).await;
    }
    if std::env::args().nth(1).as_deref() == Some("--preview-serve") {
        let port = std::env::args()
            .nth(2)
            .and_then(|value| value.parse().ok())
            .unwrap_or(65097);
        return atman_daemon::preview_server::serve(port).await;
    }
    atman_daemon::serve_standalone().await
}

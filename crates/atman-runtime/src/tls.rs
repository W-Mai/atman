//! HTTP clients that trust the system root store without reading it again for every client.
//!
//! reqwest reads the platform store (on macOS the keychain, about 100 ms) inside every
//! `ClientBuilder::build()`. Clients built here switch that off and add the roots from one
//! process-wide copy that is read on first use. Roots are the same as reqwest would load:
//! `SSL_CERT_FILE` / `SSL_CERT_DIR` when set (they replace the system store), else the system
//! store. The bundled roots are still added by reqwest.

use reqwest::{Certificate, Client, ClientBuilder};
use std::sync::OnceLock;

#[cfg(test)]
static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn roots() -> &'static [Certificate] {
    static ROOTS: OnceLock<Vec<Certificate>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        #[cfg(test)]
        LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // reqwest fails the whole build on one bad certificate, and native stores hold some,
        // so keep only the ones rustls accepts (reqwest skips them the same way).
        let mut probe = rustls::RootCertStore::empty();
        rustls_native_certs::load_native_certs()
            .certs
            .into_iter()
            .filter(|cert| probe.add(cert.clone()).is_ok())
            .filter_map(|cert| Certificate::from_der(&cert).ok())
            .collect()
    })
}

/// Like `reqwest::Client::builder()`, with the system roots from the process-wide copy.
pub fn client_builder() -> ClientBuilder {
    roots()
        .iter()
        .fold(Client::builder(), |builder, cert| {
            builder.add_root_certificate(cert.clone())
        })
        .tls_built_in_native_certs(false)
}

/// Like `reqwest::Client::new()`.
pub fn client() -> Client {
    client_builder().build().expect("build reqwest client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_store_is_read_once_for_many_clients() {
        for _ in 0..5 {
            client();
        }
        assert_eq!(LOADS.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

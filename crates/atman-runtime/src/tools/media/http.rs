//! Bounded HTTP helpers shared by the media backends. Responses are data: they are size limited,
//! never echoed unescaped, and never carry the key back to the model.

use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, Url};

use super::config::{Connection, Secret};

/// Longest upstream text that reaches an error message.
const ERROR_SNIPPET_CHARS: usize = 300;
/// Upstream JSON that is not a media payload (status, errors, job ids).
pub(super) const SMALL_JSON_BYTES: usize = 256 * 1024;

pub(super) fn validate_base_url(base_url: &str) -> Result<(), String> {
    let url = Url::parse(base_url).map_err(|error| format!("invalid base URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("base URL must be an HTTP or HTTPS URL".into());
    }
    // The key travels with every request, so it must not cross a network in clear text.
    if url.scheme() == "http" && !is_loopback_host(url.host_str().unwrap_or_default()) {
        return Err("base URL must use https unless the host is this computer (localhost)".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("base URL must not contain credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("base URL must not contain a query or fragment".into());
    }
    Ok(())
}

/// Characters that reorder the text around them, so a prompt or an upstream message could make
/// an approval line read differently from what it says.
fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// `host` or `host:port` of a base URL, for the approval line.
pub(super) fn host_label(base_url: &str) -> String {
    let Ok(url) = Url::parse(base_url) else {
        return String::new();
    };
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// `localhost` (and its subdomains, RFC 6761) or a loopback address.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.parse::<std::net::IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or_else(|_| {
            let host = host.to_ascii_lowercase();
            host == "localhost" || host.ends_with(".localhost")
        })
}

/// The key as it may come back in an upstream message: as is, percent-encoded (both hex cases,
/// with and without the dot kept), and as the text of its base64 form wherever it sits in a
/// longer string (the three alignments, standard and URL-safe alphabets, unpadded).
///
/// shortcut: a key that the service changes in other ways (case, other encodings) is not found.
/// Services normally mask keys themselves, and the exact match plus these forms cover echoes of
/// the request. Extend the list if a service is seen to echo another form.
fn key_forms(key: &str) -> Vec<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    let percent = |keep: &dyn Fn(u8) -> bool, upper: bool| {
        let mut out = String::new();
        for &byte in key.as_bytes() {
            if byte.is_ascii_alphanumeric() || keep(byte) {
                out.push(byte as char);
            } else if upper {
                out.push_str(&format!("%{byte:02X}"));
            } else {
                out.push_str(&format!("%{byte:02x}"));
            }
        }
        out
    };
    let mut forms = vec![key.to_string()];
    for upper in [true, false] {
        forms.push(percent(&|b| matches!(b, b'-' | b'_' | b'.' | b'~'), upper));
        forms.push(percent(&|b| matches!(b, b'-' | b'_'), upper));
    }
    let encoders: [fn(&[u8]) -> String; 2] = [
        |bytes| STANDARD_NO_PAD.encode(bytes),
        |bytes| URL_SAFE_NO_PAD.encode(bytes),
    ];
    for encode in encoders {
        for offset in 0..3usize {
            let mut bytes = vec![0u8; offset];
            bytes.extend_from_slice(key.as_bytes());
            let encoded = encode(&bytes);
            // Only the characters made wholly of key bytes are the same wherever the key sits.
            let (start, end) = ((offset * 8).div_ceil(6), bytes.len() * 8 / 6);
            if end >= start + 8 {
                forms.push(encoded[start..end].to_string());
            }
        }
    }
    forms.retain(|form| form.len() >= 4);
    forms.sort();
    forms.dedup();
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    forms
}

/// Printable, single-line, bounded, with the key removed.
pub(super) fn clean(text: &str, max_chars: usize, key: Option<&Secret>) -> String {
    let mut text = text.to_string();
    if let Some(key) = key.map(Secret::expose).filter(|key| key.len() >= 4) {
        for form in key_forms(key) {
            text = text.replace(&form, "[redacted]");
        }
    }
    let mut out = String::new();
    let mut space = true;
    let mut count = 0;
    for ch in text.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        let ch = if ch.is_whitespace() || ch.is_control() {
            ' '
        } else {
            ch
        };
        if ch == ' ' && space {
            continue;
        }
        if count == max_chars {
            out.push('…');
            return out;
        }
        space = ch == ' ';
        out.push(ch);
        count += 1;
    }
    out.trim_end().to_string()
}

/// Why a request failed, and whether the service clearly did not accept the work. Only then is
/// the reserved amount given back; any doubt keeps it counted.
pub(in crate::tools) struct Failure {
    pub reason: String,
    pub refund: bool,
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self {
            reason,
            refund: false,
        }
    }
}

impl From<&str> for Failure {
    fn from(reason: &str) -> Self {
        reason.to_string().into()
    }
}

/// A client that never follows redirects, so the key cannot leave for another host.
pub(super) struct Http {
    client: reqwest::Client,
    connection: Connection,
    timeout: Duration,
    /// Sent with every request to the service's own paths, never with a download from a URL.
    headers: Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
}

impl Http {
    pub(super) fn new(connection: Connection, timeout_secs: u64) -> Self {
        let client = crate::tls::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");
        Self {
            client,
            connection,
            timeout: Duration::from_secs(timeout_secs.clamp(1, 3600)),
            headers: Vec::new(),
        }
    }

    pub(super) fn with_headers(
        mut self,
        headers: Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
    ) -> Self {
        self.headers = headers;
        self
    }

    pub(super) fn key(&self) -> Option<&Secret> {
        self.connection.key.as_ref()
    }

    #[cfg(test)]
    pub(super) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// `path` starts with `/` and is appended to the base URL.
    pub(super) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{}", self.connection.base_url, path);
        let mut request = self.client.request(method, url).timeout(self.timeout);
        if let Some(key) = &self.connection.key {
            request = request.bearer_auth(key.expose());
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        request
    }

    /// A GET of a URL the upstream named. The key goes only to the connection's own origin.
    pub(super) fn download(
        &self,
        url: &Url,
        extra_hosts: &[String],
    ) -> Result<RequestBuilder, String> {
        let base = Url::parse(&self.connection.base_url).map_err(|error| error.to_string())?;
        let same_origin = url.scheme() == base.scheme()
            && url.host_str() == base.host_str()
            && url.port_or_known_default() == base.port_or_known_default();
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the download URL must be HTTP or HTTPS".into());
        }
        let mut request = self.client.get(url.clone()).timeout(self.timeout);
        if same_origin {
            if let Some(key) = &self.connection.key {
                request = request.bearer_auth(key.expose());
            }
            return Ok(request);
        }
        let host = url.host_str().unwrap_or_default();
        if extra_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
        {
            return Ok(request);
        }
        Err(format!(
            "the download host `{}` is not the configured host and is not in `download_hosts`",
            clean(host, 80, None)
        ))
    }

    /// The send of the request that asks for the work. A connect, DNS or TLS error happens before
    /// anything is sent, so the service has not accepted anything. A timeout may come after.
    pub(super) fn send_failure(&self, error: reqwest::Error) -> Failure {
        let refund = error.is_connect() && !error.is_timeout();
        Failure {
            reason: self.send_error(error),
            refund,
        }
    }

    pub(super) fn send_error(&self, error: reqwest::Error) -> String {
        let reason = if error.is_timeout() {
            "the request timed out".to_string()
        } else if error.is_connect() {
            "could not connect to the media service".to_string()
        } else {
            clean(
                &error.without_url().to_string(),
                ERROR_SNIPPET_CHARS,
                self.key(),
            )
        };
        format!("request failed: {reason}")
    }
}

/// Turn a non-success response into a bounded message that cannot contain the key.
pub(super) async fn status_error(response: Response, key: Option<&Secret>) -> String {
    let status = response.status();
    let body = read_limited(response, 16 * 1024).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&body);
    // A JSON answer gives only its message field (`{"error": {"message": ...}}` and the like),
    // never the rest of the object. Text that is not JSON is shown cleaned and bounded.
    let detail = match serde_json::from_str::<serde_json::Value>(&text) {
        // `/base_resp/status_msg` is the shape MiniMax answers with.
        Ok(json) => [
            "/error/message",
            "/error",
            "/message",
            "/base_resp/status_msg",
        ]
        .iter()
        .find_map(|pointer| json.pointer(pointer).and_then(serde_json::Value::as_str))
        .unwrap_or_default()
        .to_string(),
        Err(_) => text.to_string(),
    };
    let detail = clean(&detail, ERROR_SNIPPET_CHARS, key);
    if detail.is_empty() {
        format!("the service answered {status}")
    } else {
        format!("the service answered {status}: {detail}")
    }
}

/// An HTTP error status means the service refused the work, so the amount is given back.
pub(super) async fn status_failure(response: Response, key: Option<&Secret>) -> Failure {
    let status = response.status();
    Failure {
        refund: status.is_client_error() || status.is_server_error(),
        reason: status_error(response, key).await,
    }
}

/// Read at most `max` bytes. A longer body is an error, not a silent cut.
pub(super) async fn read_limited(mut response: Response, max: usize) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > max as u64)
    {
        return Err(format!("the response is larger than the {max} byte limit"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        format!(
            "reading the response failed: {}",
            clean(&error.without_url().to_string(), 120, None)
        )
    })? {
        if body.len() + chunk.len() > max {
            return Err(format!("the response is larger than the {max} byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn read_json(response: Response, max: usize) -> Result<serde_json::Value, String> {
    let body = read_limited(response, max).await?;
    serde_json::from_slice(&body).map_err(|_| "the response is not valid JSON".to_string())
}

/// Percent-encode everything but unreserved characters so an id cannot add path segments.
pub(super) fn encode_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_the_key_controls_and_overlong_text() {
        let key = Secret::new("sk-secret-value".into());
        let text = clean("bad\nkey sk-secret-value\u{7}\t end", 100, Some(&key));
        assert_eq!(text, "bad key [redacted] end");
        let long = clean(&"a".repeat(500), 10, None);
        assert_eq!(long.chars().count(), 11);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn clean_also_removes_the_percent_encoded_and_base64_forms_of_the_key() {
        use base64::Engine as _;
        let raw = "ab+cd/ef==xyz-0123";
        let key = Secret::new(raw.into());
        let std = base64::engine::general_purpose::STANDARD_NO_PAD;
        let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let echoes = [
            raw.to_string(),
            "ab%2Bcd%2Fef%3D%3Dxyz-0123".to_string(),
            "ab%2bcd%2fef%3d%3dxyz-0123".to_string(),
            std.encode(raw),
            url_safe.encode(raw),
        ];
        for echo in echoes {
            let text = clean(&format!("bad key: {echo} end"), 200, Some(&key));
            assert_eq!(text, "bad key: [redacted] end", "{echo}");
        }
        // Inside a longer text the base64 of the key is the same only where whole key bytes
        // fill the characters, at each of the three alignments. A trace of at most one
        // character at each side may stay.
        let stable = std.encode(raw)[..12].to_string();
        for echo in [
            std.encode(format!("{raw} tail")),
            std.encode(format!("x{raw} tail")),
            std.encode(format!("xy{raw} tail")),
            url_safe.encode(format!("Bearer {raw}")),
        ] {
            let text = clean(&format!("bad key: {echo} end"), 200, Some(&key));
            assert!(text.contains("[redacted]"), "{echo} -> {text}");
            assert!(!text.contains(&stable), "{echo} -> {text}");
        }
        // Text that only looks alike stays.
        assert_eq!(clean("ab%2Bcd and abc", 200, Some(&key)), "ab%2Bcd and abc");
    }

    #[tokio::test]
    async fn a_json_error_without_a_message_does_not_dump_the_object() {
        let key = Secret::new("sk-secret-value".into());
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(
                wiremock::ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"debug": {"headers": "token=zzz"}})),
            )
            .mount(&server)
            .await;
        let response = reqwest::get(server.uri()).await.unwrap();
        let text = status_error(response, Some(&key)).await;
        assert!(text.contains("400") && !text.contains("zzz"), "{text}");
    }

    #[test]
    fn clean_drops_characters_that_reorder_text() {
        let text = clean(
            "pay\u{202E}1.00 \u{2066}ok\u{2069}\u{200F}\u{061C} now",
            100,
            None,
        );
        assert_eq!(text, "pay1.00 ok now");
    }

    #[test]
    fn host_label_keeps_a_port() {
        assert_eq!(host_label("https://api.example/v1"), "api.example");
        assert_eq!(host_label("http://127.0.0.1:9000/v1"), "127.0.0.1:9000");
        assert_eq!(host_label("nonsense"), "");
    }

    #[test]
    fn base_url_rejects_credentials_queries_and_other_schemes() {
        assert!(validate_base_url("https://api.example/v1").is_ok());
        assert!(validate_base_url("https://user:pw@api.example/v1").is_err());
        assert!(validate_base_url("https://api.example/v1?key=1").is_err());
        assert!(validate_base_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn plain_http_is_allowed_only_for_this_computer() {
        for ok in [
            "https://api.example/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.1:9000",
            "http://127.1.2.3/v1",
            "http://[::1]:8080/v1",
            "http://media.localhost/v1",
        ] {
            assert!(validate_base_url(ok).is_ok(), "{ok}");
        }
        for refused in [
            "http://api.example/v1",
            "http://192.168.1.5/v1",
            "http://10.0.0.1",
            "http://localhost.example.com/v1",
            "http://notlocalhost/v1",
            "http://[2001:db8::1]/v1",
            "HTTP://API.EXAMPLE/v1",
        ] {
            let error = validate_base_url(refused).unwrap_err();
            assert!(error.contains("https"), "{refused}: {error}");
        }
    }

    /// A server that answers one request with 64 bytes in chunks and no `Content-Length`.
    async fn chunked_server() -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n")
                .await;
            for _ in 0..4 {
                let _ = socket.write_all(b"10\r\n0123456789abcdef\r\n").await;
            }
            let _ = socket.write_all(b"0\r\n\r\n").await;
        });
        address
    }

    #[tokio::test]
    async fn a_body_with_no_declared_length_is_cut_at_the_limit_not_after_it() {
        let response = reqwest::get(format!("http://{}/", chunked_server().await))
            .await
            .unwrap();
        assert_eq!(response.content_length(), None);
        let error = read_limited(response, 40).await.unwrap_err();
        assert!(error.contains("larger than the 40 byte limit"), "{error}");
        let response = reqwest::get(format!("http://{}/", chunked_server().await))
            .await
            .unwrap();
        assert_eq!(read_limited(response, 64).await.unwrap().len(), 64);
    }

    /// Runs only as the child of `a_ca_in_ssl_cert_file_is_trusted_and_otherwise_refused`: the
    /// root store is read when a client is built and the variable must not change under the other
    /// tests of this process, so the check runs in a process of its own.
    #[tokio::test]
    async fn tls_probe_in_child_process() {
        let Ok(url) = std::env::var("ATMAN_TLS_PROBE_URL") else {
            return;
        };
        let http = Http::new(
            Connection {
                base_url: url,
                key: None,
            },
            10,
        );
        let result = http.request(Method::GET, "/").send().await;
        match std::env::var("ATMAN_TLS_PROBE_EXPECT").as_deref() {
            Ok("trusted") => assert_eq!(result.unwrap().status(), 200),
            Ok("refused") => {
                let error = http.send_error(result.unwrap_err());
                assert!(error.contains("could not connect"), "{error}");
            }
            other => panic!("unexpected probe mode {other:?}"),
        }
    }

    /// A company gateway signs the certificates of every site with a CA that only the system
    /// store (or `SSL_CERT_FILE`, which replaces the system store) knows. A test CA stands in for it: only the new root path can
    /// make the client trust it.
    #[tokio::test]
    async fn a_ca_in_ssl_cert_file_is_trusted_and_otherwise_refused() {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose, SanType,
        };
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(vec![]).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "atman test CA");
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let mut leaf_params = CertificateParams::new(vec![]).unwrap();
        leaf_params.subject_alt_names = vec![SanType::IpAddress("127.0.0.1".parse().unwrap())];
        let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // A client that does not trust the CA fails the handshake; that is fine here.
                    let Ok(mut tls) = acceptor.accept(socket).await else {
                        return;
                    };
                    let mut request = [0u8; 1024];
                    let _ = tls.read(&mut request).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let ca_file = dir.path().join("ca.pem");
        std::fs::write(&ca_file, ca.pem()).unwrap();
        let probe = |expect: &str, ca_file: Option<&std::path::Path>| {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "tools::media::http::tests::tls_probe_in_child_process",
                    "--nocapture",
                ])
                .env("ATMAN_TLS_PROBE_URL", format!("https://127.0.0.1:{port}"))
                .env("ATMAN_TLS_PROBE_EXPECT", expect)
                .env_remove("SSL_CERT_DIR")
                .env_remove("SSL_CERT_FILE");
            for proxy in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
                command.env_remove(proxy);
            }
            if let Some(file) = ca_file {
                command.env("SSL_CERT_FILE", file);
            }
            async move { command.output().await.unwrap() }
        };
        for (expect, file) in [("refused", None), ("trusted", Some(ca_file.as_path()))] {
            let output = probe(expect, file).await;
            let stdout = String::from_utf8_lossy(&output.stdout);
            // `1 passed` also proves that the child test was found and ran.
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{expect}: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        server.abort();
    }

    #[test]
    fn job_ids_cannot_escape_their_path_segment() {
        assert_eq!(encode_segment("../x/y"), "%2E%2E%2Fx%2Fy");
        assert_eq!(encode_segment("job_1-a"), "job_1-a");
    }
}

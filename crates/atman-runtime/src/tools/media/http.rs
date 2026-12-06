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
    if !url.username().is_empty() || url.password().is_some() {
        return Err("base URL must not contain credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("base URL must not contain a query or fragment".into());
    }
    Ok(())
}

/// Printable, single-line, bounded, with the key removed.
pub(super) fn clean(text: &str, max_chars: usize, key: Option<&Secret>) -> String {
    let mut text = text.to_string();
    if let Some(key) = key.map(Secret::expose).filter(|key| key.len() >= 4) {
        text = text.replace(key, "[redacted]");
    }
    let mut out = String::new();
    let mut space = true;
    let mut count = 0;
    for ch in text.chars() {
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
}

impl Http {
    pub(super) fn new(connection: Connection, timeout_secs: u64) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");
        Self {
            client,
            connection,
            timeout: Duration::from_secs(timeout_secs.clamp(1, 3600)),
        }
    }

    pub(super) fn key(&self) -> Option<&Secret> {
        self.connection.key.as_ref()
    }

    /// `path` starts with `/` and is appended to the base URL.
    pub(super) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{}", self.connection.base_url, path);
        let mut request = self.client.request(method, url).timeout(self.timeout);
        if let Some(key) = &self.connection.key {
            request = request.bearer_auth(key.expose());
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
    // Prefer the common `{"error": {"message": ...}}` shape; fall back to the raw text.
    let detail = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|json| {
            json.pointer("/error/message")
                .or_else(|| json.get("error"))
                .or_else(|| json.get("message"))
                .and_then(|value| value.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| text.to_string());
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
    fn base_url_rejects_credentials_queries_and_other_schemes() {
        assert!(validate_base_url("https://api.example/v1").is_ok());
        assert!(validate_base_url("https://user:pw@api.example/v1").is_err());
        assert!(validate_base_url("https://api.example/v1?key=1").is_err());
        assert!(validate_base_url("file:///etc/passwd").is_err());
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

    #[test]
    fn job_ids_cannot_escape_their_path_segment() {
        assert_eq!(encode_segment("../x/y"), "%2E%2E%2Fx%2Fy");
        assert_eq!(encode_segment("job_1-a"), "job_1-a");
    }
}

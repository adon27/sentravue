//! HTTP client for recorder APIs (Dahua CGI, Hikvision ISAPI).
//!
//! Both vendors answer an unauthenticated request with `401` and a Digest
//! challenge. The client sends the request once, answers the challenge and
//! retries. Responses are size-limited, and URLs never carry credentials,
//! so transport errors can be shown and logged.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use crate::devices::model::url_host;
use crate::devices::onvif::{digest::Challenge, soap};
use crate::devices::repo::DeviceCredentials;
use crate::error::{AppError, AppResult};

pub struct DeviceHttp {
    http: reqwest::Client,
    base: String,
    username: String,
    password: String,
}

/// Devices (by base URL) seen offering only Basic login. Kept for the life
/// of the process: the warning is logged once per device, and the
/// supervisor signs in to them less often (`supervisor::check`).
static BASIC_ONLY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn base_url(creds: &DeviceCredentials) -> String {
    let scheme = if creds.use_https { "https" } else { "http" };
    format!("{scheme}://{}:{}", url_host(&creds.host), creds.http_port)
}

/// True once this device has been seen offering only Basic login (its
/// password then crosses the network base64-encoded, not hashed).
pub fn offers_only_basic(creds: &DeviceCredentials) -> bool {
    BASIC_ONLY.lock().unwrap_or_else(|e| e.into_inner()).contains(&base_url(creds))
}

/// Records a Basic-only device; true the first time.
fn note_basic_only(base: &str) -> bool {
    BASIC_ONLY.lock().unwrap_or_else(|e| e.into_inner()).insert(base.to_string())
}

/// A response body together with its HTTP status.
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

impl DeviceHttp {
    pub fn new(creds: &DeviceCredentials, timeout: Duration) -> AppResult<DeviceHttp> {
        Ok(DeviceHttp {
            http: soap::http_client(creds.use_https, timeout)?,
            base: base_url(creds),
            username: creds.username.clone(),
            password: creds.password.clone(),
        })
    }

    /// `GET path` (path includes any query). Returns the body for any
    /// status except 401, which becomes [`AppError::DeviceAuth`].
    pub async fn get(&self, path: &str) -> AppResult<Reply> {
        self.request(reqwest::Method::GET, path, None).await
    }

    pub async fn post_xml(&self, path: &str, body: &str) -> AppResult<Reply> {
        self.request(reqwest::Method::POST, path, Some(body)).await
    }

    pub async fn put_xml(&self, path: &str, body: &str) -> AppResult<Reply> {
        self.request(reqwest::Method::PUT, path, Some(body)).await
    }

    async fn request(&self, method: reqwest::Method, path: &str, body: Option<&str>) -> AppResult<Reply> {
        let resp = self.send_authenticated(method, path, body).await?;
        let status = resp.status().as_u16();
        let body = soap::read_limited(resp).await?;
        Ok(Reply { status, body })
    }

    /// Sends a request, answering a Digest challenge once. A second 401
    /// (or a 401 without a usable challenge) is [`AppError::DeviceAuth`].
    async fn send_authenticated(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&str>,
    ) -> AppResult<reqwest::Response> {
        debug_assert!(path.starts_with('/'));
        let url = format!("{}{path}", self.base);
        let send = |authorization: Option<String>| {
            let mut req = self.http.request(method.clone(), &url);
            if let Some(b) = body {
                req = req.header("Content-Type", "application/xml").body(b.to_string());
            }
            if let Some(a) = authorization {
                req = req.header("Authorization", a);
            }
            req.send()
        };
        let mut resp = send(None).await.map_err(soap::map_reqwest)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let offered: Vec<String> = resp
                .headers()
                .get_all("www-authenticate")
                .iter()
                .filter_map(|v| v.to_str().ok().map(String::from))
                .collect();
            let header = match offered.iter().find_map(|h| Challenge::parse(h)) {
                Some(challenge) => challenge.authorization(&self.username, &self.password, method.as_str(), path),
                // Very old Dahua firmware (HCVR, .63 on 17 Nov 2026) offers only
                // Basic (realm "Device_CGI"). Used only when no Digest is offered.
                None if offered.iter().any(|h| is_basic(h)) => {
                    if note_basic_only(&self.base) {
                        tracing::warn!(
                            host = %self.base,
                            "device accepts only Basic login (password sent base64-encoded, not hashed); \
                             its health check signs in every 15 minutes only"
                        );
                    }
                    basic_authorization(&self.username, &self.password)
                }
                None => return Err(AppError::DeviceAuth),
            };
            resp = send(Some(header)).await.map_err(soap::map_reqwest)?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Err(AppError::DeviceAuth);
            }
        }
        Ok(resp)
    }

    /// A client for long-lived streams (event subscriptions): it has a
    /// connect timeout but no overall timeout, since the response never
    /// ends. The caller bounds the wait for each chunk with
    /// [`ByteStream::next_chunk`].
    pub fn streaming(creds: &DeviceCredentials, connect_timeout: Duration) -> AppResult<DeviceHttp> {
        let scheme = if creds.use_https { "https" } else { "http" };
        let http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .danger_accept_invalid_certs(creds.use_https)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| AppError::internal(format!("HTTP client: {e}")))?;
        Ok(DeviceHttp {
            http,
            base: format!("{scheme}://{}:{}", url_host(&creds.host), creds.http_port),
            username: creds.username.clone(),
            password: creds.password.clone(),
        })
    }

    /// `GET path` and return the body as a stream of chunks, with the same
    /// Digest handshake as [`DeviceHttp::get`]. Waiting for the response
    /// headers is bounded by `header_timeout`.
    pub async fn get_stream(&self, path: &str, header_timeout: Duration) -> AppResult<ByteStream> {
        let resp = tokio::time::timeout(header_timeout, self.send_authenticated(reqwest::Method::GET, path, None))
            .await
            .map_err(|_| AppError::Timeout("device did not respond in time".into()))??;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        Ok(ByteStream { status: resp.status().as_u16(), content_type, resp })
    }
}

/// True for a `WWW-Authenticate: Basic ...` challenge.
fn is_basic(header: &str) -> bool {
    header.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("basic"))
}

/// `Authorization: Basic base64(user:password)` (RFC 7617).
fn basic_authorization(username: &str, password: &str) -> String {
    use base64::Engine;
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}")))
}

/// The body of a long-lived response, read chunk by chunk.
pub struct ByteStream {
    pub status: u16,
    /// The `Content-Type` header (for the multipart boundary).
    pub content_type: String,
    resp: reqwest::Response,
}

impl ByteStream {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The start of the body of a refused request, for the log: one line,
    /// at most `max` characters, empty when nothing arrives within 2 s.
    pub async fn snippet(mut self, max: usize) -> String {
        let Ok(Ok(Some(bytes))) = tokio::time::timeout(Duration::from_secs(2), self.resp.chunk()).await else {
            return String::new();
        };
        let text = String::from_utf8_lossy(&bytes);
        let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        one_line.chars().take(max).collect()
    }

    /// The next chunk, `None` at the end of the stream. Silence longer than
    /// `idle` is an error: the device or the network has gone away.
    pub async fn next_chunk(&mut self, idle: Duration) -> AppResult<Option<bytes::Bytes>> {
        match tokio::time::timeout(idle, self.resp.chunk()).await {
            Ok(r) => r.map_err(soap::map_reqwest),
            Err(_) => Err(AppError::Timeout("the device stopped sending (no heartbeat)".into())),
        }
    }
}

/// Minimal HTTP/1.1 server for driver tests: answers each request by path
/// (including the query) from a fixed table, and requires Digest
/// authentication when `realm` is given. Returns the bound port.
#[cfg(test)]
pub mod testserver {
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    pub async fn start(routes: Vec<(&'static str, u16, &'static str)>, realm: Option<&'static str>) -> u16 {
        start_counted(routes, realm).await.0
    }

    /// As [`start`], also counting requests. The realm `"reject"` refuses
    /// every password. A route body starting `"@delay=<ms>;"` is sent that
    /// many milliseconds late, without the prefix.
    pub async fn start_counted(
        routes: Vec<(&'static str, u16, &'static str)>,
        realm: Option<&'static str>,
    ) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let (port, count, _) = start_recorded(routes, realm).await;
        (port, count)
    }

    /// As [`start_counted`], also keeping each request's method, path and
    /// body, as `"PUT /path"`, a newline, then the body.
    #[allow(clippy::type_complexity)]
    pub async fn start_recorded(
        routes: Vec<(&'static str, u16, &'static str)>,
        realm: Option<&'static str>,
    ) -> (u16, Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = count.clone();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = log.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes: Arc<HashMap<String, (u16, String)>> =
            Arc::new(routes.into_iter().map(|(p, s, b)| (p.to_string(), (s, b.to_string()))).collect());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let routes = routes.clone();
                let counter = counter.clone();
                let recorder = recorder.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let mut len = 0;
                    // Read headers, then any body announced by Content-Length.
                    loop {
                        let Ok(n) = sock.read(&mut buf[len..]).await else { return };
                        if n == 0 {
                            return;
                        }
                        len += n;
                        let text = String::from_utf8_lossy(&buf[..len]).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let cl = text
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string())
                                })
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(0);
                            if len >= end + 4 + cl {
                                break;
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut parts = text.split_whitespace();
                    let line = format!("{} {}", parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                    recorder.lock().unwrap().push(format!("{line}\n{body}"));
                    // A realm "basic:<name>" imitates old firmware that offers only
                    // Basic and accepts "admin:pw".
                    let basic_realm = realm.and_then(|r| r.strip_prefix("basic:"));
                    let authed = realm != Some("reject")
                        && match basic_realm {
                            Some(_) => {
                                text.lines().any(|l| l.eq_ignore_ascii_case("authorization: basic YWRtaW46cHc="))
                            }
                            None => text.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization: digest")),
                        };
                    let (status, body, extra) = if let Some(realm) = realm.filter(|_| !authed) {
                        let challenge = match basic_realm {
                            Some(r) => format!("WWW-Authenticate: Basic realm=\"{r}\"\r\n"),
                            None => format!(
                                "WWW-Authenticate: Digest realm=\"{realm}\", qop=\"auth\", nonce=\"abc123\"\r\n"
                            ),
                        };
                        (401, String::new(), challenge)
                    } else if let Some((s, b)) = routes.get(&path).or_else(|| {
                        // A key ending in '*' matches any path with that prefix.
                        routes
                            .iter()
                            .find(|(k, _)| k.strip_suffix('*').is_some_and(|p| path.starts_with(p)))
                            .map(|(_, v)| v)
                    }) {
                        (*s, b.clone(), String::new())
                    } else {
                        (404, "Not Found".to_string(), String::new())
                    };
                    // A body starting "@delay=<ms>;" is answered that much later
                    // (a slow device), without the prefix.
                    let body = match body.strip_prefix("@delay=").and_then(|r| r.split_once(';')) {
                        Some((ms, rest)) => {
                            let ms = ms.parse::<u64>().unwrap_or(0);
                            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                            rest.to_string()
                        }
                        None => body,
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, count, log)
    }

    /// One scripted streaming response: chunks are written with a delay
    /// before each, then the connection is closed (or held open when
    /// `hold_open` is set, as a live device would).
    #[derive(Clone)]
    pub struct Script {
        pub content_type: &'static str,
        pub chunks: Vec<(u64, Vec<u8>)>,
        pub hold_open: bool,
    }

    /// Streaming server for event subscriptions: answers `path` with
    /// `script` (after a Digest challenge when `realm` is set; `"reject"`
    /// refuses every password). Other paths get 404. Returns the port and
    /// the number of requests received.
    pub async fn start_streaming(
        path: &'static str,
        realm: Option<&'static str>,
        script: Script,
    ) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = count.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let counter = counter.clone();
                let script = script.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let mut len = 0;
                    loop {
                        let Ok(n) = sock.read(&mut buf[len..]).await else { return };
                        if n == 0 {
                            return;
                        }
                        len += n;
                        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    let req_path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let authed = realm != Some("reject")
                        && text.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization: digest"));
                    if let Some(realm) = realm.filter(|_| !authed) {
                        let resp = format!(
                            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"{realm}\", qop=\"auth\", \
                             nonce=\"abc123\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    if req_path != path {
                        // As a Dahua recorder answers a request it does not take.
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 20\r\nConnection: close\r\n\r\n\
                                  Error\r\nBad Request!\r\n",
                            )
                            .await;
                        return;
                    }
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
                        script.content_type
                    );
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    for (delay, chunk) in &script.chunks {
                        tokio::time::sleep(std::time::Duration::from_millis(*delay)).await;
                        if sock.write_all(chunk).await.is_err() || sock.flush().await.is_err() {
                            return;
                        }
                    }
                    if script.hold_open {
                        // Until the client goes away.
                        let mut sink = [0u8; 64];
                        while matches!(sock.read(&mut sink).await, Ok(n) if n > 0) {}
                    }
                });
            }
        });
        (port, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn creds(port: u16) -> DeviceCredentials {
        DeviceCredentials {
            device_id: 1,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        }
    }

    #[tokio::test]
    async fn answers_a_digest_challenge() {
        let port = testserver::start(vec![("/x?a=1", 200, "hello")], Some("Login to 4H0783")).await;
        let http = DeviceHttp::new(&creds(port), Duration::from_secs(3)).unwrap();
        let r = http.get("/x?a=1").await.unwrap();
        assert!(r.ok());
        assert_eq!(r.body, "hello");
        let missing = http.get("/nope").await.unwrap();
        assert_eq!(missing.status, 404);
    }

    #[tokio::test]
    async fn streams_a_long_response_after_a_digest_challenge() {
        let script = testserver::Script {
            content_type: "multipart/x-mixed-replace; boundary=myboundary",
            chunks: vec![(0, b"part one".to_vec()), (50, b"part two".to_vec())],
            hold_open: true,
        };
        let (port, hits) = testserver::start_streaming("/events?x=1", Some("Login to X"), script).await;
        let http = DeviceHttp::streaming(&creds(port), Duration::from_secs(2)).unwrap();
        let mut stream = http.get_stream("/events?x=1", Duration::from_secs(2)).await.unwrap();
        assert!(stream.ok());
        assert_eq!(stream.content_type, "multipart/x-mixed-replace; boundary=myboundary");
        let mut got = Vec::new();
        while got.len() < 16 {
            let chunk = stream.next_chunk(Duration::from_secs(2)).await.unwrap().unwrap();
            got.extend_from_slice(&chunk);
        }
        assert_eq!(got, b"part onepart two");
        // The device then stays silent: that is an idle timeout, not an end.
        assert!(matches!(stream.next_chunk(Duration::from_millis(200)).await, Err(AppError::Timeout(_))));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2, "one challenge, one authenticated request");
    }

    #[tokio::test]
    async fn streaming_with_a_rejected_password_is_an_auth_error() {
        let script = testserver::Script { content_type: "text/plain", chunks: vec![], hold_open: false };
        let (port, _) = testserver::start_streaming("/events", Some("reject"), script).await;
        let http = DeviceHttp::streaming(&creds(port), Duration::from_secs(2)).unwrap();
        assert!(matches!(http.get_stream("/events", Duration::from_secs(2)).await, Err(AppError::DeviceAuth)));
    }

    #[tokio::test]
    async fn unreachable_device_is_a_device_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let http = DeviceHttp::new(&creds(port), Duration::from_secs(2)).unwrap();
        assert!(matches!(http.get("/").await, Err(AppError::Device(_)) | Err(AppError::Timeout(_))));
    }
}

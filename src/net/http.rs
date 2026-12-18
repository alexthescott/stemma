use super::error::{ClientError, ClientResult};
use super::host::ServerUrl;
use crate::identity::{
    SignFor, SignedHeaders, HDR_BODY, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_SIG_PQ, HDR_TS,
};
use serde_json::Value;
use std::time::Duration;

/// Every agent's TLS settings: the aws-lc-rs provider, which puts post-quantum key exchange first.
pub(crate) fn tls() -> ureq::tls::TlsConfig {
    static PROVIDER: std::sync::OnceLock<std::sync::Arc<rustls::crypto::CryptoProvider>> =
        std::sync::OnceLock::new();
    let provider =
        PROVIDER.get_or_init(|| std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(provider.clone())
        .build()
}

pub struct Http {
    agent: ureq::Agent,
    /// Downloads: a stalled read fails so the transfer retries. Apart from `agent`, because the
    /// server can be silent for minutes after an upload while it hashes what arrived.
    stream: ureq::Agent,
    base: String,
    token: Option<String>,
}

pub struct Reply {
    pub status: u16,
    pub retry_after: Option<u64>,
    /// Parsed JSON body, or `Null` when there was none or it wasn't JSON.
    pub body: Value,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn error_message(&self) -> String {
        match self.body.get("error").and_then(Value::as_str) {
            Some(m) => m.to_owned(),
            None if self.status == 401 => "not signed in".to_owned(),
            None => format!("the server answered with status {}", self.status),
        }
    }

    /// `Ok` for a 2xx reply, otherwise the server's own message, for callers that report text.
    pub fn expect_ok(&self) -> Result<(), String> {
        if self.ok() {
            Ok(())
        } else {
            Err(self.error_message())
        }
    }

    /// The body of a 2xx reply, otherwise the server's own message.
    pub fn into_body(self) -> Result<Value, String> {
        self.expect_ok().map(|()| self.body)
    }

    pub fn error(&self) -> ClientError {
        let message = self.error_message();
        if self.status == 401 {
            ClientError::SignIn(message)
        } else {
            ClientError::Server {
                status: self.status,
                message,
            }
        }
    }
}

/// What every agent shares: this TLS setup, a status code as an answer, and the client's name.
pub fn agent_builder() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .http_status_as_error(false)
        // Never follow: a redirect keeps the request-signature headers (only Authorization and
        // cookies are dropped), so a peer could pass them on to another host. A 3xx is an answer.
        .max_redirects(0)
        .user_agent(format!("stemma/{}", env!("CARGO_PKG_VERSION")))
}

fn build_agent(per_read: Option<Duration>) -> ureq::Agent {
    agent_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30 * 60)))
        .timeout_per_call(per_read)
        .build()
        .into()
}

pub const CHECK_TIMEOUT: Duration = Duration::from_secs(6);

impl Http {
    /// For a request a person is watching: gives up after [`CHECK_TIMEOUT`] in all.
    pub fn quick(server: &ServerUrl, token: Option<String>) -> Self {
        let agent: ureq::Agent = agent_builder()
            .timeout_global(Some(CHECK_TIMEOUT))
            .build()
            .into();
        Self {
            stream: agent.clone(),
            agent,
            base: server.base.clone(),
            token,
        }
    }

    pub fn new(server: &ServerUrl, token: Option<String>) -> Self {
        Self::with_stall_limit(server, token, Duration::from_secs(90))
    }

    pub fn with_stall_limit(server: &ServerUrl, token: Option<String>, stall: Duration) -> Self {
        // No overall cap: a multi-GB file, or the server hashing a finished upload, takes minutes.
        let agent = build_agent(None);
        let stream = build_agent(Some(stall));
        Self {
            agent,
            stream,
            base: server.base.clone(),
            token,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The server is addressed on this computer's loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn targets_this_computer(&self) -> bool {
        let rest = self
            .base
            .split_once("://")
            .map_or(self.base.as_str(), |(_, r)| r);
        let authority = rest.split('/').next().unwrap_or_default();
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or_default(),
            None => authority.split(':').next().unwrap_or_default(),
        };
        matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
    }

    fn auth(&self) -> Option<String> {
        self.token.as_ref().map(|t| format!("Bearer {t}"))
    }

    pub fn get(&self, path: &str) -> ClientResult<Reply> {
        let mut req = self.agent.get(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.call(), &self.base)
    }

    /// Streamed, never held in memory; a non-200 answer becomes the server's error.
    pub fn open(&self, path: &str) -> ClientResult<Box<dyn std::io::Read + Send>> {
        let mut req = self.stream.get(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        let resp = req
            .call()
            .map_err(|e| ClientError::Unreachable(format!("cannot reach {}: {e}", self.base)))?;
        let status = resp.status().as_u16();
        if status != 200 {
            let mut resp = resp;
            let body = resp.body_mut().read_json::<Value>().unwrap_or(Value::Null);
            return Err(Reply {
                status,
                retry_after: None,
                body,
            }
            .error());
        }
        Ok(Box::new(resp.into_body().into_reader()))
    }

    /// `None` unless the server sent exactly the range from `offset`: fetch from the start.
    pub fn open_from(
        &self,
        path: &str,
        offset: u64,
    ) -> ClientResult<Option<Box<dyn std::io::Read + Send>>> {
        let mut req = self
            .stream
            .get(self.url(path))
            .header("range", format!("bytes={offset}-"));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        let resp = req
            .call()
            .map_err(|e| ClientError::Unreachable(format!("cannot reach {}: {e}", self.base)))?;
        let wanted = format!("bytes {offset}-");
        let exact = resp.status().as_u16() == 206
            && resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with(&wanted));
        Ok(
            exact
                .then(|| Box::new(resp.into_body().into_reader()) as Box<dyn std::io::Read + Send>),
        )
    }

    pub fn delete(&self, path: &str) -> ClientResult<Reply> {
        let mut req = self.agent.delete(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.call(), &self.base)
    }

    /// Streamed from disk, never held in memory.
    pub fn put_file(&self, path: &str, file: &std::fs::File) -> ClientResult<Reply> {
        let mut req = self
            .agent
            .put(self.url(path))
            .content_type("application/octet-stream");
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.send(file), &self.base)
    }

    pub fn patch_bytes(&self, path: &str, bytes: &[u8]) -> ClientResult<Reply> {
        let mut req = self
            .agent
            .patch(self.url(path))
            .content_type("application/octet-stream");
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.send(bytes), &self.base)
    }

    /// Node-to-node, no bearer token. `target` is path plus query; the body goes exactly as signed.
    pub fn signed(
        &self,
        method: &str,
        target: &str,
        body: Option<&Value>,
        signer: &SignFor<'_>,
        now: u64,
    ) -> ClientResult<Reply> {
        let bytes = match body {
            Some(b) => serde_json::to_vec(b).map_err(|e| ClientError::Invalid(e.to_string()))?,
            None => Vec::new(),
        };
        let h = signer
            .key
            .sign_request(method, target, &bytes, now, signer.to);
        let result = if method.eq_ignore_ascii_case("GET") {
            with_signature(self.agent.get(self.url(target)), &h).call()
        } else {
            with_signature(self.agent.post(self.url(target)), &h)
                .content_type("application/json")
                .send(&bytes[..])
        };
        finish(result, &self.base)
    }

    /// The signature covers the body's hash.
    pub fn signed_put_bytes(
        &self,
        target: &str,
        bytes: &[u8],
        signer: &SignFor<'_>,
        now: u64,
    ) -> ClientResult<Reply> {
        let h = signer
            .key
            .sign_request("PUT", target, bytes, now, signer.to);
        let result = with_signature(self.agent.put(self.url(target)), &h)
            .content_type("application/octet-stream")
            .send(bytes);
        finish(result, &self.base)
    }

    /// Refused if longer than `max`.
    pub fn signed_get_bytes(
        &self,
        target: &str,
        signer: &SignFor<'_>,
        now: u64,
        max: u64,
    ) -> ClientResult<Vec<u8>> {
        use std::io::Read;
        let h = signer.key.sign_request("GET", target, b"", now, signer.to);
        let mut resp = with_signature(self.agent.get(self.url(target)), &h)
            .call()
            .map_err(|e| ClientError::Unreachable(format!("cannot reach {}: {e}", self.base)))?;
        let status = resp.status().as_u16();
        if status != 200 {
            let body = resp.body_mut().read_json::<Value>().unwrap_or(Value::Null);
            return Err(Reply {
                status,
                retry_after: None,
                body,
            }
            .error());
        }
        let mut out = Vec::new();
        resp.into_body()
            .into_reader()
            .take(max + 1)
            .read_to_end(&mut out)
            .map_err(|e| ClientError::Unreachable(format!("download interrupted: {e}")))?;
        if out.len() as u64 > max {
            return Err(ClientError::Refused(
                "the peer sent an object larger than allowed".into(),
            ));
        }
        Ok(out)
    }

    pub fn post_json(&self, path: &str, body: &Value) -> ClientResult<Reply> {
        let mut req = self.agent.post(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.send_json(body), &self.base)
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Asks `server` which node it is, quickly and without a token. `None` when it does not answer;
/// `Some(None)` when it answers but names no node (an older node, or not a node at all).
pub fn probe_node(server: &ServerUrl) -> Option<Option<String>> {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        agent_builder()
            .timeout_global(Some(PROBE_TIMEOUT))
            .build()
            .into()
    });
    let mut resp = agent
        .get(format!("{}/api/instance", server.base))
        .call()
        .ok()?;
    let body = resp.body_mut().read_json::<Value>().unwrap_or(Value::Null);
    Some(body.get("node").and_then(Value::as_str).map(str::to_owned))
}

fn with_signature<B>(req: ureq::RequestBuilder<B>, h: &SignedHeaders) -> ureq::RequestBuilder<B> {
    let req = req
        .header(HDR_NODE, &h.node)
        .header(HDR_TS, h.ts.to_string())
        .header(HDR_NONCE, &h.nonce)
        .header(HDR_BODY, &h.body)
        .header(HDR_SIG, &h.sig);
    match &h.sig_pq {
        Some(sig) => req.header(HDR_SIG_PQ, sig),
        None => req,
    }
}

fn finish(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    base: &str,
) -> ClientResult<Reply> {
    let mut resp =
        result.map_err(|e| ClientError::Unreachable(format!("cannot reach {base}: {e}")))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let body = resp.body_mut().read_json::<Value>().unwrap_or(Value::Null);
    Ok(Reply {
        status,
        retry_after,
        body,
    })
}

/// Percent-encodes a value for use in a URL path segment or query value.
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_loopback_addresses_are_this_computer() {
        let at = |base: &str| {
            super::Http {
                agent: super::build_agent(None),
                stream: super::build_agent(None),
                base: base.to_owned(),
                token: None,
            }
            .targets_this_computer()
        };
        assert!(at("http://127.0.0.1:9000"));
        assert!(at("http://localhost:9000"));
        assert!(at("http://LOCALHOST"));
        assert!(at("http://[::1]:9000"));
        assert!(!at("http://127.0.0.1.example.com:9000"));
        assert!(!at("https://stemma.example.com"));
        assert!(!at("http://192.168.1.5:9000"));
        assert!(!at("http://localhost.evil:9000"));
    }

    #[test]
    fn a_failed_reply_hands_back_the_servers_own_words() {
        let reply = |status, body| Reply {
            status,
            retry_after: None,
            body,
        };
        let bad = reply(409, serde_json::json!({"error": "name taken"}));
        assert_eq!(bad.expect_ok(), Err("name taken".to_owned()));
        assert_eq!(bad.into_body(), Err("name taken".to_owned()));
        assert_eq!(
            reply(500, Value::Null).expect_ok(),
            Err("the server answered with status 500".to_owned())
        );
        let good = reply(200, serde_json::json!({"a": 1}));
        assert_eq!(good.expect_ok(), Ok(()));
        assert_eq!(good.into_body(), Ok(serde_json::json!({"a": 1})));
    }

    #[test]
    fn tls_offers_the_post_quantum_hybrid_key_exchange_first() {
        let provider = super::tls();
        let provider = provider
            .unversioned_rustls_crypto_provider()
            .as_ref()
            .expect("tls() sets a provider");
        let first = provider.kx_groups.first().map(|g| g.name());
        assert_eq!(first, Some(rustls::NamedGroup::X25519MLKEM768));
    }

    use super::{enc, ClientError, Reply};
    use serde_json::{json, Value};

    #[test]
    fn a_reply_error_is_sign_in_for_401_and_server_otherwise() {
        let reply = |status, body| Reply {
            status,
            retry_after: None,
            body,
        };
        assert_eq!(
            reply(401, Value::Null).error(),
            ClientError::SignIn("not signed in".into())
        );
        assert_eq!(
            reply(404, json!({ "error": "no such project" })).error(),
            ClientError::Server {
                status: 404,
                message: "no such project".into()
            }
        );
        assert_eq!(
            reply(500, Value::Null).error().to_string(),
            "the server answered with status 500"
        );
    }

    #[test]
    fn encodes_everything_but_unreserved_characters() {
        assert_eq!(enc("Song 1/final.wav"), "Song%201%2Ffinal.wav");
        assert_eq!(enc("alex@laptop"), "alex%40laptop");
        assert_eq!(enc("a-b_c.d~e"), "a-b_c.d~e");
        assert_eq!(enc("日本"), "%E6%97%A5%E6%9C%AC");
        assert_eq!(enc("?&=#%"), "%3F%26%3D%23%25");
    }

    #[test]
    fn a_download_that_goes_silent_fails_instead_of_hanging() {
        use super::{Duration, Http};
        use std::io::{Read, Write};
        // A server that promises 1000 bytes, sends 10, then holds the connection open and silent.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n0123456789",
                );
                std::thread::sleep(Duration::from_secs(30));
            }
        });
        let server =
            super::super::host::parse_server_url(&format!("http://127.0.0.1:{port}")).unwrap();
        let http = Http::with_stall_limit(&server, None, Duration::from_secs(1));
        let mut body = http.open("/api/file").unwrap();
        let started = std::time::Instant::now();
        let mut out = Vec::new();
        let err = body.read_to_end(&mut out);
        assert!(err.is_err(), "a silent body must end in an error, not wait");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_redirect_is_returned_not_followed() {
        use super::Http;
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let elsewhere_port = elsewhere.local_addr().unwrap().port();
        let reached = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&reached);
        elsewhere.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            for _ in 0..50 {
                if elsewhere.accept().is_ok() {
                    flag.store(true, Ordering::Release);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = peer.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{elsewhere_port}/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
        });
        let server =
            super::super::host::parse_server_url(&format!("http://127.0.0.1:{port}")).unwrap();
        let reply = Http::new(&server, None).get("/api/peer/hello").unwrap();
        assert_eq!(reply.status, 307);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !reached.load(Ordering::Acquire),
            "the redirect was followed"
        );
    }
}

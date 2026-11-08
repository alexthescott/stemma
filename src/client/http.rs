//! A small blocking JSON client for the Stemma API.

use super::error::{ClientError, ClientResult};
use super::host::ServerUrl;
use serde_json::Value;
use std::time::Duration;

pub struct Http {
    agent: ureq::Agent,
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

    /// The server's `{"error": "..."}` message, or a generic one for the status.
    pub fn error_message(&self) -> String {
        match self.body.get("error").and_then(Value::as_str) {
            Some(m) => m.to_owned(),
            None if self.status == 401 => "not signed in".to_owned(),
            None => format!("the server answered with status {}", self.status),
        }
    }

    /// The error this reply stands for: a refused sign-in (401) or any other server error.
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

impl Http {
    pub fn new(server: &ServerUrl, token: Option<String>) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // No overall cap: a multi-GB file takes as long as it takes. The server answering a
            // finished upload can itself take minutes (it hashes and stores the whole file).
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30 * 60)))
            .user_agent(format!("stemma/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            base: server.base.clone(),
            token,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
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

    /// GET a body as a stream (a file download): never held in memory. A non-200 answer is
    /// turned into the server's error message.
    pub fn open(&self, path: &str) -> ClientResult<Box<dyn std::io::Read + Send>> {
        let mut req = self.agent.get(self.url(path));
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

    pub fn delete(&self, path: &str) -> ClientResult<Reply> {
        let mut req = self.agent.delete(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.call(), &self.base)
    }

    /// PUT a whole file as the request body (streamed from disk, never held in memory).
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

    /// PATCH a slice of a file (one piece of a resumable upload).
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

    /// A request signed with this node's key (node-to-node calls; no bearer token). The body,
    /// if any, is sent as JSON exactly as signed. `target` is the path plus query.
    pub fn signed(
        &self,
        method: &str,
        target: &str,
        body: Option<&Value>,
        key: &crate::peer::identity::NodeKey,
        now: u64,
    ) -> ClientResult<Reply> {
        use crate::peer::identity::{HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS};
        let bytes = match body {
            Some(b) => serde_json::to_vec(b).map_err(|e| ClientError::Invalid(e.to_string()))?,
            None => Vec::new(),
        };
        let h = key.sign_request(method, target, &bytes, now);
        let result = if method.eq_ignore_ascii_case("GET") {
            self.agent
                .get(self.url(target))
                .header(HDR_NODE, &h.node)
                .header(HDR_TS, h.ts.to_string())
                .header(HDR_NONCE, &h.nonce)
                .header(HDR_SIG, &h.sig)
                .call()
        } else {
            self.agent
                .post(self.url(target))
                .header(HDR_NODE, &h.node)
                .header(HDR_TS, h.ts.to_string())
                .header(HDR_NONCE, &h.nonce)
                .header(HDR_SIG, &h.sig)
                .content_type("application/json")
                .send(&bytes[..])
        };
        finish(result, &self.base)
    }

    /// A signed PUT of raw bytes (one object of a push). The signature covers the body's hash.
    pub fn signed_put_bytes(
        &self,
        target: &str,
        bytes: &[u8],
        key: &crate::peer::identity::NodeKey,
        now: u64,
    ) -> ClientResult<Reply> {
        use crate::peer::identity::{HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS};
        let h = key.sign_request("PUT", target, bytes, now);
        let result = self
            .agent
            .put(self.url(target))
            .header(HDR_NODE, &h.node)
            .header(HDR_TS, h.ts.to_string())
            .header(HDR_NONCE, &h.nonce)
            .header(HDR_SIG, &h.sig)
            .content_type("application/octet-stream")
            .send(bytes);
        finish(result, &self.base)
    }

    /// A signed GET whose body is raw bytes, refused if longer than `max`.
    pub fn signed_get_bytes(
        &self,
        target: &str,
        key: &crate::peer::identity::NodeKey,
        now: u64,
        max: u64,
    ) -> ClientResult<Vec<u8>> {
        use crate::peer::identity::{HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS};
        use std::io::Read;
        let h = key.sign_request("GET", target, b"", now);
        let mut resp = self
            .agent
            .get(self.url(target))
            .header(HDR_NODE, &h.node)
            .header(HDR_TS, h.ts.to_string())
            .header(HDR_NONCE, &h.nonce)
            .header(HDR_SIG, &h.sig)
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
}

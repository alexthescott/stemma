//! A small blocking JSON client for the Stemma API.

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
}

impl Http {
    pub fn new(server: &ServerUrl, token: Option<String>) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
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

    pub fn get(&self, path: &str) -> Result<Reply, String> {
        let mut req = self.agent.get(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.call(), &self.base)
    }

    pub fn delete(&self, path: &str) -> Result<Reply, String> {
        let mut req = self.agent.delete(self.url(path));
        if let Some(a) = self.auth() {
            req = req.header("authorization", a);
        }
        finish(req.call(), &self.base)
    }

    pub fn post_json(&self, path: &str, body: &Value) -> Result<Reply, String> {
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
) -> Result<Reply, String> {
    let mut resp = result.map_err(|e| format!("cannot reach {base}: {e}"))?;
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

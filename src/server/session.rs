//! Sessions, CSRF protection and login rate limiting.
//!
//! Session tokens are 256-bit random values; only their BLAKE3 hash is stored.
//! CSRF tokens are derived from the session token, so they need no storage.

use super::error::ApiError;
use super::AppState;
use crate::repo::Role;
use axum::extract::{Extension, Request, State};
use axum::http::{header, HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const COOKIE_NAME: &str = "stemma_session";
pub const SESSION_TTL_SECS: u64 = 30 * 24 * 3600;
/// An admin's session ends sooner: it carries power over the whole node, and a browser left
/// signed in for a month is the easiest way to lend it.
pub const ADMIN_SESSION_SECS: u64 = 12 * 3600;

/// How long a session for `role` may last, given what the way in allows (`wanted`).
pub fn ttl_for(role: Role, wanted: u64) -> u64 {
    if role == Role::Admin {
        wanted.min(ADMIN_SESSION_SECS)
    } else {
        wanted
    }
}
/// Failures in a row (within `FAILURE_WINDOW`) before the limiter starts making callers wait.
const MAX_FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(300);
/// Past `MAX_FAILURES`, the wait since the last failure starts here and doubles with each more.
const BASE_DELAY: Duration = Duration::from_secs(5);
/// ...and never grows past this, so anyone who keeps a known name busy only ever costs its
/// owner about a minute, not the full window.
const MAX_DELAY: Duration = Duration::from_secs(60);

/// How long after its last failure a key that has failed `failures` times must be left alone.
/// Whole seconds to wait, rounded up, and never "try again in 0 seconds".
fn retry_after_secs(left: Duration) -> u64 {
    (left.as_secs() + u64::from(left.subsec_nanos() > 0)).max(1)
}

fn required_delay(failures: usize) -> Duration {
    if failures < MAX_FAILURES {
        return Duration::ZERO;
    }
    let doublings = u32::try_from(failures - MAX_FAILURES).map_or(16, |d| d.min(16));
    BASE_DELAY.saturating_mul(1 << doublings).min(MAX_DELAY)
}

#[derive(Clone, Debug)]
pub struct Session {
    pub user_id: i64,
    pub name: String,
    pub role: Role,
    /// Empty for token callers: CSRF only exists because browsers attach cookies by themselves.
    pub csrf: String,
    /// Set when the caller authenticated with an API token (not a cookie).
    pub token_id: Option<i64>,
}

/// The caller, as far as access checks are concerned.
#[derive(Clone, Copy, Debug)]
pub struct Who {
    pub user_id: i64,
    pub role: Role,
}

impl Session {
    pub fn who(&self) -> Who {
        Who {
            user_id: self.user_id,
            role: self.role,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    crate::model::to_hex(&bytes)
}

pub fn token_hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

pub fn csrf_for(token: &str) -> String {
    crate::model::to_hex(&blake3::derive_key(
        "stemma csrf token v1",
        token.as_bytes(),
    ))
}

/// Constant-time comparison (BLAKE3 hash equality is constant time).
pub(super) fn secrets_equal(a: &str, b: &str) -> bool {
    blake3::hash(a.as_bytes()) == blake3::hash(b.as_bytes())
}

pub fn session_cookie(token: &str, secure: bool) -> String {
    let mut c = format!(
        "{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SECS}"
    );
    if secure {
        c.push_str("; Secure");
    }
    c
}

pub fn clear_cookie(secure: bool) -> String {
    let mut c = format!("{COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    if secure {
        c.push_str("; Secure");
    }
    c
}

/// `Secure` is set when we are told the client connection was HTTPS
/// (TLS is terminated by a proxy; the app itself speaks plain HTTP).
pub fn is_https(headers: &HeaderMap, force: bool) -> bool {
    force
        || headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("https"))
}

/// The value of cookie `name`, if the request carries a non-empty one.
pub(super) fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k == name && !v.is_empty()).then_some(v)
    })
}

pub fn cookie_token(headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, COOKIE_NAME).map(str::to_owned)
}

/// Rejects cross-site login attempts: if the browser sent an Origin, its host
/// must match the Host header.
pub fn origin_matches_host(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let origin_host = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| host == origin_host)
}

/// Most keys the limiter remembers. Keys include attacker-chosen text (names, addresses), so
/// without a cap a script cycling through them grows memory without limit.
const MAX_TRACKED_KEYS: usize = 20_000;

#[derive(Default)]
pub struct RateLimiter {
    failures: HashMap<String, Vec<Instant>>,
}

impl RateLimiter {
    /// `Err(retry_after_secs)` while the key is locked out.
    pub fn check(&mut self, key: &str, now: Instant) -> Result<(), u64> {
        let Some(list) = self.failures.get_mut(key) else {
            return Ok(());
        };
        list.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
        if let Some(last) = list.last() {
            let delay = required_delay(list.len());
            let waited = now.duration_since(*last);
            if waited < delay {
                return Err(retry_after_secs(delay - waited));
            }
        }
        if list.is_empty() {
            self.failures.remove(key);
        }
        Ok(())
    }

    /// Counts one attempt against every key, unless any of them is already locked out. Checking
    /// and counting are one step, made before the slow password check: counting only after a
    /// failure lets a burst of parallel requests all pass before the first failure lands.
    pub fn begin_attempt(&mut self, keys: &[String], now: Instant) -> Result<(), u64> {
        for key in keys {
            self.check(key, now)?;
        }
        for key in keys {
            self.record_failure(key, now);
        }
        Ok(())
    }

    /// Takes back the most recent attempt on this key, because it turned out to be a good one.
    pub fn forgive_latest(&mut self, key: &str) {
        if let Some(list) = self.failures.get_mut(key) {
            list.pop();
            if list.is_empty() {
                self.failures.remove(key);
            }
        }
    }

    pub fn record_failure(&mut self, key: &str, now: Instant) {
        if self.failures.len() >= MAX_TRACKED_KEYS && !self.failures.contains_key(key) {
            self.make_room(now);
        }
        self.failures.entry(key.to_owned()).or_default().push(now);
    }

    /// Drops keys whose failures have all aged out; if that frees too little, the quietest
    /// tenth (by most recent failure) goes too.
    fn make_room(&mut self, now: Instant) {
        self.failures.retain(|_, l| {
            l.last()
                .is_some_and(|t| now.duration_since(*t) < FAILURE_WINDOW)
        });
        if self.failures.len() >= MAX_TRACKED_KEYS {
            let mut by_age: Vec<(Instant, String)> = self
                .failures
                .iter()
                .filter_map(|(k, l)| l.last().map(|t| (*t, k.clone())))
                .collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take(MAX_TRACKED_KEYS / 10) {
                self.failures.remove(&k);
            }
        }
    }

    #[cfg(test)]
    pub fn tracked(&self) -> usize {
        self.failures.len()
    }

    pub fn reset(&mut self, key: &str) {
        self.failures.remove(key);
    }
}

/// Resolves the caller's IP from the connection, not from forwarded headers, which a client
/// could forge to dodge the limiter. With `client_ip_header` configured, a connection from this
/// computer (where the proxy runs) is believed about the visitor's address. Only with
/// `trust_proxy` (we sit behind our own reverse proxy) is the last `X-Forwarded-For` entry used:
/// the one the proxy itself appended.
pub async fn client_ip(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip());
    let peer = peer_ip.map(|ip| ip.to_string());
    let from_header = state
        .exposure()
        .client_ip(req.headers(), peer_ip.is_some_and(|ip| ip.is_loopback()));
    let ip = if let Some(visitor) = from_header {
        Some(visitor.to_string())
    } else if state.0.opts.trust_proxy {
        forwarded_ip(req.headers()).or(peer)
    } else {
        peer
    };
    req.extensions_mut().insert(ClientIp(
        ip.map_or_else(|| "unknown".to_owned(), |i| limiter_ip(&i)),
    ));
    next.run(req).await
}

/// An IPv6 address as its /64 network. One subscriber normally gets a whole /64, so keying on the
/// full address would let a single machine mint a fresh identity for every attempt.
pub fn limiter_ip(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        _ => ip.to_owned(),
    }
}

/// Last entry of `X-Forwarded-For`, if it parses as an IP address.
pub fn forwarded_ip(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-forwarded-for")?.to_str().ok()?;
    let last = raw.rsplit(',').next()?.trim();
    last.parse::<std::net::IpAddr>()
        .ok()
        .map(|ip| ip.to_string())
}

/// The token from `Authorization: Bearer <token>`, if that header is present.
/// `Some("")` means the header was there but unusable (wrong scheme or empty).
pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().unwrap_or("");
    let (scheme, rest) = raw.split_once(' ').unwrap_or((raw, ""));
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(rest.trim().to_owned())
    } else {
        Some(String::new())
    }
}

/// API tokens are `stm_` + 64 hex digits; anything else is rejected before touching the database.
pub fn looks_like_api_token(t: &str) -> bool {
    t.strip_prefix(API_TOKEN_PREFIX)
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub const API_TOKEN_PREFIX: &str = "stm_";

pub fn generate_api_token() -> String {
    format!("{API_TOKEN_PREFIX}{}", generate_token())
}

/// Requires a live session (cookie) or API token (bearer). Cookie callers must also send a
/// matching `X-CSRF-Token` on unsafe methods; token callers need not, since a browser never
/// attaches an `Authorization` header by itself. If an `Authorization` header is present it is
/// the only credential considered: a bad token is a 401, never a fallback to the cookie.
pub async fn require_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(presented) = bearer_token(req.headers()) {
        let ip = req
            .extensions()
            .get::<ClientIp>()
            .map_or_else(|| "unknown".to_owned(), |c| c.0.clone());
        let key = format!("tok:{ip}");
        if let Err(wait) = state.limiter().check(&key, Instant::now()) {
            return Err(ApiError::too_many(
                format!("too many invalid tokens; try again in {wait}s"),
                wait,
            ));
        }
        let found = if looks_like_api_token(&presented) {
            let hash = token_hash(&presented);
            state.with_read(move |r| r.api_token_lookup(&hash)).await?
        } else {
            None
        };
        let owner = match found {
            Some((owner, stale)) => {
                if stale {
                    let id = owner.token_id;
                    state.with_repo(move |r| r.touch_api_token(id)).await?;
                }
                Some(owner)
            }
            None => None,
        };
        let Some(owner) = owner else {
            state.limiter().record_failure(&key, Instant::now());
            return Err(ApiError::unauthorized());
        };
        req.extensions_mut().insert(Session {
            user_id: owner.user_id,
            name: owner.user,
            role: owner.role,
            csrf: String::new(),
            token_id: Some(owner.token_id),
        });
        return Ok(next.run(req).await);
    }

    let token = cookie_token(req.headers()).ok_or_else(ApiError::unauthorized)?;
    let hash = token_hash(&token);
    let found = state.with_read(move |r| r.session_user(&hash)).await?;
    let (user_id, name, role) = found.ok_or_else(ApiError::unauthorized)?;
    let csrf = csrf_for(&token);

    if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        let sent = req
            .headers()
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !secrets_equal(sent, &csrf) {
            return Err(ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                "missing or invalid CSRF token",
            ));
        }
    }
    req.extensions_mut().insert(Session {
        user_id,
        name,
        role,
        csrf,
        token_id: None,
    });
    Ok(next.run(req).await)
}

/// For routes that act on the host computer itself: its admin, at a browser.
/// Only from a browser on that computer: the admin on a phone, or through `tailscale serve`, has
/// no Stemma of their own on that side, and the host's disk is not theirs to browse from afar.
pub async fn require_host_admin(
    Extension(session): Extension<Session>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    super::accounts::require_admin_browser(&session)?;
    if !super::locality::is_local(req.extensions().get(), req.headers()) {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "this computer's folders can only be managed from a browser on this computer",
        ));
    }
    Ok(next.run(req).await)
}

/// What a change to this computer answers when the browser has not confirmed with a passkey yet.
/// The page runs the check (`/api/webauthn/confirm/*`) and sends the change again.
pub const NEEDS_PASSKEY: &str = "passkey";

/// Largest body looked at to decide whether a change only reduces harm.
const HARM_BODY_MAX: usize = 4096;

/// Whether this change to a paired node only takes something away, so it may come from any device:
/// turning "sign in with this node" off, turning cloning off for a pairing, setting a pairing back
/// to a different person's, or unpairing. Returns the request (its body put back) and a short
/// description when it qualifies. Turning anything on never qualifies.
async fn harm_reducing(req: Request) -> Result<(Request, Option<&'static str>), ApiError> {
    let path = req.uri().path().to_owned();
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let ["api", "nodes", _peer, rest @ ..] = seg.as_slice() else {
        return Ok((req, None));
    };
    if req.method() == Method::DELETE && rest.is_empty() {
        return Ok((req, Some("unpaired a node")));
    }
    let (what, key, wanted): (&'static str, &str, serde_json::Value) = match (req.method(), rest) {
        (&Method::POST, ["signin"]) => {
            ("turned off signing in with a node", "allowed", false.into())
        }
        (&Method::POST, ["cloning"]) => ("turned off cloning for a node", "allowed", false.into()),
        (&Method::POST, ["kind"]) => (
            "set a node's pairing to a different person's",
            "kind",
            "other".into(),
        ),
        _ => return Ok((req, None)),
    };
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, HARM_BODY_MAX)
        .await
        .map_err(|_| {
            ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "request body too large",
            )
        })?;
    let reducing = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .is_some_and(|v| v.get(key) == Some(&wanted));
    let req = Request::from_parts(parts, axum::body::Body::from(bytes));
    Ok((req, reducing.then_some(what)))
}

/// For changes to this computer: its storage and previews, the nodes it trusts, its accounts and
/// its linked folders. Reads pass through to the handler's own checks. A change needs an admin at
/// a browser on this computer who confirmed with a `localhost` passkey in the last
/// `CONFIRMATION_TTL`. Header checks alone cannot rule out a proxy on this machine that disguises
/// a remote browser as a local one; a passkey made for `localhost` can only be used by a browser
/// that really is at `localhost`. The command line, which needs the data folder itself, is the
/// way in when no passkey is at hand.
pub async fn require_machine_admin(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(next.run(req).await);
    }
    super::accounts::require_admin_browser(&session)?;
    // Changes that only reduce harm and destroy nothing work from any device the admin is signed
    // in on: they can't be used to take anything over, and being locked out of them on a phone is
    // the wrong way round when something has gone wrong.
    let (req, reducing) = harm_reducing(req).await?;
    if let Some(what) = reducing {
        log_info!(
            "security",
            "admin {} changed this node from another device: {what}",
            session.name
        );
        return Ok(next.run(req).await);
    }
    if !super::locality::is_local(req.extensions().get(), req.headers()) {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "this computer's settings can only be changed from a browser on it",
        ));
    }
    if !state.is_confirmed(&session.csrf) {
        let body = serde_json::json!({
            "error": "confirm with a passkey on this computer first",
            "needs": NEEDS_PASSKEY,
        });
        return Ok((axum::http::StatusCode::FORBIDDEN, axum::Json(body)).into_response());
    }
    Ok(next.run(req).await)
}

fn set_header(h: &mut HeaderMap, name: &'static str, value: &'static str) {
    if !h.contains_key(name) {
        h.insert(name, axum::http::HeaderValue::from_static(value));
    }
}

/// Headers for every response. File responses set their own stricter CSP first.
pub async fn security_headers(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let https = is_https(req.headers(), state.0.opts.secure_cookies);
    let mut res = next.run(req).await;
    if is_api {
        res = generic_body_rejection(res);
    }
    let h = res.headers_mut();
    if https {
        // Browsers ignore this over plain HTTP, so a forged forwarded-proto header gains nothing.
        set_header(
            h,
            "strict-transport-security",
            "max-age=31536000; includeSubDomains",
        );
    }
    set_baseline_headers(h, is_api);
    res
}

/// axum's body extractors refuse with plain text naming serde fields ("missing field `password`").
/// That fingerprints the stack and schema, so an API caller gets one generic JSON error instead.
fn generic_body_rejection(res: Response) -> Response {
    let plain = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/plain"));
    let refused = matches!(res.status().as_u16(), 400 | 415 | 422);
    if plain && refused {
        return ApiError::new(res.status(), "invalid request body").into_response();
    }
    res
}

/// The headers every response carries, unless the handler already chose its own stricter ones.
pub(super) fn set_baseline_headers(h: &mut HeaderMap, is_api: bool) {
    if is_api {
        // Account data and CSRF tokens must never sit in a shared cache.
        set_header(h, "cache-control", "no-store");
    }
    set_header(h, "x-content-type-options", "nosniff");
    set_header(h, "referrer-policy", "no-referrer");
    set_header(h, "x-frame-options", "DENY");
    set_header(
        h,
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    );
    set_header(
        h,
        "content-security-policy",
        "default-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; \
         style-src 'self'; script-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_wait_rounds_up_to_whole_seconds_and_is_never_zero() {
        assert_eq!(retry_after_secs(Duration::from_millis(1)), 1);
        assert_eq!(retry_after_secs(Duration::ZERO), 1);
        assert_eq!(retry_after_secs(Duration::from_secs(2)), 2);
        assert_eq!(retry_after_secs(Duration::from_millis(2_001)), 3);
    }

    #[test]
    fn tokens_are_random_hex_and_hashed() {
        let a = generate_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, generate_token());
        assert_ne!(token_hash(&a), a);
        assert_eq!(token_hash(&a), token_hash(&a));
        assert_ne!(csrf_for(&a), a);
        assert_ne!(csrf_for(&a), token_hash(&a));
    }

    #[test]
    fn an_admin_session_is_short_and_nobody_elses_changes() {
        assert_eq!(ttl_for(Role::Admin, SESSION_TTL_SECS), ADMIN_SESSION_SECS);
        assert_eq!(ttl_for(Role::Admin, 60), 60, "never lengthened");
        assert_eq!(ttl_for(Role::Member, SESSION_TTL_SECS), SESSION_TTL_SECS);
    }

    #[test]
    fn cookie_flags() {
        let c = session_cookie("abc", false);
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Lax") && !c.contains("Secure"));
        assert!(session_cookie("abc", true).contains("; Secure"));
    }

    #[test]
    fn parses_cookie_header() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            "a=1; stemma_session=tok; b=2".parse().unwrap(),
        );
        assert_eq!(cookie_token(&h).as_deref(), Some("tok"));
        h.insert(header::COOKIE, "other=1".parse().unwrap());
        assert_eq!(cookie_token(&h), None);
    }

    #[test]
    fn https_detection() {
        let mut h = HeaderMap::new();
        assert!(!is_https(&h, false));
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(is_https(&h, false));
        assert!(is_https(&HeaderMap::new(), true));
    }

    #[test]
    fn forwarded_ip_takes_the_proxys_entry_and_only_real_addresses() {
        let mk = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", v.parse().unwrap());
            h
        };
        assert_eq!(
            forwarded_ip(&mk("203.0.113.9")).as_deref(),
            Some("203.0.113.9")
        );
        // A client-supplied prefix is ignored; the proxy's appended entry wins.
        assert_eq!(
            forwarded_ip(&mk("1.1.1.1, 2.2.2.2, 203.0.113.9")).as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(
            forwarded_ip(&mk("2001:db8::1")).as_deref(),
            Some("2001:db8::1")
        );
        for junk in ["", "not-an-ip", "1.1.1.1, evil", "1.1.1.1,", "<script>"] {
            assert_eq!(forwarded_ip(&mk(junk)), None, "{junk:?}");
        }
        assert_eq!(forwarded_ip(&HeaderMap::new()), None);
    }

    #[test]
    fn origin_check() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert!(origin_matches_host(&h), "no Origin header is fine");
        h.insert(header::ORIGIN, "http://localhost:8080".parse().unwrap());
        assert!(origin_matches_host(&h));
        h.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
        assert!(!origin_matches_host(&h));
    }

    #[test]
    fn rate_limiter_makes_callers_wait_after_five_failures_and_resets() {
        let mut l = RateLimiter::default();
        let t = Instant::now();
        for _ in 0..5 {
            assert!(l.check("ip", t).is_ok());
            l.record_failure("ip", t);
        }
        let wait = l.check("ip", t).unwrap_err();
        assert_eq!(wait, 5, "the first wait is short");
        assert!(l.check("other", t).is_ok());
        assert!(
            l.check("ip", t + FAILURE_WINDOW + Duration::from_secs(1))
                .is_ok(),
            "window expires"
        );
        l.reset("ip");
        assert!(l.check("ip", t).is_ok());
    }
}

#[cfg(test)]
mod limiter_tests {
    use super::*;

    #[test]
    fn the_wait_grows_with_each_failure_but_is_capped_and_never_a_hard_lock() {
        let secs = |n| required_delay(n).as_secs();
        assert_eq!(secs(4), 0);
        assert_eq!([secs(5), secs(6), secs(7), secs(8)], [5, 10, 20, 40]);
        assert_eq!([secs(9), secs(10), secs(1000)], [60, 60, 60]);

        // A name that keeps being guessed at is usable again a minute after the last guess,
        // although every one of those failures is still inside the window.
        let mut l = RateLimiter::default();
        let t = Instant::now();
        for _ in 0..12 {
            l.record_failure("user:ann", t);
        }
        assert_eq!(l.check("user:ann", t).unwrap_err(), 60);
        assert_eq!(
            l.check("user:ann", t + Duration::from_secs(45))
                .unwrap_err(),
            15
        );
        assert!(l.check("user:ann", t + Duration::from_secs(60)).is_ok());
        assert!(l.failures["user:ann"].len() == 12, "still remembered");
    }

    #[test]
    fn the_limiter_forgets_old_keys_instead_of_growing_forever() {
        let mut l = RateLimiter::default();
        let t0 = Instant::now();
        for i in 0..MAX_TRACKED_KEYS + 500 {
            l.record_failure(&format!("user:{i}"), t0);
        }
        assert!(l.tracked() <= MAX_TRACKED_KEYS, "{}", l.tracked());
        // Aged-out keys go first.
        let mut l = RateLimiter::default();
        for i in 0..MAX_TRACKED_KEYS {
            l.record_failure(&format!("user:{i}"), t0);
        }
        l.record_failure("fresh", t0 + FAILURE_WINDOW + Duration::from_secs(1));
        assert_eq!(l.tracked(), 1);
    }

    #[test]
    fn an_attempt_counts_before_its_result_is_known() {
        let mut l = RateLimiter::default();
        let t = Instant::now();
        let keys = ["ip".to_owned(), "user:ann".to_owned()];
        for _ in 0..MAX_FAILURES {
            assert!(l.begin_attempt(&keys, t).is_ok());
        }
        // A sixth request in the same burst is refused though no attempt has failed yet.
        assert!(l.begin_attempt(&keys, t).is_err());
    }

    #[test]
    fn a_locked_key_counts_nothing_against_the_others() {
        let mut l = RateLimiter::default();
        let t = Instant::now();
        for _ in 0..MAX_FAILURES {
            l.record_failure("user:ann", t);
        }
        let keys = ["ip".to_owned(), "user:ann".to_owned()];
        assert!(l.begin_attempt(&keys, t).is_err());
        assert_eq!(l.failures.get("ip"), None);
    }

    #[test]
    fn a_good_sign_in_takes_back_only_its_own_attempt() {
        let mut l = RateLimiter::default();
        let t = Instant::now();
        for _ in 0..3 {
            l.record_failure("ip", t);
        }
        l.forgive_latest("ip");
        assert_eq!(l.failures["ip"].len(), 2);
        l.forgive_latest("ip");
        l.forgive_latest("ip");
        l.forgive_latest("never seen");
        assert_eq!(l.tracked(), 0);
    }

    #[test]
    fn ipv6_addresses_share_a_limit_per_64() {
        assert_eq!(
            limiter_ip("2001:db8:1:2:aaaa:bbbb:cccc:dddd"),
            limiter_ip("2001:db8:1:2::1")
        );
        assert_ne!(limiter_ip("2001:db8:1:3::1"), limiter_ip("2001:db8:1:2::1"));
        assert_eq!(limiter_ip("203.0.113.9"), "203.0.113.9");
    }
}

//! `GET /api/events`: a stream that says "something changed, look again".
//!
//! Events carry a kind and, at most, the random id of the page that made the change (`x-stemma-page`,
//! so that page can skip the echo of its own work). No names, paths or account ids: there is
//! nothing in them to leak between accounts and nothing to log. A page that hears one fetches what it shows again;
//! a page that missed one (a dropped connection) loses nothing, because it fetches on reconnect.
//!
//! Kinds: `hello` (sent first, so a page knows the stream is live), `sync` (a change was made
//! through this server: a snapshot, an upload, an edit, a peer pushing), `job` (a node action, or
//! on `/api/local/events` a folder job, started or finished), `busy` (`/api/local/events` only:
//! another process started or stopped syncing a folder), `node` (reserved for a peer becoming
//! reachable or not).

use super::state::AppState;
use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::Response;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::{errors::BroadcastStreamRecvError, BroadcastStream};
use tokio_stream::{once, Stream, StreamExt};

/// Quiet connections get a comment this often, so a proxy or a phone does not decide they died.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// How many unheard events one slow listener may fall behind by. Past it the listener is told to
/// look again (it gets a `sync`), which is all the missed ones would have said.
const BACKLOG: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sync,
    Job,
    Busy,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Sync => "sync",
            Kind::Job => "job",
            Kind::Busy => "busy",
        }
    }
}

/// Everyone listening to this server's events.
#[derive(Clone)]
pub struct Bus(tokio::sync::broadcast::Sender<(Kind, Option<String>)>);

impl Default for Bus {
    fn default() -> Self {
        Self(tokio::sync::broadcast::channel(BACKLOG).0)
    }
}

impl Bus {
    /// Tells every listener. Nobody listening is not an error.
    pub fn announce(&self, kind: Kind) {
        let _ = self.0.send((kind, None));
    }

    fn announce_from(&self, kind: Kind, page: Option<String>) {
        let _ = self.0.send((kind, page));
    }

    /// Whether anyone is listening, so work done only to tell them can be skipped.
    pub fn has_listeners(&self) -> bool {
        self.0.receiver_count() > 0
    }

    pub(super) fn listen(&self) -> impl Stream<Item = Result<Event, Infallible>> {
        let heard = BroadcastStream::new(self.0.subscribe()).map(|r| match r {
            Ok((kind, page)) => (kind.name(), page),
            // Fell behind: one `sync` stands in for everything missed.
            Err(BroadcastStreamRecvError::Lagged(_)) => (Kind::Sync.name(), None),
        });
        once(("hello", None)).chain(heard).map(|(name, page)| {
            let data = serde_json::json!({ "from": page }).to_string();
            Ok(Event::default().event(name).data(data))
        })
    }
}

/// `GET /api/events`. Behind the same sign-in as the rest of `/api`.
pub async fn stream(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    sse(&state.0.events)
}

/// A bus as a server-sent event stream, with a keep-alive comment every [`KEEPALIVE`].
pub(super) fn sse(bus: &Bus) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    Sse::new(bus.listen()).keep_alive(KeepAlive::new().interval(KEEPALIVE))
}

/// After any successful change made through `/api`, tells the listeners. Reads and refusals say
/// nothing. A peer's push is a change here too, so it comes through the same way.
pub async fn announce_changes(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let changes = req.uri().path().starts_with("/api/")
        && !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let page = req
        .headers()
        .get("x-stemma-page")
        .and_then(|v| v.to_str().ok())
        .filter(|v| (1..=32).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_owned);
    let res = next.run(req).await;
    if changes && res.status().is_success() {
        state.0.events.announce_from(Kind::Sync, page);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_listener_hears_hello_then_what_is_announced() {
        let bus = Bus::default();
        let mut heard = Box::pin(bus.listen());
        assert!(heard.next().await.is_some(), "hello comes first");
        bus.announce(Kind::Job);
        bus.announce(Kind::Sync);
        assert!(heard.next().await.is_some());
        assert!(heard.next().await.is_some());
    }

    #[tokio::test]
    async fn announcing_with_nobody_listening_is_fine() {
        Bus::default().announce(Kind::Sync);
    }

    #[test]
    fn a_bus_knows_whether_anyone_listens() {
        let bus = Bus::default();
        assert!(!bus.has_listeners());
        let heard = bus.listen();
        assert!(bus.has_listeners());
        drop(heard);
        assert!(!bus.has_listeners());
    }

    #[tokio::test]
    async fn a_listener_that_fell_behind_is_told_to_look_again() {
        let bus = Bus::default();
        let mut heard = Box::pin(bus.listen());
        heard.next().await;
        for _ in 0..BACKLOG * 3 {
            bus.announce(Kind::Job);
        }
        // The lag arrives as a `sync`, not as an error that ends the stream.
        assert!(heard.next().await.is_some());
    }
}

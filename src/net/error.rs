//! What can go wrong on the client side, by kind. Every kind carries the message shown to the
//! person, and that message is all `Display` prints, so the kind never changes the wording.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The server could not be reached (network, DNS, TLS). Usually worth trying again later.
    Unreachable(String),
    /// Not signed in, or the server no longer accepts the sign-in.
    SignIn(String),
    /// The server answered, with an error.
    Server { status: u16, message: String },
    /// Something on this computer: the config directory, the folder or its files.
    Local(String),
    /// The input can't be used as given (a malformed address, names that can't be synced).
    Invalid(String),
    /// Not safe or not allowed here, so nothing was changed.
    Refused(String),
    /// Another sync of the same folder is running. Nothing failed and nothing was changed: it is
    /// not this one's turn yet.
    Busy(Box<Busy>),
}

/// Who is syncing a folder that another sync found busy, as the holder of its lock wrote it down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Busy {
    /// The whole sentence, as shown to a person.
    pub message: String,
    /// What the holder is doing ("applying a plan"), when it said.
    pub what: Option<String>,
    /// The program holding it (`stemma serve`, `stemma watch`, ...).
    pub by: Option<String>,
    /// When it started (unix seconds).
    pub started: Option<u64>,
}

pub type ClientResult<T> = Result<T, ClientError>;

impl ClientError {
    /// `Local` from an I/O-style failure: `"<what>: <error>"`.
    pub fn local(what: impl fmt::Display, e: impl fmt::Display) -> Self {
        ClientError::Local(format!("{what}: {e}"))
    }

    /// The same error, its message prefixed with what it was about (`"<subject>: <message>"`).
    pub fn about(self, subject: &str) -> Self {
        self.map_message(|m| format!("{subject}: {m}"))
    }

    /// The same kind of error with its message rewritten.
    pub fn map_message(self, f: impl FnOnce(String) -> String) -> Self {
        match self {
            ClientError::Unreachable(m) => ClientError::Unreachable(f(m)),
            ClientError::SignIn(m) => ClientError::SignIn(f(m)),
            ClientError::Server { status, message } => ClientError::Server {
                status,
                message: f(message),
            },
            ClientError::Local(m) => ClientError::Local(f(m)),
            ClientError::Invalid(m) => ClientError::Invalid(f(m)),
            ClientError::Refused(m) => ClientError::Refused(f(m)),
            ClientError::Busy(mut b) => {
                b.message = f(b.message);
                ClientError::Busy(b)
            }
        }
    }

    /// The server could not be reached, directly or behind a proxy that says so (502, 503,
    /// 504). Nothing is wrong with the request; it may work later on its own.
    pub fn is_unreachable(&self) -> bool {
        matches!(
            self,
            ClientError::Unreachable(_)
                | ClientError::Server {
                    status: 502..=504,
                    ..
                }
        )
    }

    /// Trying the same thing again won't help until someone acts: signs in again, fixes the
    /// folder, or changes what the server allows. Network trouble, server outages and local
    /// read errors are not in this group.
    pub fn needs_attention(&self) -> bool {
        match self {
            ClientError::SignIn(_) | ClientError::Invalid(_) | ClientError::Refused(_) => true,
            ClientError::Server { status, .. } => {
                (400..500).contains(status) && !matches!(status, 408 | 429)
            }
            ClientError::Unreachable(_) | ClientError::Local(_) | ClientError::Busy(_) => false,
        }
    }

    fn message(&self) -> &str {
        match self {
            ClientError::Unreachable(m)
            | ClientError::SignIn(m)
            | ClientError::Local(m)
            | ClientError::Invalid(m)
            | ClientError::Refused(m) => m,
            ClientError::Server { message, .. } => message,
            ClientError::Busy(b) => &b.message,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ClientError {}

/// For callers that still pass errors around as text.
impl From<ClientError> for String {
    fn from(e: ClientError) -> String {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_say_whether_waiting_helps() {
        let server = |status| ClientError::Server {
            status,
            message: String::new(),
        };
        assert!(ClientError::Unreachable("x".into()).is_unreachable());
        assert!(server(503).is_unreachable());
        assert!(!server(500).is_unreachable());
        assert!(!ClientError::SignIn("x".into()).is_unreachable());

        for e in [
            ClientError::SignIn("x".into()),
            ClientError::Invalid("x".into()),
            ClientError::Refused("x".into()),
            server(403),
            server(422),
        ] {
            assert!(e.needs_attention(), "{e:?}");
        }
        for e in [
            ClientError::Unreachable("x".into()),
            ClientError::Local("x".into()),
            server(500),
            server(503),
            server(429),
            server(408),
            ClientError::Busy(Box::new(Busy {
                message: "x".into(),
                what: None,
                by: None,
                started: None,
            })),
        ] {
            assert!(!e.needs_attention(), "{e:?}");
        }
    }

    #[test]
    fn display_is_exactly_the_message_and_about_keeps_the_kind() {
        let e = ClientError::Server {
            status: 422,
            message: "bad name".into(),
        };
        assert_eq!(e.to_string(), "bad name");
        let e = e.about("song/kick.wav");
        assert_eq!(e.to_string(), "song/kick.wav: bad name");
        assert!(matches!(e, ClientError::Server { status: 422, .. }));
        assert_eq!(
            String::from(ClientError::local("cannot read x", "denied")),
            "cannot read x: denied"
        );
    }
}

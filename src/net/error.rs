//! `Display` prints only the message shown to the person; the kind never changes the wording.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// Network, DNS or TLS failure.
    Unreachable(String),
    /// Not signed in, or the server no longer accepts the sign-in.
    SignIn(String),
    Server {
        status: u16,
        message: String,
    },
    /// Something on this computer: the config directory, the folder or its files.
    Local(String),
    /// The input can't be used as given (a malformed address, names that can't be synced).
    Invalid(String),
    /// Not safe or not allowed here, so nothing was changed.
    Refused(String),
    /// Another sync holds the folder's lock; nothing failed and nothing was changed.
    Busy(Box<Busy>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Busy {
    pub message: String,
    pub what: Option<String>,
    pub by: Option<String>,
    /// Unix seconds.
    pub started: Option<u64>,
}

pub type ClientResult<T> = Result<T, ClientError>;

impl ClientError {
    pub fn local(what: impl fmt::Display, e: impl fmt::Display) -> Self {
        ClientError::Local(format!("{what}: {e}"))
    }

    pub fn about(self, subject: &str) -> Self {
        self.map_message(|m| format!("{subject}: {m}"))
    }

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

    /// Includes a proxy's 502-504: the request is fine and may work later on its own.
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

    /// Retrying won't help until someone acts (signs in, fixes the folder, changes a grant).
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

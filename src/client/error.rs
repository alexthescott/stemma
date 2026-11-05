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

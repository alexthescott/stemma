//! An error that is only ever shown to a person: a sentence, nothing to branch on.
//!
//! Peer sync and preview building fail in many ways (a peer's reply, the store, the disk, an
//! image decoder, ffmpeg) and every caller does the same thing with any of them: show or record
//! the text. `Failure` takes those errors (and the peer's own `String` replies) through `?` and
//! keeps the message, so those modules don't spell out a conversion at every step. Errors of
//! higher layers (the store, the repo) add their own `From` beside their definition.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure(String);

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Failure(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }

    /// Whether the message mentions `text` (for tests and for recognising a known refusal).
    pub fn contains(&self, text: &str) -> bool {
        self.0.contains(text)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The errors peer sync and previews meet, each kept as its message.
macro_rules! keeps_message_of {
    ($($t:ty),* $(,)?) => {$(
        impl From<$t> for Failure {
            fn from(e: $t) -> Self {
                Failure(e.to_string())
            }
        }
    )*};
}

keeps_message_of!(
    std::io::Error,
    serde_json::Error,
    image::ImageError,
    crate::model::ModelError,
);

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Failure(message.to_owned())
    }
}

impl From<Failure> for String {
    fn from(f: Failure) -> Self {
        f.0
    }
}

impl From<Failure> for Box<dyn std::error::Error> {
    fn from(f: Failure) -> Self {
        f.0.into()
    }
}

impl From<Failure> for Box<dyn std::error::Error + Send + Sync> {
    fn from(f: Failure) -> Self {
        f.0.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_step() -> Result<(), Failure> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ))?;
        Ok(())
    }

    #[test]
    fn any_error_keeps_its_message() {
        assert_eq!(io_step().unwrap_err().message(), "no such file");
        let from_text: Failure = "refused".into();
        assert_eq!(from_text.to_string(), "refused");
        let boxed: Box<dyn std::error::Error> = Failure::new("shown").into();
        assert_eq!(boxed.to_string(), "shown");
    }
}

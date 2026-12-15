//! `lemmata-relay` client: the optional, self-hostable companion service for Share for Review
//! and crash reports. Nothing in this crate runs unless the user turned a feature on, and what
//! leaves the machine is either ciphertext (shares, comments) or a path-scrubbed report the
//! user inspected first (crashes). See `docs/relay-protocol.md` for the wire format.

pub mod client;
pub mod comments;
pub mod crash;
pub mod crypto;
pub mod share;
pub mod workflow;

pub use client::{Client, CommentPage, ShareCreated, ShareUpdated, ShareUpload};
pub use comments::{Comment, CommentBody, Decrypted, EncryptedComment};
pub use crash::CrashPayload;
pub use crypto::Key;
pub use share::{DEFAULT_RELAY_URL, Expiry, ShareRecord, normalize_relay_url, privacy_url};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Crypto(String),
    #[error("{0}")]
    BadUrl(String),
    /// The relay answered, but not in the shape this client expects.
    #[error("The relay's answer was not understood: {0}")]
    Protocol(String),
    /// No connection, a timeout or a TLS failure.
    #[error("Could not reach the relay: {0}")]
    Network(String),
    /// The relay refused, with its status and message.
    #[error("The relay said {status}: {message}")]
    Http { status: u16, message: String },
    /// The share no longer exists there: it expired or was revoked.
    #[error("This share no longer exists on the relay (it expired or was revoked).")]
    Gone,
    #[error("{0}")]
    TooLarge(String),
}

/// Unix seconds.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

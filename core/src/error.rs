// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use libsignal_core::curve::CurveError;
use libsignal_protocol::SignalProtocolError;
use rusqlite::ErrorCode;

use crate::signal;
use LatchatError as Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum LatchatError {
    #[error("the database is damaged or locked")]
    Storage,
    #[error("this version cannot read the data of another version")]
    OtherVersion,
    #[error("database: {0}")]
    Database(rusqlite::Error),
    #[error("signal protocol: {0}")]
    Signal(SignalProtocolError),
    #[error("the message is invalid")]
    InvalidMessage,
    #[error("the session is not post-quantum")]
    NotPostQuantum,
    #[error("the invite is invalid")]
    InvalidInvite,
    #[error("this conversation does not exist")]
    UnknownConversation,
    #[error("this contact is not connected yet")]
    NotConnected,
    #[error("only the admin of a group can change it")]
    NotAdmin,
    #[error("this is too large")]
    TooLarge,
    #[error("no bridges are set up")]
    NoBridges,
    #[error("the bridge service sent no usable answer")]
    Moat,
    #[error("the bridge service cannot be reached: {0}")]
    Http(#[from] reqwest::Error),
    #[error("tor: {0}")]
    Tor(#[from] arti_client::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("network: {0}")]
    Network(#[from] std::io::Error),
    #[error("not connected to the network")]
    Offline,
    #[error("this contact is offline")]
    PeerOffline,
    #[error("this is not the address of an onion service")]
    InvalidServer,
    #[error("one server or hidden service is needed to receive messages")]
    LastMailbox,
    #[error("only the first device can link and remove devices")]
    NotPrimary,
    #[error("only an app without chats can become another device")]
    NotEmpty,
    #[error("the call could not be set up")]
    Call,
}

impl Error {
    pub fn is_storage(&self) -> bool {
        matches!(self, Self::Database(_) | Self::Storage)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            // Bad messages of contacts cause these too, so the database is not broken.
            None | Some(ErrorCode::ConstraintViolation) => Self::InvalidMessage,
            Some(_) => Self::Database(error),
        }
    }
}

impl From<SignalProtocolError> for Error {
    fn from(error: SignalProtocolError) -> Self {
        match error {
            SignalProtocolError::InvalidState(signal::STORAGE, _) => Self::Storage,
            other => Self::Signal(other),
        }
    }
}

impl From<CurveError> for Error {
    fn from(error: CurveError) -> Self {
        Self::Signal(error.into())
    }
}

impl From<postcard::Error> for Error {
    fn from(_: postcard::Error) -> Self {
        Self::InvalidMessage
    }
}

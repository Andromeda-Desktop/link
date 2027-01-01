//! The Link engine shared by `andromeda-linkd`, the headless phone, and the Android app. See `ARCHITECTURE.md`.

pub mod apps;
pub mod bluetooth;
pub mod browse;
pub mod camera;
#[cfg(unix)]
pub mod client;
pub mod control;
pub mod discovery;
pub mod hotspot;
pub mod identity;
pub mod inbox;
pub mod link_state;
pub mod messages;
pub mod mirror;
pub mod net;
pub mod outbox;
pub mod pairing;
pub mod path;
#[cfg(unix)]
pub mod phone;
pub mod reach;
pub mod relay;
pub mod session;
pub mod slot;
pub mod store;
pub mod sys;
pub mod terminal;
pub mod tls;
pub mod transfer;
pub mod transport;
pub mod uri;
pub mod wire;

pub use link_proto as proto;
use link_proto::CloseCode;
use link_proto::frame::FrameTooLarge;
use link_proto::message::{DecodeError, ShareRejected};
use link_proto::pairing::PairingError;
use link_proto::session::SessionError;
use link_proto::transfer::TransferError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("quic connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("quic: {0}")]
    Connection(quinn::ConnectionError),
    #[error("peer closed the connection: {}", .0.reason())]
    Closed(CloseCode),
    #[error("control stream ended")]
    StreamEnded,
    /// The receiver dropped the stream unread, as it does when it cancels what the stream carries.
    #[error("the peer cancelled the stream")]
    StreamCancelled,
    #[error(transparent)]
    Frame(#[from] FrameTooLarge),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Pairing(#[from] PairingError),
    #[error("timed out")]
    Timeout,
    #[error("unexpected {0} message")]
    Unexpected(&'static str),
    #[error("peer speaks protocol version {0}")]
    Version(u32),
    #[error("not a valid ed25519 key")]
    BadKey,
    #[error("not a device id")]
    BadDeviceId,
    #[error("bad pairing uri: {0}")]
    BadUri(&'static str),
    #[error("store: {0}")]
    Store(#[from] serde_json::Error),
    #[error("mdns: {0}")]
    Mdns(#[from] mdns_sd::Error),
    #[error("no address answered")]
    Unreachable,
    #[error("the code is six digits")]
    BadCode,
    #[error("no desktop is pairing")]
    NoPairingDesktop,
    /// Pairing reached the desktop neither over IP nor over Bluetooth: what was tried, and why each failed.
    #[error("the desktop did not answer over Wi-Fi ({ip}), and Bluetooth failed: {bluetooth}")]
    PairUnreached { ip: String, bluetooth: String },
    #[error("more than one desktop is pairing")]
    ManyPairingDesktops,
    #[error("not paired with that device")]
    UnknownDevice,
    #[error("not connected")]
    NotConnected,
    #[error("the link client stopped")]
    Stopped,
    #[error(transparent)]
    Share(#[from] ShareRejected),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Transfer(#[from] TransferError),
    #[error("not a regular file")]
    NotRegularFile,
    #[error("the peer sends faster than it is served")]
    Flooded,
    #[error(transparent)]
    ClipRefused(#[from] link_proto::clip::ClipRefused),
    #[error("too large to send over Bluetooth")]
    TooLargeForBluetooth,
    /// Too large for Bluetooth, and the faster path failed for the reason held.
    #[error("too large to send over Bluetooth: {0}")]
    NoFasterPath(String),
    #[error("hotspot: {0}")]
    Hotspot(String),
}

impl From<quinn::ConnectionError> for Error {
    fn from(error: quinn::ConnectionError) -> Self {
        match &error {
            quinn::ConnectionError::ApplicationClosed(close) => {
                CloseCode::from_u64(close.error_code.into_inner()).map_or(Self::Connection(error), Self::Closed)
            }
            quinn::ConnectionError::TimedOut => Self::Timeout,
            _ => Self::Connection(error),
        }
    }
}

impl From<quinn::WriteError> for Error {
    fn from(error: quinn::WriteError) -> Self {
        match error {
            quinn::WriteError::ConnectionLost(lost) => lost.into(),
            quinn::WriteError::Stopped(code) if code.into_inner() == 0 => Self::StreamCancelled,
            _ => Self::StreamEnded,
        }
    }
}

impl From<quinn::ReadExactError> for Error {
    fn from(error: quinn::ReadExactError) -> Self {
        match error {
            quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(lost)) => lost.into(),
            _ => Self::StreamEnded,
        }
    }
}

impl From<quinn::ClosedStream> for Error {
    fn from(_: quinn::ClosedStream) -> Self {
        Self::StreamEnded
    }
}

impl From<tokio::time::error::Elapsed> for Error {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::Timeout
    }
}

/// The close code an error should end its connection with, when the error is ours to report.
pub fn close_code_for(error: &Error) -> CloseCode {
    match error {
        Error::Pairing(PairingError::Mismatch) => CloseCode::PairingFailed,
        Error::Version(_) => CloseCode::UnsupportedVersion,
        _ => CloseCode::ProtocolError,
    }
}

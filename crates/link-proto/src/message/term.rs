use super::*;

/// Most bytes of one andromeda-ptyd client frame in `term-up`; the whole control frame stays under [`crate::frame::MAX_FRAME`].
pub const MAX_TERM_FRAME: usize = 60 * 1024;

/// One andromeda-ptyd client frame from the phone (length, type, payload, as ptyd's PROTOCOL.md). The desktop passes
/// it to ptyd unchanged when its type is one a viewer may send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermUp {
    #[serde(with = "serde_bytes")]
    pub frame: Vec<u8>,
}

/// Opens the desktop's stream of ptyd frames for one ptyd connection; `conn` names it in [`TermClosed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermStream {
    pub conn: u64,
}

/// Why the desktop's ptyd connection for this phone ended; the next `term-up` with a ptyd `Hello` opens a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TermEnd {
    /// ptyd is not running or refused the connection.
    Unavailable,
    /// ptyd closed the connection, the stream failed, or the phone outran ptyd.
    Ended,
    /// The desktop took back the terminal grant.
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermClosed {
    /// The [`TermStream`] connection that ended.
    pub conn: u64,
    pub reason: TermEnd,
}

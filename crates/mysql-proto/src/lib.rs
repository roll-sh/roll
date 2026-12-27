//! MySQL's client/server protocol with no I/O of its own: packets, handshake, results, prepared
//! statements (docs/databases/README.md).
//!
//! Written from the protocol's documentation ("Client/Server Protocol" in MySQL's developer
//! documentation) and by watching what MySQL 8.4.13 and its clients send; never from MySQL's
//! source.
//!
//! - [`packet`]: the framing (sequence numbers, payloads of 16 MB and more, `max_allowed_packet`).
//! - [`compress`]: the zlib and zstd framing around it.
//! - [`handshake`]: the greeting, the client's answer, `COM_CHANGE_USER`.
//! - [`auth`]: `caching_sha2_password` and `mysql_native_password`.
//! - [`command`]: what a client asks for.
//! - [`response`]: OK, ERR, EOF, columns, session tracking.
//! - [`value`]: rows and parameters, text and binary.
//!
//! What a client sends is never trusted: nothing here allocates by a length or a count a packet
//! names, only by the bytes that came.

pub mod auth;
pub mod command;
pub mod compress;
pub mod handshake;
pub mod packet;
pub mod response;
pub mod value;
pub mod wire;

pub use packet::{MAX_PAYLOAD, Packets, Writer};
pub use value::Value;
pub use wire::{Cursor, Malformed};

/// Capability flags, as both sides name them in the handshake.
pub mod cap {
    pub const LONG_PASSWORD: u32 = 1;
    /// Count the rows an UPDATE found, not those it changed.
    pub const FOUND_ROWS: u32 = 1 << 1;
    pub const LONG_FLAG: u32 = 1 << 2;
    pub const CONNECT_WITH_DB: u32 = 1 << 3;
    pub const COMPRESS: u32 = 1 << 5;
    pub const LOCAL_FILES: u32 = 1 << 7;
    pub const IGNORE_SPACE: u32 = 1 << 8;
    pub const PROTOCOL_41: u32 = 1 << 9;
    /// `wait_timeout` starts as `interactive_timeout`.
    pub const INTERACTIVE: u32 = 1 << 10;
    pub const SSL: u32 = 1 << 11;
    pub const TRANSACTIONS: u32 = 1 << 13;
    pub const SECURE_CONNECTION: u32 = 1 << 15;
    pub const MULTI_STATEMENTS: u32 = 1 << 16;
    pub const MULTI_RESULTS: u32 = 1 << 17;
    pub const PS_MULTI_RESULTS: u32 = 1 << 18;
    pub const PLUGIN_AUTH: u32 = 1 << 19;
    pub const CONNECT_ATTRS: u32 = 1 << 20;
    pub const PLUGIN_AUTH_LENENC: u32 = 1 << 21;
    /// The client understands that its password expired (roll's don't).
    pub const EXPIRED_PASSWORDS: u32 = 1 << 22;
    pub const SESSION_TRACK: u32 = 1 << 23;
    pub const DEPRECATE_EOF: u32 = 1 << 24;
    pub const ZSTD: u32 = 1 << 26;
    pub const QUERY_ATTRIBUTES: u32 = 1 << 27;

    /// What a server of roll's offers (and `SSL` where it has a certificate). Not
    /// `OPTIONAL_RESULTSET_METADATA` (nobody's driver asks for it), nor MFA.
    pub const SERVER: u32 = LONG_PASSWORD
        | FOUND_ROWS
        | LONG_FLAG
        | CONNECT_WITH_DB
        | COMPRESS
        | LOCAL_FILES
        | IGNORE_SPACE
        | PROTOCOL_41
        | INTERACTIVE
        | TRANSACTIONS
        | SECURE_CONNECTION
        | MULTI_STATEMENTS
        | MULTI_RESULTS
        | PS_MULTI_RESULTS
        | PLUGIN_AUTH
        | CONNECT_ATTRS
        | PLUGIN_AUTH_LENENC
        | EXPIRED_PASSWORDS
        | SESSION_TRACK
        | DEPRECATE_EOF
        | ZSTD
        | QUERY_ATTRIBUTES;
}

/// Status flags an OK or EOF carries.
pub mod status {
    pub const IN_TRANS: u16 = 1;
    pub const AUTOCOMMIT: u16 = 1 << 1;
    pub const MORE_RESULTS: u16 = 1 << 3;
    pub const NO_GOOD_INDEX_USED: u16 = 1 << 4;
    pub const NO_INDEX_USED: u16 = 1 << 5;
    pub const CURSOR_EXISTS: u16 = 1 << 6;
    pub const LAST_ROW_SENT: u16 = 1 << 7;
    pub const NO_BACKSLASH_ESCAPES: u16 = 1 << 9;
    /// The rows are the OUT parameters of a prepared CALL.
    pub const PS_OUT_PARAMS: u16 = 1 << 12;
    pub const SESSION_STATE_CHANGED: u16 = 1 << 14;
    pub const IN_TRANS_READONLY: u16 = 1 << 13;
}

/// Column types on the wire.
pub mod ty {
    pub const DECIMAL: u8 = 0;
    pub const TINY: u8 = 1;
    pub const SHORT: u8 = 2;
    pub const LONG: u8 = 3;
    pub const FLOAT: u8 = 4;
    pub const DOUBLE: u8 = 5;
    pub const NULL: u8 = 6;
    pub const TIMESTAMP: u8 = 7;
    pub const LONGLONG: u8 = 8;
    pub const INT24: u8 = 9;
    pub const DATE: u8 = 10;
    pub const TIME: u8 = 11;
    pub const DATETIME: u8 = 12;
    pub const YEAR: u8 = 13;
    pub const VARCHAR: u8 = 15;
    pub const BIT: u8 = 16;
    pub const JSON: u8 = 245;
    pub const NEWDECIMAL: u8 = 246;
    pub const ENUM: u8 = 247;
    pub const SET: u8 = 248;
    pub const TINY_BLOB: u8 = 249;
    pub const MEDIUM_BLOB: u8 = 250;
    pub const LONG_BLOB: u8 = 251;
    pub const BLOB: u8 = 252;
    pub const VAR_STRING: u8 = 253;
    pub const STRING: u8 = 254;
    pub const GEOMETRY: u8 = 255;
}

/// Column flags on the wire.
pub mod flag {
    pub const NOT_NULL: u16 = 1;
    pub const PRI_KEY: u16 = 1 << 1;
    pub const UNIQUE_KEY: u16 = 1 << 2;
    pub const MULTIPLE_KEY: u16 = 1 << 3;
    pub const BLOB: u16 = 1 << 4;
    pub const UNSIGNED: u16 = 1 << 5;
    pub const ZEROFILL: u16 = 1 << 6;
    pub const BINARY: u16 = 1 << 7;
    pub const ENUM: u16 = 1 << 8;
    pub const AUTO_INCREMENT: u16 = 1 << 9;
    pub const TIMESTAMP: u16 = 1 << 10;
    pub const SET: u16 = 1 << 11;
    pub const NO_DEFAULT_VALUE: u16 = 1 << 12;
    pub const ON_UPDATE_NOW: u16 = 1 << 13;
}

/// What is wrong with what a client sent. The connection ends after any but [`Error::Malformed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Malformed communication packet.")]
    Malformed,
    #[error("Got a packet bigger than 'max_allowed_packet' bytes")]
    TooLarge,
    #[error("Got packets out of order")]
    OutOfOrder,
    #[error("Couldn't uncompress communication packet")]
    Compression,
}

impl Error {
    /// MySQL's number and SQLSTATE for it.
    pub fn code(self) -> (u16, &'static str) {
        match self {
            Error::Malformed => (1835, "HY000"),
            Error::TooLarge => (1153, "08S01"),
            Error::OutOfOrder => (1156, "08S01"),
            Error::Compression => (1157, "08S01"),
        }
    }
}

impl From<Malformed> for Error {
    fn from(_: Malformed) -> Error {
        Error::Malformed
    }
}

//! What evaluation reads of the session, and where its warnings go.

use crate::collation::Collation;
use crate::error::{Error, Result, Warnings};
use crate::temporal::DateTime;
use crate::zone::Zone;

/// `sql_mode`'s flags that change values. The engine keeps those that change syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SqlMode {
    /// `STRICT_TRANS_TABLES` or `STRICT_ALL_TABLES` (every table is transactional here).
    pub strict: bool,
    pub no_zero_date: bool,
    pub no_zero_in_date: bool,
    pub error_for_division_by_zero: bool,
    pub allow_invalid_dates: bool,
    pub no_unsigned_subtraction: bool,
    pub pad_char_to_full_length: bool,
    pub time_truncate_fractional: bool,
}

impl Default for SqlMode {
    /// 8.4's default mode.
    fn default() -> Self {
        SqlMode {
            strict: true,
            no_zero_date: true,
            no_zero_in_date: true,
            error_for_division_by_zero: true,
            allow_invalid_dates: false,
            no_unsigned_subtraction: false,
            pad_char_to_full_length: false,
            time_truncate_fractional: false,
        }
    }
}

/// What `CONNECTION_ID()`, `USER()` and their like answer.
#[derive(Clone, Debug, Default)]
pub struct SessionInfo {
    pub connection_id: u64,
    /// `name@host` as the client gave it.
    pub user: String,
    /// `name@host` of the account that matched.
    pub current_user: String,
    pub current_role: String,
    pub database: Option<String>,
    pub version: String,
    pub last_insert_id: u64,
    pub row_count: i64,
    pub found_rows: u64,
}

/// What AES_ENCRYPT does: `aes-128-ecb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AesMode {
    /// Bytes of key: 16, 24 or 32.
    pub key: usize,
    pub mode: BlockMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockMode {
    Ecb,
    Cbc,
    Cfb1,
    Cfb8,
    Cfb128,
    Ofb,
}

impl Default for AesMode {
    fn default() -> AesMode {
        AesMode { key: 16, mode: BlockMode::Ecb }
    }
}

impl AesMode {
    pub fn parse(name: &str) -> Option<AesMode> {
        let name = name.to_ascii_lowercase();
        let (bits, mode) = name.strip_prefix("aes-")?.split_once('-')?;
        let key = match bits {
            "128" => 16,
            "192" => 24,
            "256" => 32,
            _ => return None,
        };
        let mode = match mode {
            "ecb" => BlockMode::Ecb,
            "cbc" => BlockMode::Cbc,
            "cfb1" => BlockMode::Cfb1,
            "cfb8" => BlockMode::Cfb8,
            "cfb128" => BlockMode::Cfb128,
            "ofb" => BlockMode::Ofb,
            _ => return None,
        };
        Some(AesMode { key, mode })
    }
}

/// One statement's evaluation: the session's settings, its clock and its warnings.
#[derive(Clone, Debug)]
pub struct Env {
    pub mode: SqlMode,
    /// True while a strict statement changes data: what `INSERT … SELECT` or `UPDATE` can't
    /// compute is an error then, and a warning in a `SELECT`. `INSERT IGNORE` leaves it false.
    pub writing: bool,
    pub zone: Zone,
    /// When the statement began, microseconds since 1970 in UTC (`NOW()`, or `SET timestamp`).
    pub now_utc: i64,
    /// `collation_connection`: what numbers and dates become as strings.
    pub collation: Collation,
    pub div_precision_increment: u8,
    pub max_allowed_packet: usize,
    pub group_concat_max_len: usize,
    pub default_week_format: u8,
    /// `block_encryption_mode`
    pub block_encryption: AesMode,
    /// The table a data-changing statement writes, for the errors that name it.
    pub table: String,
    /// The row it is at, for "at row N".
    pub row: u64,
    pub info: SessionInfo,
    pub warnings: Warnings,
    /// How far each `RAND(n)` sequence is in this statement.
    pub rand: std::collections::HashMap<u64, u64>,
    /// Set by `LAST_INSERT_ID(expr)`.
    pub set_last_insert_id: Option<u64>,
    /// Ends a long function early (`KILL QUERY`, a time limit): checked between bounded steps.
    pub cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for Env {
    fn default() -> Self {
        Env {
            mode: SqlMode::default(),
            writing: false,
            zone: Zone::utc(),
            now_utc: 0,
            collation: Collation::DEFAULT,
            div_precision_increment: 4,
            max_allowed_packet: 64 << 20,
            group_concat_max_len: 1024,
            default_week_format: 0,
            block_encryption: AesMode::default(),
            table: String::new(),
            row: 1,
            info: SessionInfo::default(),
            warnings: Warnings::default(),
            rand: Default::default(),
            set_last_insert_id: None,
            cancelled: None,
        }
    }
}

impl Env {
    /// `NOW(6)` in the session's time zone.
    pub fn now(&self) -> DateTime {
        self.zone.to_local(self.now_utc)
    }

    pub fn warn(&mut self, code: u16, message: impl Into<String>) {
        self.warnings.warn(code, message);
    }

    /// An error while a strict statement changes data, a warning otherwise.
    pub fn strict(&mut self, code: u16, message: impl Into<String>) -> Result<()> {
        if self.writing && self.mode.strict {
            return Err(Error::new(code, message));
        }
        self.warn(code, message);
        Ok(())
    }

    /// 1317 once the statement was cancelled.
    pub fn check_cancelled(&self) -> Result<()> {
        match &self.cancelled {
            Some(c) if c.load(std::sync::atomic::Ordering::Relaxed) => {
                Err(Error::new(1317, "Query execution was interrupted"))
            }
            _ => Ok(()),
        }
    }
}

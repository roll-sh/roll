//! RDB, the serialization format of Redis and Valkey, at Valkey's version (81): `DUMP` /
//! `RESTORE` payloads and snapshot files.
//!
//! Encoding is byte-identical to Valkey 9.2 for every type and encoding (listpacks, intsets,
//! quicklists, sorted sets, hashes with field TTLs, streams with consumer groups), including LZF
//! compression and integer string encodings. Decoding accepts every open format there was (RDB 1
//! to 11, and Valkey's: zipmaps, ziplists, old quicklists, old stream layouts) and converts to the
//! encodings the current configuration calls for, the way `rdbLoadObject` does. What roll's own
//! snapshots held before is read by [`legacy`]. Input is validated as it is read: corrupt or
//! hostile data is an error, never a panic or an allocation larger than the input.

mod crc64;
mod decode;
mod encode;
mod legacy;
mod listpack;
mod lzf;
mod ziplist;

pub use crc64::crc64;
pub use encode::{Lru, RdbWriter};

use crate::config::{Config, VersionCheck};
use crate::db::Db;
use crate::value::{Entry, Str, Value};
use decode::{Dec, IoSrc, SliceSrc};
use std::io::{self, Read, Write};

/// The RDB version written (`RDB_VERSION` of Valkey 9.2).
pub const RDB_VERSION: u16 = 81;
/// Versions that aren't Valkey's: it went from 11 to 80.
const FOREIGN: std::ops::RangeInclusive<u16> = 12..=79;
/// The version of the snapshots roll wrote before it wrote 81.
const OLD_SNAPSHOT: u16 = 15;
/// Object types from here on mean something else in a foreign version.
const FOREIGN_TYPE_MIN: u8 = 22;

/// `rdbIsVersionAccepted`, for a version read after the magic, if there was one.
fn accepted(ver: u16, cfg: &Config) -> bool {
    ver >= 1 && (cfg.rdb_version_check == VersionCheck::Relaxed || (ver <= RDB_VERSION && !FOREIGN.contains(&ver)))
}

/// Object types (`RDB_TYPE_*`).
#[allow(dead_code)]
pub(crate) mod ty {
    pub const STRING: u8 = 0;
    pub const LIST: u8 = 1;
    pub const SET: u8 = 2;
    pub const ZSET: u8 = 3;
    pub const HASH: u8 = 4;
    pub const ZSET_2: u8 = 5;
    pub const MODULE_PRE_GA: u8 = 6;
    pub const MODULE_2: u8 = 7;
    pub const HASH_ZIPMAP: u8 = 9;
    pub const LIST_ZIPLIST: u8 = 10;
    pub const SET_INTSET: u8 = 11;
    pub const ZSET_ZIPLIST: u8 = 12;
    pub const HASH_ZIPLIST: u8 = 13;
    pub const LIST_QUICKLIST: u8 = 14;
    pub const STREAM_LISTPACKS: u8 = 15;
    pub const HASH_LISTPACK: u8 = 16;
    pub const ZSET_LISTPACK: u8 = 17;
    pub const LIST_QUICKLIST_2: u8 = 18;
    pub const STREAM_LISTPACKS_2: u8 = 19;
    pub const SET_LISTPACK: u8 = 20;
    pub const STREAM_LISTPACKS_3: u8 = 21;
    /// Fields with their expiries.
    pub const HASH_2: u8 = 22;
    pub const PATH_HASH: u8 = 23;
}

/// File opcodes (`RDB_OPCODE_*`).
pub(crate) mod op {
    pub const SLOT_IMPORT: u8 = 243;
    pub const SLOT_INFO: u8 = 244;
    pub const FUNCTION2: u8 = 245;
    pub const FUNCTION_PRE_GA: u8 = 246;
    pub const MODULE_AUX: u8 = 247;
    pub const IDLE: u8 = 248;
    pub const FREQ: u8 = 249;
    pub const AUX: u8 = 250;
    pub const RESIZEDB: u8 = 251;
    pub const EXPIRETIME_MS: u8 = 252;
    pub const EXPIRETIME: u8 = 253;
    pub const SELECTDB: u8 = 254;
    pub const EOF: u8 = 255;
}

/// Why a payload or file could not be read.
#[derive(Debug)]
pub enum RdbError {
    Io(io::Error),
    /// The input ended in the middle of a value.
    Truncated,
    /// Not an RDB file (no `VALKEY` or `REDIS` magic).
    Signature,
    /// An RDB version that isn't accepted: newer than [`RDB_VERSION`], or not Valkey's.
    Version(u16),
    /// An object type that only a foreign version can have.
    ForeignType(u8),
    /// The CRC64 footer doesn't match.
    Checksum,
    /// It comes to more than there's room for.
    TooLarge,
    /// Structurally invalid data.
    Corrupt(&'static str),
    /// Valid RDB this engine can't hold: module values…
    Unsupported(&'static str),
    /// An aggregate with no elements (`RDB_LOAD_ERR_EMPTY_KEY`): skipped when loading a file.
    EmptyKey,
}

impl std::fmt::Display for RdbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RdbError::Io(e) => write!(f, "I/O error: {e}"),
            RdbError::Truncated => f.write_str("unexpected end of RDB data"),
            RdbError::Signature => f.write_str("not an RDB file (wrong signature)"),
            RdbError::Version(v) => write!(f, "can't handle RDB format version {v} (newest supported: {RDB_VERSION})"),
            RdbError::ForeignType(t) => write!(f, "unsupported foreign data type {t}"),
            RdbError::Checksum => f.write_str("RDB checksum mismatch"),
            RdbError::TooLarge => f.write_str("more data than there is room for"),
            RdbError::Corrupt(what) => write!(f, "corrupt RDB data: {what}"),
            RdbError::Unsupported(what) => write!(f, "unsupported RDB content: {what}"),
            RdbError::EmptyKey => f.write_str("empty key in RDB data"),
        }
    }
}

impl std::error::Error for RdbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RdbError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for RdbError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof { RdbError::Truncated } else { RdbError::Io(e) }
    }
}

/// `DUMP`: the value serialized with its type, the RDB version and a CRC64 footer.
pub fn dump(value: crate::value::ValueRef<'_>) -> Vec<u8> {
    let mut e = encode::Encoder::default();
    e.object(value);
    footer(e.out)
}

fn footer(mut out: Vec<u8>) -> Vec<u8> {
    out.extend_from_slice(&RDB_VERSION.to_le_bytes());
    let crc = crc64(0, &out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// `rdbSavedObjectLen` (DEBUG OBJECT's `serializedlength`): the value's bytes in an RDB file,
/// without its type byte.
pub fn saved_len(value: crate::value::ValueRef<'_>) -> usize {
    let mut e = encode::Encoder::default();
    e.body(value);
    e.out.len()
}

/// `RESTORE`: deserialize a [`dump`] payload (or one from any version `cfg` accepts), choosing
/// encodings by `cfg`. [`RdbError::Version`] and [`RdbError::Checksum`] report a bad footer.
pub fn restore(payload: &[u8], cfg: &Config) -> Result<Value, RdbError> {
    restore_with(payload, cfg, false, u64::MAX)
}

/// [`restore`]; `skip_crc` trusts the checksum (DEBUG SET-SKIP-CHECKSUM-VALIDATION). Its compressed strings may come to `room` bytes.
pub fn restore_with(payload: &[u8], cfg: &Config, skip_crc: bool, room: u64) -> Result<Value, RdbError> {
    let ver = verify_payload(payload, cfg, skip_crc)?;
    // The object is read from the whole buffer: one that overruns into the footer is not rejected.
    let mut d = Dec::new(SliceSrc::new(payload), cfg, ver);
    d.room = room;
    let t = d.byte()?;
    if FOREIGN.contains(&ver) && (FOREIGN_TYPE_MIN..=ty::PATH_HASH).contains(&t) {
        return Err(RdbError::ForeignType(t));
    }
    d.object(t)
}

/// `FUNCTION DUMP`: every library as a `FUNCTION2` record, then the RDB version and CRC64 footer.
pub fn dump_functions<'a>(codes: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut scratch = Vec::new();
    for code in codes {
        out.push(op::FUNCTION2);
        encode::put_string(&mut out, code, &mut scratch);
    }
    footer(out)
}

/// Why a `FUNCTION RESTORE` payload was rejected (the reply's message, without `ERR`).
#[derive(Debug, PartialEq)]
pub enum FunctionsPayloadError {
    /// Bad footer: "DUMP payload version or checksum are wrong".
    Footer,
    Message(&'static str),
}

/// `FUNCTION RESTORE`: the library sources of a [`dump_functions`] payload.
pub fn restore_functions(payload: &[u8], cfg: &Config, skip_crc: bool) -> Result<Vec<Vec<u8>>, FunctionsPayloadError> {
    let ver = verify_payload(payload, cfg, skip_crc).map_err(|_| FunctionsPayloadError::Footer)?;
    // Records are read from the whole buffer (a string may overrun into the footer)
    // until only the footer is left.
    let mut d = Dec::new(SliceSrc::new(payload), cfg, ver);
    d.room = if cfg.maxmemory == 0 { u64::MAX } else { cfg.maxmemory };
    let mut codes = Vec::new();
    while payload.len() - d.src().pos() > 10 {
        let t = d.byte().map_err(|_| FunctionsPayloadError::Message("can not read data type"))?;
        match t {
            op::FUNCTION_PRE_GA => return Err(FunctionsPayloadError::Message("Pre-GA function format not supported")),
            op::FUNCTION2 => {}
            _ => return Err(FunctionsPayloadError::Message("given type is not a function")),
        }
        let mut code = Vec::new();
        d.string(&mut code).map_err(|_| FunctionsPayloadError::Message("Failed loading library payload"))?;
        codes.push(code);
    }
    Ok(codes)
}

/// `verifyDumpPayload`: check the footer, returning its version. Too short to have one counts as a
/// checksum failure.
fn verify_payload(p: &[u8], cfg: &Config, skip_crc: bool) -> Result<u16, RdbError> {
    let Some((body, crc)) = p.split_last_chunk::<8>() else { return Err(RdbError::Checksum) };
    let Some(&ver) = body.last_chunk::<2>() else { return Err(RdbError::Checksum) };
    let ver = u16::from_le_bytes(ver);
    if !accepted(ver, cfg) {
        return Err(RdbError::Version(ver));
    }
    if !skip_crc && u64::from_le_bytes(*crc) != crc64(0, body) {
        return Err(RdbError::Checksum);
    }
    Ok(ver)
}

/// Write a whole RDB file: the standard aux fields (`valkey-ver`, `redis-bits`, `ctime`,
/// `used-mem`, `aof-base`; entries of `aux` with the same name override them, others are added),
/// the function libraries, then every non-empty database (indexes may repeat) with expiries,
/// skipping keys that have already expired.
pub fn save<'a>(
    dbs: impl Iterator<Item = (usize, &'a Db)>,
    aux: &[(&str, &str)],
    functions: &[Vec<u8>],
    w: &mut impl Write,
) -> io::Result<()> {
    let now = crate::util::now_ms();
    let dbs: Vec<(usize, &Db)> = dbs.collect();
    let used = dbs.iter().map(|(_, d)| d.used_bytes()).sum::<usize>().to_string();
    let ctime = (now / 1000).to_string();
    let std_aux: [(&str, &str); 5] = [
        ("valkey-ver", crate::commands::server::VALKEY_VERSION),
        ("redis-bits", "64"),
        ("ctime", &ctime),
        ("used-mem", &used),
        ("aof-base", "0"),
    ];
    let mut fields: Vec<(&str, &str)> = Vec::with_capacity(std_aux.len() + aux.len());
    for (i, &(k, v)) in std_aux.iter().enumerate() {
        if i == std_aux.len() - 1 {
            fields.extend(aux.iter().copied().filter(|(k, _)| !std_aux.iter().any(|(s, _)| s == k)));
        }
        fields.push((k, aux.iter().find(|(a, _)| *a == k).map_or(v, |&(_, v)| v)));
    }
    let mut out = RdbWriter::new(w, &fields)?;
    for f in functions {
        out.function(f)?;
    }
    for (i, db) in dbs {
        if db.is_empty() {
            continue;
        }
        out.begin_db(i, db.len() as u64, db.expires() as u64)?;
        for (k, e) in db.keys.iter() {
            if !e.expired(now) {
                out.entry(k, e, Lru::None)?;
            }
        }
    }
    out.finish()?;
    Ok(())
}

/// Something read from an RDB file, in file order.
#[derive(Debug)]
pub enum LoadItem<'a> {
    /// An `AUX` field.
    Aux { key: &'a [u8], value: &'a [u8] },
    /// A `FUNCTION2` record: the library source, not loaded.
    Function(Vec<u8>),
    /// `RESIZEDB`: how many keys (and keys with a TTL) database `db` is about to receive.
    ResizeDb { db: usize, keys: u64, expires: u64 },
    /// A key. Its LRU/LFU field comes from the `IDLE` / `FREQ` opcodes (or is fresh). Keys whose
    /// expiry has passed are delivered too (counted in [`LoadInfo::expired`]): the sink decides.
    Entry { db: usize, key: Str, entry: Entry },
}

/// What [`load`] read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadInfo {
    pub version: u16,
    pub keys: u64,
    /// Keys delivered with an expiry already in the past.
    pub expired: u64,
    /// Empty aggregates skipped.
    pub empty_skipped: u64,
    pub functions: u64,
}

/// Read an RDB file of a version `cfg` accepts, handing each item to `sink`. The CRC64 trailer is
/// verified unless it is zero. Module data is [`RdbError::Unsupported`]. `SELECTDB` beyond
/// `cfg.databases` is an error.
pub fn load(data: impl Read, cfg: &Config, sink: impl FnMut(LoadItem) -> Result<(), RdbError>) -> Result<LoadInfo, RdbError> {
    load_file(data, cfg, false, sink)
}

/// [`load`] for a snapshot roll itself wrote, whenever that was.
pub fn load_snapshot(data: impl Read, cfg: &Config, sink: impl FnMut(LoadItem) -> Result<(), RdbError>) -> Result<LoadInfo, RdbError> {
    load_file(data, cfg, true, sink)
}

fn load_file(data: impl Read, cfg: &Config, own: bool, mut sink: impl FnMut(LoadItem) -> Result<(), RdbError>) -> Result<LoadInfo, RdbError> {
    let now = crate::util::now_ms();
    let mut d = Dec::new(IoSrc::new(data), cfg, RDB_VERSION);
    let mut magic = [0u8; 9];
    d.fill(&mut magic)?;
    let valkey = &magic[..6] == b"VALKEY";
    if !valkey && &magic[..6] != b"REDIS0" {
        return Err(RdbError::Signature);
    }
    let ver = magic[6..].iter().take_while(|c| c.is_ascii_digit()).fold(0u16, |v, c| v * 10 + (c - b'0') as u16);
    let old = own && !valkey && ver == OLD_SNAPSHOT;
    if !old && (valkey != (ver > *FOREIGN.end()) || !accepted(ver, cfg)) {
        return Err(RdbError::Version(ver));
    }
    d.ver = ver;
    let mut info = LoadInfo { version: ver, ..Default::default() };
    let (mut db, mut expire, mut idle, mut freq) = (0usize, -1i64, None::<u64>, None::<u8>);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    loop {
        let t = d.byte()?;
        if !valkey && !old && (FOREIGN_TYPE_MIN..=op::SLOT_IMPORT).contains(&t) {
            return Err(RdbError::ForeignType(t));
        }
        match t {
            op::EXPIRETIME => {
                let mut s = [0u8; 4];
                d.fill(&mut s)?;
                expire = i32::from_le_bytes(s) as i64 * 1000;
            }
            op::EXPIRETIME_MS => expire = d.ms()?,
            op::FREQ => freq = Some(d.byte()?),
            op::IDLE => idle = Some(d.len()?),
            op::EOF => break,
            op::SELECTDB => {
                let n = d.len()?;
                if n >= cfg.databases as u64 {
                    return Err(RdbError::Corrupt("SELECTDB index out of range"));
                }
                db = n as usize;
            }
            op::RESIZEDB => {
                let (keys, expires) = (d.len()?, d.len()?);
                sink(LoadItem::ResizeDb { db, keys, expires })?;
            }
            op::SLOT_INFO => {
                for _ in 0..3 {
                    d.len()?;
                }
            }
            op::AUX => {
                d.string(&mut a)?;
                d.string(&mut b)?;
                sink(LoadItem::Aux { key: &a, value: &b })?;
            }
            op::MODULE_AUX => return Err(RdbError::Unsupported("module data")),
            op::FUNCTION_PRE_GA => return Err(RdbError::Unsupported("pre-release function format")),
            op::FUNCTION2 => {
                let mut code = Vec::new();
                d.string(&mut code)?;
                info.functions += 1;
                sink(LoadItem::Function(code))?;
            }
            op::SLOT_IMPORT => return Err(RdbError::Unsupported("a slot import in progress")),
            _ => {
                d.string(&mut a)?;
                match if old { d.old_object(t) } else { d.object(t) } {
                    Ok(value) => {
                        // -1 is the "no expiry" sentinel; other times <= 0 are long past.
                        let at = if expire == -1 { 0 } else { expire.max(1) };
                        info.keys += 1;
                        if at != 0 && at < now {
                            info.expired += 1;
                        }
                        let lru = crate::engine::Engine::restored_lru(cfg, freq, idle, now);
                        let entry = Entry::with_expire(value, at, lru);
                        sink(LoadItem::Entry { db, key: Str::from_slice(&a), entry })?;
                    }
                    Err(RdbError::EmptyKey) => info.empty_skipped += 1,
                    Err(e) => return Err(e),
                }
                (expire, idle, freq) = (-1, None, None);
            }
        }
    }
    if ver >= 5 {
        let expected = d.crc();
        let mut c = [0u8; 8];
        d.fill(&mut c)?;
        let c = u64::from_le_bytes(c);
        if c != 0 && c != expected {
            return Err(RdbError::Checksum);
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests;

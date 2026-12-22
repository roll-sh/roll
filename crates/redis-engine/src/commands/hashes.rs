//! Hash commands, including hash field expiration (HEXPIRE & co, HGETEX, HSETEX, HGETDEL).
//!
//! Field expiry follows Valkey's model (`t_hash.c`):
//!
//! - An expired field reads as missing everywhere but HLEN, which still counts it. No read deletes
//!   it: active expiry does ([`active_expire_fields`]), propagated as one `HDEL key field…`, with a
//!   `hexpired` event, and `del` if the hash became empty. Valkey runs that from its cron; here it
//!   also runs when a hash with due fields is looked up (`Engine::expire_if_needed`), so commands
//!   see what they would see where the cron already ran (not while active expiry is off with DEBUG
//!   SET-ACTIVE-EXPIRE 0, or paused).
//! - A write that finds an expired field replaces it as if it weren't there, with a `hexpired`
//!   event first.
//! - A write is propagated so that a replica, which sees expired fields as present until told
//!   otherwise, ends up the same: with the final value and absolute expiry, and without the fields
//!   it didn't change.
//! - Replicas, and a primary while CLIENT PAUSE holds back expiry, never delete but hide expired
//!   fields from clients; replayed effects see every field.

use super::keys::{ScanOpts, parse_cursor, scan_reply};
use super::*;
use crate::cmd;
use crate::decimal::{self, IncrError};
use crate::engine::{Effect, Engine, Mode};
use crate::notify;
use crate::types::Hash;
use crate::types::hash::{Limits, expired};
use crate::util::{fmt_i64, parse_i64};
use crate::value::{Entry, Kind, Str, Value, ValueRef};
use std::time::Instant;

pub static COMMANDS: &[Command] = &[
    cmd!("hset", -4, WRITE | DENYOOM | FAST, 1, 1, 1, hset, Hash),
    cmd!("hmset", -4, WRITE | DENYOOM | FAST, 1, 1, 1, hset, Hash),
    cmd!("hsetnx", 4, WRITE | DENYOOM | FAST, 1, 1, 1, hsetnx, Hash),
    cmd!("hget", 3, READONLY | FAST, 1, 1, 1, hget, Hash),
    cmd!("hmget", -3, READONLY | FAST, 1, 1, 1, hmget, Hash),
    cmd!("hgetall", 2, READONLY, 1, 1, 1, hgetall, Hash),
    cmd!("hkeys", 2, READONLY, 1, 1, 1, hkeys, Hash),
    cmd!("hvals", 2, READONLY, 1, 1, 1, hvals, Hash),
    cmd!("hdel", -3, WRITE | FAST, 1, 1, 1, hdel, Hash),
    cmd!("hlen", 2, READONLY | FAST, 1, 1, 1, hlen, Hash),
    cmd!("hstrlen", 3, READONLY | FAST, 1, 1, 1, hstrlen, Hash),
    cmd!("hexists", 3, READONLY | FAST, 1, 1, 1, hexists, Hash),
    cmd!("hincrby", 4, WRITE | DENYOOM | FAST, 1, 1, 1, hincrby, Hash),
    cmd!("hincrbyfloat", 4, WRITE | DENYOOM | FAST, 1, 1, 1, hincrbyfloat, Hash),
    cmd!("hrandfield", -2, READONLY, 1, 1, 1, hrandfield, Hash),
    cmd!("hscan", -3, READONLY, 1, 1, 1, hscan, Hash),
    cmd!("hexpire", -6, WRITE | FAST, 1, 1, 1, hexpire, Hash),
    cmd!("hpexpire", -6, WRITE | FAST, 1, 1, 1, hpexpire, Hash),
    cmd!("hexpireat", -6, WRITE | FAST, 1, 1, 1, hexpireat, Hash),
    cmd!("hpexpireat", -6, WRITE | FAST, 1, 1, 1, hpexpireat, Hash),
    cmd!("httl", -5, READONLY | FAST, 1, 1, 1, httl, Hash),
    cmd!("hpttl", -5, READONLY | FAST, 1, 1, 1, hpttl, Hash),
    cmd!("hexpiretime", -5, READONLY | FAST, 1, 1, 1, hexpiretime, Hash),
    cmd!("hpexpiretime", -5, READONLY | FAST, 1, 1, 1, hpexpiretime, Hash),
    cmd!("hpersist", -5, WRITE | FAST, 1, 1, 1, hpersist, Hash),
    cmd!("hgetdel", -5, WRITE | FAST, 1, 1, 1, hgetdel, Hash),
    cmd!("hgetex", -5, WRITE | FAST, 1, 1, 1, hgetex, Hash),
    cmd!("hsetex", -6, WRITE | DENYOOM | FAST, 1, 1, 1, hsetex, Hash),
];

/// Fields named by one propagated HDEL at most (`EXPIRE_BULK_LIMIT`).
const EXPIRE_BULK: usize = 1024;

const NUMFIELDS: Error = Error::new("ERR numfields should be greater than 0 and match the provided number of fields");
const NOT_INT_VALUE: Error = Error::new("ERR hash value is not an integer");
const NOT_FLOAT_VALUE: Error = Error::new("ERR hash value is not a float");

// Per-field results of the expiration commands (`expiryModificationResult`).
const NO_FIELD: i64 = -2;
const NO_TTL: i64 = -1;
const NO_CONDITION: i64 = 0;
const UPDATED: i64 = 1;
const DELETED: i64 = 2;

fn b(s: &'static str) -> Bytes {
    Bytes::from_static(s.as_bytes())
}

fn int_bytes(i: i64) -> Bytes {
    Bytes::from(fmt_i64(i))
}

// ---- context helpers ----

/// The time fields are checked against: those with `0 < expire < now` read as missing.
struct Clock {
    now: i64,
}

fn clock(cx: &Cx) -> Clock {
    if cx.mode == Mode::Replay {
        // The primary decides what expired; its HDELs follow. DEBUG SET-ALLOW-ACCESS-EXPIRED
        // shows expired fields as they are.
        Clock { now: i64::MIN }
    } else {
        Clock { now: cx.now }
    }
}

/// `checkAlreadyExpired`: a field with this expiry goes right away.
fn already_expired(cx: &Cx, at: i64) -> bool {
    at <= cx.now && !cx.eng.replica && cx.mode != Mode::Replay
}

fn limits(cx: &Cx) -> Limits {
    Limits::of(cx.cfg())
}

/// The hash at `key` in the current database, without any lookup side effects.
fn hash_ref<'a>(cx: &'a Cx, key: &[u8]) -> Option<&'a Hash> {
    match cx.eng.dbs[cx.client.db].keys.get(key).map(|e| e.value()) {
        Some(ValueRef::Hash(h)) => Some(h),
        _ => None,
    }
}

/// Run `f` on the hash at `key`, keeping the database's memory accounting and its index of hashes
/// with field TTLs right. The caller
/// signals the change (`cx.touch`) and emits events.
fn with_hash<R>(cx: &mut Cx, key: &[u8], f: impl FnOnce(&mut Hash) -> R) -> Option<R> {
    let db = cx.client.db;
    let d = &mut cx.eng.dbs[db];
    let Some(Value::Hash(h)) = d.keys.get_mut(key).and_then(|e| e.into_aggregate_mut()) else { return None };
    let (old, due) = (h.mem(), h.min_expire());
    let r = f(h);
    let new = h.mem();
    let moved = h.min_expire() != due;
    d.mem = (d.mem + new).saturating_sub(old);
    if moved {
        d.sync_field_expiry(key);
    }
    Some(r)
}

/// `lookupKeyRead` + type check: is there a hash at `key`? (Expiry, LRU, hit/miss stats.)
fn read_hash(cx: &mut Cx, key: &[u8]) -> Result<bool, Error> {
    Ok(cx.get_hash(key)?.is_some())
}

/// `lookupKeyWrite` + type check.
fn write_hash(cx: &mut Cx, key: &[u8]) -> Result<bool, Error> {
    Ok(match cx.get_mut_typed(key, Kind::Hash)? {
        Some(mut e) => {
            e.unchanged();
            true
        }
        None => false,
    })
}

/// Add an empty hash at `key` (absent), emitting `new`. The caller fills it in.
fn create_hash(cx: &mut Cx, key: &[u8]) {
    let lru = cx.eng.new_lru(cx.now);
    let db = cx.client.db;
    cx.eng.dbs[db].insert_new(key, Entry::new(Value::Hash(Box::default()), lru));
    cx.notify(notify::NEW, "new", key);
}

/// `hashTypeLookupWriteOrCreate`.
fn write_or_create(cx: &mut Cx, key: &[u8]) -> Result<(), Error> {
    if !write_hash(cx, key)? {
        create_hash(cx, key);
    }
    Ok(())
}

/// Remove the hash at `key` from the keyspace, emitting `del` (the caller signals the change).
fn drop_if_empty(cx: &mut Cx, key: &[u8]) {
    if hash_ref(cx, key).is_some_and(|h| h.is_empty()) {
        let db = cx.client.db;
        cx.eng.dbs[db].remove(key);
        cx.notify(notify::GENERIC, "del", key);
    }
}

fn has_ttls(cx: &Cx, key: &[u8]) -> bool {
    hash_ref(cx, key).is_some_and(|h| h.has_expiring())
}

/// The value and expiry of `field`, unless it's missing or expired.
fn visible<'a>(cx: &'a Cx, key: &[u8], field: &[u8]) -> Option<(&'a [u8], i64)> {
    let now = clock(cx).now;
    hash_ref(cx, key)?.get_entry(field).filter(|&(_, at)| !expired(at, now))
}

fn field_reply(cx: &Cx, key: &[u8], field: &[u8]) -> Reply {
    visible(cx, key, field).map_or(Reply::Nil, |(v, _)| Reply::bulk(v))
}

/// `hashTypeSet`: set a field with an expiry (0 = none), or with the one it has (`keep`). Returns
/// whether the field is new and whether it replaced one that had expired (which counts as new).
fn set_field(cx: &mut Cx, key: &[u8], field: &[u8], value: &[u8], at: i64, keep: bool) -> (bool, bool) {
    let lim = limits(cx);
    let prev = hash_ref(cx, key).filter(|h| h.has_expiring()).and_then(|h| h.expire_of(field)).unwrap_or(0);
    let gone = prev != 0 && already_expired(cx, prev);
    let at = if keep && !gone { prev } else { at };
    let new = with_hash(cx, key, |h| h.set(field, value, at, lim)).unwrap_or(false);
    (new || gone, gone)
}

/// `hashTypeDelete`: delete a field unless it already reads as missing.
fn delete_field(cx: &mut Cx, key: &[u8], field: &[u8]) -> bool {
    visible(cx, key, field).is_some() && with_hash(cx, key, |h| h.remove(field)).unwrap_or(false)
}

/// Count and announce the expired fields a write replaced.
fn overwrote_expired(cx: &mut Cx, key: &[u8], n: usize) {
    if n > 0 {
        cx.eng.stats.expired_fields += n as u64;
        cx.notify(notify::HASH, "hexpired", key);
    }
}

/// `propagateFieldsDeletion`: HDELs of their own, ahead of the running command's effect.
fn propagate_deletion(eng: &mut Engine, db: usize, key: &[u8], fields: &[impl AsRef<[u8]>]) {
    for some in fields.chunks(EXPIRE_BULK) {
        let mut args = vec![b("HDEL"), Bytes::copy_from_slice(key)];
        args.extend(some.iter().map(|f| Bytes::copy_from_slice(f.as_ref())));
        eng.effects.push(Effect { db: db as u16, args });
    }
}

/// `cmd key field…`, the fields this command changed.
fn propagate_fields(cx: &mut Cx, mut head: Vec<Bytes>, fields: Vec<Bytes>) {
    head.extend(fields);
    cx.propagate_as(head);
}

/// A field's value for other commands (SORT's `*->field`).
pub(crate) fn field_value(cx: &Cx, key: &[u8], field: &[u8]) -> Option<Vec<u8>> {
    visible(cx, key, field).map(|(v, _)| v.to_vec())
}

// ---- active field expiry (called by the engine) ----

/// Delete the due fields of the hash at `key` (`dbReclaimExpiredFields`). Returns how many, and
/// whether that deleted the whole hash.
pub(crate) fn expire_fields(eng: &mut Engine, db: usize, key: &[u8], now: i64) -> (usize, bool) {
    let d = &mut eng.dbs[db];
    let Some(Value::Hash(h)) = d.keys.get_mut(key).and_then(|e| e.into_aggregate_mut()) else {
        // Not a hash (any more): drop a stale index entry.
        d.sync_field_expiry(key);
        return (0, false);
    };
    let old = h.mem();
    let gone = h.expire_due(now);
    let empty = h.is_empty();
    if !gone.is_empty() && !empty {
        h.shrink();
    }
    let new = h.mem();
    d.mem = (d.mem + new).saturating_sub(old);
    d.sync_field_expiry(key);
    if gone.is_empty() {
        return (0, false);
    }
    propagate_deletion(eng, db, key, &gone);
    eng.stats.expired_fields += gone.len() as u64;
    eng.sig.touch_quiet(db as u16, key);
    eng.sig.notify(notify::EXPIRED, "hexpired", db as u16, key);
    if empty {
        eng.dbs[db].remove(key);
        eng.sig.notify(notify::GENERIC, "del", db as u16, key);
    }
    (gone.len(), empty)
}

/// One active field-expiry step over database `db`: expires the hashes whose next field expiry
/// has passed. Returns fields expired.
pub(crate) fn active_expire_fields(eng: &mut Engine, db: usize, now: i64, start: Instant, budget_us: u64) -> usize {
    const SAMPLE: usize = 64;
    if eng.dbs[db].field_expires.is_empty() {
        return 0;
    }
    let mut due: Vec<Str> = Vec::new();
    let mut sampled = 0;
    let mut cursor = eng.dbs[db].field_expire_cursor;
    loop {
        cursor = eng.dbs[db].field_expires.scan(cursor, |k, at| {
            sampled += 1;
            if *at <= now {
                due.push(k.clone());
            }
        });
        if cursor == 0 || sampled >= SAMPLE {
            break;
        }
    }
    eng.dbs[db].field_expire_cursor = cursor;
    let mut total = 0;
    for k in due {
        if !eng.dbs[db].keys.get(&k).is_some_and(|e| e.expired(now)) {
            total += expire_fields(eng, db, &k, now).0;
        }
        if start.elapsed().as_micros() as u64 > budget_us {
            break;
        }
    }
    total
}

// ---- basic commands ----

/// HSET key field value [field value …] / HMSET (same, replies OK)
pub fn hset(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    if !args.len().is_multiple_of(2) {
        return Err(arity_error(cx.cmd.name));
    }
    let key = &args[1];
    write_or_create(cx, key)?;
    let lim = limits(cx);
    let pairs = (args.len() - 2) / 2;
    let (mut created, mut gone) = (0, 0);
    if has_ttls(cx, key) {
        with_hash(cx, key, |h| h.prepare(pairs, args[2..].iter().map(|a| a.len()), lim));
        for kv in args[2..].chunks(2) {
            let (new, expired) = set_field(cx, key, &kv[0], &kv[1], 0, false);
            created += new as usize;
            gone += expired as usize;
        }
    } else {
        created = with_hash(cx, key, |h| {
            h.prepare(pairs, args[2..].iter().map(|a| a.len()), lim);
            args[2..].chunks(2).filter(|kv| h.set(&kv[0], &kv[1], 0, lim)).count()
        })
        .unwrap_or(0);
    }
    cx.touch(key);
    cx.changes(pairs);
    overwrote_expired(cx, key, gone);
    cx.notify(notify::HASH, "hset", key);
    Ok(if cx.cmd.name == "hset" { Reply::Int(created as i64) } else { Reply::Ok })
}

pub fn hsetnx(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let (key, field, value) = (&args[1], &args[2], &args[3]);
    write_or_create(cx, key)?;
    if visible(cx, key, field).is_some() {
        return Ok(Reply::Int(0));
    }
    let had_ttls = has_ttls(cx, key);
    let (_, gone) = set_field(cx, key, field, value, 0, false);
    cx.touch(key);
    overwrote_expired(cx, key, gone as usize);
    cx.notify(notify::HASH, "hset", key);
    if had_ttls {
        // A replica may still have the expired field.
        cx.propagate_as(vec![b("HSET"), key.clone(), field.clone(), value.clone()]);
    }
    Ok(Reply::Int(1))
}

pub fn hget(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    read_hash(cx, &args[1])?;
    Ok(field_reply(cx, &args[1], &args[2]))
}

pub fn hmget(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    read_hash(cx, &args[1])?;
    Ok(Reply::Array(args[2..].iter().map(|f| field_reply(cx, &args[1], f)).collect()))
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Keys,
    Values,
    Both,
}

fn getall(cx: &mut Cx, key: &[u8], what: What) -> CmdResult {
    let empty = || if what == What::Both { Reply::Map(Vec::new()) } else { Reply::Array(Vec::new()) };
    if !read_hash(cx, key)? {
        return Ok(empty());
    }
    let now = clock(cx).now;
    let h = hash_ref(cx, key).expect("looked up");
    let live = h.iter_live(now);
    Ok(match what {
        What::Both => {
            let mut m = Vec::with_capacity(h.len());
            m.extend(live.map(|(f, v)| (Reply::bulk(f), Reply::bulk(v))));
            Reply::Map(m)
        }
        What::Keys => Reply::Array(live.map(|(f, _)| Reply::bulk(f)).collect()),
        What::Values => Reply::Array(live.map(|(_, v)| Reply::bulk(v)).collect()),
    })
}

pub fn hgetall(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    getall(cx, &args[1], What::Both)
}

pub fn hkeys(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    getall(cx, &args[1], What::Keys)
}

pub fn hvals(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    getall(cx, &args[1], What::Values)
}

/// Delete `fields`: how many were there, and the HDEL to propagate instead of the command when a
/// replica might still see one that wasn't (`None`: the command itself does).
fn delete_fields(cx: &mut Cx, key: &Bytes, fields: &[Bytes], mut each: impl FnMut(&Cx, &Bytes)) -> usize {
    let had_ttls = has_ttls(cx, key);
    let mut gone = Vec::new();
    let mut missing = false;
    for f in fields {
        each(cx, f);
        if delete_field(cx, key, f) {
            gone.push(f.clone());
        } else {
            missing = true;
        }
    }
    let n = gone.len();
    if n > 0 {
        cx.touch(key);
        cx.changes(n);
        cx.notify(notify::HASH, "hdel", key);
        drop_if_empty(cx, key);
        if had_ttls && missing {
            propagate_fields(cx, vec![b("HDEL"), key.clone()], gone);
        }
    }
    n
}

pub fn hdel(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    if !write_hash(cx, key)? {
        return Ok(Reply::Int(0));
    }
    Ok(Reply::Int(delete_fields(cx, key, &args[2..], |_, _| {}) as i64))
}

pub fn hlen(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    Ok(Reply::Int(cx.get_hash(&args[1])?.map_or(0, |h| h.len()) as i64))
}

pub fn hstrlen(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    read_hash(cx, &args[1])?;
    Ok(Reply::Int(visible(cx, &args[1], &args[2]).map_or(0, |(v, _)| v.len()) as i64))
}

pub fn hexists(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    read_hash(cx, &args[1])?;
    Ok(Reply::Int(visible(cx, &args[1], &args[2]).is_some() as i64))
}

/// Store the result of HINCRBY / HINCRBYFLOAT, which keeps the field's TTL.
fn store_incr(cx: &mut Cx, key: &Bytes, field: &Bytes, new: &Bytes, at: i64, event: &'static str) {
    let (_, gone) = set_field(cx, key, field, new, at, false);
    cx.touch(key);
    overwrote_expired(cx, key, gone as usize);
    cx.notify(notify::HASH, event, key);
}

/// The final value, with the expiry it kept: what a replica gets of an increment.
fn propagate_value(cx: &mut Cx, key: &Bytes, field: &Bytes, new: Bytes, at: i64) {
    cx.propagate_as(if at == 0 {
        vec![b("HSET"), key.clone(), field.clone(), new]
    } else {
        vec![b("HSETEX"), key.clone(), b("PXAT"), int_bytes(at), b("FIELDS"), b("1"), field.clone(), new]
    });
}

pub fn hincrby(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let incr = int(&args[3])?;
    let (key, field) = (&args[1], &args[2]);
    write_or_create(cx, key)?;
    let (cur, at) = match visible(cx, key, field) {
        Some((v, at)) => (parse_i64(v).ok_or(NOT_INT_VALUE)?, at),
        None => (0, 0),
    };
    let new = cur.checked_add(incr).ok_or(OVERFLOW)?;
    let had_ttls = has_ttls(cx, key);
    let s = int_bytes(new);
    store_incr(cx, key, field, &s, at, "hincrby");
    if had_ttls {
        propagate_value(cx, key, field, s, at);
    }
    Ok(Reply::Int(new))
}

/// `inf`/`infinity` (any case, optional sign): parses as a long double but is rejected.
fn is_inf(s: &[u8]) -> bool {
    let l = s.to_ascii_lowercase();
    let b = l.strip_prefix(b"-").or_else(|| l.strip_prefix(b"+")).unwrap_or(&l);
    b == b"inf" || b == b"infinity"
}

/// Would `string2ld` accept this (finite, or an infinity literal)?
fn long_double_ok(s: &[u8]) -> bool {
    decimal::valid(s)
}

pub fn hincrbyfloat(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let (key, field, incr) = (&args[1], &args[2], &args[3]);
    if !long_double_ok(incr) {
        return Err(NOT_FLOAT);
    }
    if is_inf(incr) {
        return Err(Error::new("ERR value is NaN or Infinity"));
    }
    write_or_create(cx, key)?;
    let (cur, at) = match visible(cx, key, field) {
        Some((v, at)) => (Bytes::copy_from_slice(v), at),
        None => (b("0"), 0),
    };
    if !long_double_ok(&cur) {
        return Err(NOT_FLOAT_VALUE);
    }
    let new = decimal::incr_by_float(&cur, incr).map_err(|e| match e {
        IncrError::NotFloat => NOT_FLOAT_VALUE,
        IncrError::NanOrInf => Error::new("ERR increment would produce NaN or Infinity"),
    })?;
    let new = Bytes::from(new);
    store_incr(cx, key, field, &new, at, "hincrbyfloat");
    propagate_value(cx, key, field, new.clone(), at);
    Ok(Reply::Bulk(new))
}

// ---- HRANDFIELD ----

/// HRANDFIELD key [count [WITHVALUES]]
pub fn hrandfield(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    if args.len() >= 3 {
        let l = int(&args[2])?;
        if l == i64::MIN {
            return Err(Error::new(
                "ERR value is out of range, value must between -9223372036854775807 and 9223372036854775807",
            ));
        }
        if args.len() > 4 || (args.len() == 4 && !eq(&args[3], "withvalues")) {
            return Err(SYNTAX);
        }
        let withvalues = args.len() == 4;
        if withvalues && !(-(i64::MAX / 2)..=i64::MAX / 2).contains(&l) {
            return Err(Error::new("ERR value is out of range"));
        }
        return hrandfield_count(cx, key, l, withvalues);
    }
    if !read_hash(cx, key)? {
        return Ok(Reply::Nil);
    }
    let now = clock(cx).now;
    let Engine { dbs, rng, .. } = &mut *cx.eng;
    let Some(ValueRef::Hash(h)) = dbs[cx.client.db].keys.get(key).map(|e| e.value()) else { return Ok(Reply::Nil) };
    Ok(random_live(h, rng, now).map_or(Reply::Nil, |(f, _)| Reply::bulk(f)))
}

/// A random field that hasn't expired.
fn random_live<'h>(h: &'h Hash, rng: &mut crate::util::Rng, now: i64) -> Option<(&'h [u8], &'h [u8])> {
    if !h.has_expiring() {
        return h.random(rng);
    }
    let live: Vec<_> = h.iter_live(now).collect();
    if live.is_empty() { None } else { Some(live[rng.below(live.len())]) }
}

fn hrandfield_count(cx: &mut Cx, key: &[u8], l: i64, withvalues: bool) -> CmdResult {
    if !read_hash(cx, key)? {
        return Ok(Reply::Array(Vec::new()));
    }
    let now = clock(cx).now;
    let (count, uniq) = if l >= 0 { (l as u64, true) } else { (l.unsigned_abs(), false) };
    if count == 0 {
        return Ok(Reply::Array(Vec::new()));
    }
    let resp3 = cx.resp() >= 3;
    let budget = cx.reply_budget();
    let Engine { dbs, rng, .. } = &mut *cx.eng;
    let Some(ValueRef::Hash(h)) = dbs[cx.client.db].keys.get(key).map(|e| e.value()) else {
        return Ok(Reply::Array(Vec::new()));
    };
    // With field TTLs, sample from the fields that haven't expired.
    let live: Option<Vec<(&[u8], &[u8])>> = h.has_expiring().then(|| h.iter_live(now).collect());
    let size = live.as_ref().map_or(h.len(), |l| l.len()) as u64;
    if size == 0 {
        return Ok(Reply::Array(Vec::new()));
    }
    let mut out = Vec::new();
    let mut bytes = 0u64;
    let mut emit = |f: &[u8], v: &[u8]| {
        // Whether the reply is past the output buffer limit's budget.
        bytes += f.len() as u64 + 5 + if withvalues { v.len() as u64 + 5 } else { 0 };
        if withvalues && resp3 {
            out.push(Reply::Array(vec![Reply::bulk(f), Reply::bulk(v)]));
        } else {
            out.push(Reply::bulk(f));
            if withvalues {
                out.push(Reply::bulk(v));
            }
        }
        bytes > budget
    };
    if !uniq || count == 1 {
        // CASE 1: sampling with repetitions, until the output buffer limit closes the client.
        for _ in 0..count {
            let (f, v) = match &live {
                Some(l) => l[rng.below(l.len())],
                None => h.random(rng).expect("not empty"),
            };
            if emit(f, v) {
                break;
            }
        }
    } else if count >= size {
        // CASE 2: the whole hash.
        for (f, v) in h.iter_live(now) {
            emit(f, v);
        }
    } else if live.is_some() || h.is_listpack() {
        // CASE 2.5: a uniform subset in stored order (selection sampling).
        let mut need = count;
        for i in 0..size {
            if (rng.below((size - i) as usize) as u64) < need {
                let (f, v) = match &live {
                    Some(l) => l[i as usize],
                    None => h.pack_pair(i as usize).expect("in range"),
                };
                emit(f, v);
                need -= 1;
                if need == 0 {
                    break;
                }
            }
        }
    } else if count * 3 > size {
        // CASE 3: copy everything, then discard random elements.
        let mut all: Vec<(&[u8], &[u8])> = h.iter().map(|(f, v, _)| (f, v)).collect();
        while all.len() as u64 > count {
            let i = rng.below(all.len());
            all.swap_remove(i);
        }
        for (f, v) in all {
            emit(f, v);
        }
    } else {
        // CASE 4: random picks until enough distinct fields.
        let mut seen = std::collections::HashSet::new();
        while (seen.len() as u64) < count {
            let (f, v) = h.random(rng).expect("not empty");
            if seen.insert(f) {
                emit(f, v);
            }
        }
    }
    Ok(Reply::Array(out))
}

// ---- HSCAN ----

/// HSCAN key cursor [MATCH pattern] [COUNT count] [NOVALUES]
pub fn hscan(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let cursor = parse_cursor(&args[2])?;
    let key = &args[1];
    if !read_hash(cx, key)? {
        return Ok(scan_reply(0, Vec::new()));
    }
    let o = ScanOpts::parse(&args[3..], false)?;
    let now = clock(cx).now;
    let h = hash_ref(cx, key).expect("looked up");
    let mut items = Vec::new();
    let mut push = |f: &[u8], v: &[u8], at: i64| {
        if expired(at, now) || !o.matches(f) {
            return;
        }
        items.push(Reply::bulk(f));
        if !o.novalues {
            items.push(Reply::bulk(v));
        }
    };
    if h.is_listpack() {
        for (f, v, at) in h.iter() {
            push(f, v, at);
        }
        return Ok(scan_reply(0, items));
    }
    let mut c = cursor;
    let mut sampled = 0usize;
    let mut left = o.count.saturating_mul(10);
    loop {
        c = h
            .scan_table(c, |f, v, at| {
                sampled += 1;
                push(f, v, at);
            })
            .unwrap_or(0);
        if c == 0 || left == 0 {
            break;
        }
        left -= 1;
        if sampled >= o.count {
            break;
        }
    }
    Ok(scan_reply(c, items))
}

// ---- field expiration ----

/// `numfields field…` from `args[at]`, `per` arguments a field, up to the end of the command.
fn counted_fields(args: &[Bytes], at: usize, per: usize) -> Result<&[Bytes], Error> {
    let n = int(&args[at])?;
    let fields = &args[at + 1..];
    if n <= 0 || n.checked_mul(per as i64) != Some(fields.len() as i64) {
        return Err(NUMFIELDS);
    }
    Ok(fields)
}

/// `FIELDS numfields field…` at a fixed position (HTTL, HPERSIST, HGETDEL): the fields.
fn fixed_fields(args: &[Bytes]) -> Result<&[Bytes], Error> {
    if !eq(&args[2], "fields") {
        return Err(SYNTAX);
    }
    counted_fields(args, 3, 1)
}

/// Where `FIELDS` is, looking from `from` (it needs an argument after it).
fn find_fields(args: &[Bytes], from: usize) -> Result<usize, Error> {
    (from..args.len() - 1).find(|&i| eq(&args[i], "fields")).ok_or(NUMFIELDS)
}

/// `convertExpireArgumentToUnixTime`: absolute ms from a seconds/ms argument relative to `base`.
fn expire_time(cx: &Cx, a: &[u8], secs: bool, base: i64) -> Result<i64, Error> {
    let v = int(a)?;
    let invalid = || Error::msg(format!("ERR invalid expire time in '{}' command", cx.cmd.name));
    if v < 0 {
        return Err(invalid());
    }
    let v = if secs { v.checked_mul(1000).ok_or_else(invalid)? } else { v };
    v.checked_add(base).ok_or_else(invalid)
}

/// The NX, XX, GT and LT options.
#[derive(Clone, Copy, Default)]
struct Cond {
    nx: bool,
    xx: bool,
    gt: bool,
    lt: bool,
}

/// `parseExtendedExpireArgumentsOrReply`.
fn parse_cond(args: &[Bytes]) -> Result<Cond, Error> {
    let mut c = Cond::default();
    for a in args {
        if eq(a, "nx") {
            c.nx = true;
        } else if eq(a, "xx") {
            c.xx = true;
        } else if eq(a, "gt") {
            c.gt = true;
        } else if eq(a, "lt") {
            c.lt = true;
        } else {
            return Err(Error::msg(format!("ERR Unsupported option {}", redis_proto::escape(a))));
        }
    }
    if c.nx && (c.xx || c.gt || c.lt) {
        return Err(Error::new("ERR NX and XX, GT or LT options at the same time are not compatible"));
    }
    if c.gt && c.lt {
        return Err(Error::new("ERR GT and LT options at the same time are not compatible"));
    }
    Ok(c)
}

/// `hashTypeSetExpire`: the expiry of one field, deleting it when that has already passed.
fn expire_field(cx: &mut Cx, key: &[u8], field: &[u8], at: i64, c: Cond) -> i64 {
    let Some((_, cur)) = visible(cx, key, field) else { return NO_FIELD };
    // A field without TTL counts as an infinite one: LT holds, GT doesn't.
    if (c.nx && cur != 0) || (c.xx && cur == 0) || (c.gt && (cur == 0 || at <= cur)) || (c.lt && cur != 0 && at >= cur) {
        return NO_CONDITION;
    }
    if already_expired(cx, at) {
        with_hash(cx, key, |h| h.remove(field));
        return DELETED;
    }
    with_hash(cx, key, |h| h.set_expire(field, at));
    UPDATED
}

/// `hashTypePersist`.
fn persist_field(cx: &mut Cx, key: &[u8], field: &[u8]) -> i64 {
    match visible(cx, key, field) {
        None => NO_FIELD,
        Some((_, 0)) => NO_TTL,
        Some(_) => {
            with_hash(cx, key, |h| h.set_expire(field, 0));
            UPDATED
        }
    }
}

/// HEXPIRE / HPEXPIRE / HEXPIREAT / HPEXPIREAT key time [NX | XX | GT | LT] FIELDS numfields field…
fn hexpire_generic(cx: &mut Cx, args: &[Bytes], secs: bool, relative: bool) -> CmdResult {
    let key = &args[1];
    let fields_at = find_fields(args, 3)?;
    let cond = parse_cond(&args[3..fields_at])?;
    let fields = counted_fields(args, fields_at + 1, 1)?;
    let at = expire_time(cx, &args[2], secs, if relative { cx.now } else { 0 })?;
    write_hash(cx, key)?;
    let had_ttls = has_ttls(cx, key);
    let mut out = Vec::with_capacity(fields.len());
    let (mut updated, mut deleted) = (Vec::new(), Vec::new());
    let mut missing = false;
    for f in fields {
        let r = expire_field(cx, key, f, at, cond);
        match r {
            UPDATED => updated.push(f.clone()),
            DELETED => deleted.push(f.clone()),
            NO_FIELD => missing = true,
            _ => {}
        }
        out.push(Reply::Int(r));
    }
    let n = updated.len() + deleted.len();
    if n == 0 {
        return Ok(Reply::Array(out));
    }
    cx.touch(key);
    cx.changes(n);
    if !deleted.is_empty() {
        cx.eng.stats.expired_fields += deleted.len() as u64;
        cx.notify(notify::HASH, "hexpired", key);
        drop_if_empty(cx, key);
        propagate_fields(cx, vec![b("HDEL"), key.clone()], deleted);
    } else {
        cx.notify(notify::HASH, "hexpire", key);
        // An absolute time, without the fields a replica might still see.
        let fields = if had_ttls && missing { updated } else { fields.to_vec() };
        let mut head = vec![b("HPEXPIREAT"), key.clone(), int_bytes(at)];
        head.extend_from_slice(&args[3..=fields_at]);
        head.push(int_bytes(fields.len() as i64));
        propagate_fields(cx, head, fields);
    }
    Ok(Reply::Array(out))
}

pub fn hexpire(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    hexpire_generic(cx, args, true, true)
}
pub fn hpexpire(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    hexpire_generic(cx, args, false, true)
}
pub fn hexpireat(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    hexpire_generic(cx, args, true, false)
}
pub fn hpexpireat(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    hexpire_generic(cx, args, false, false)
}

/// HTTL / HPTTL / HEXPIRETIME / HPEXPIRETIME key FIELDS numfields field…
fn httl_generic(cx: &mut Cx, args: &[Bytes], ms: bool, relative: bool) -> CmdResult {
    let key = &args[1];
    let fields = fixed_fields(args).map_err(|e| if e == NUMFIELDS { SYNTAX } else { e })?;
    read_hash(cx, key)?;
    let base = if relative { cx.now } else { 0 };
    let ttl = |f: &Bytes| match visible(cx, key, f) {
        None => NO_FIELD,
        Some((_, 0)) => NO_TTL,
        Some((_, at)) => {
            let left = (at - base).max(0);
            if ms { left } else { (left + 500) / 1000 }
        }
    };
    Ok(Reply::Array(fields.iter().map(|f| Reply::Int(ttl(f))).collect()))
}

pub fn httl(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    httl_generic(cx, args, false, true)
}
pub fn hpttl(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    httl_generic(cx, args, true, true)
}
pub fn hexpiretime(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    httl_generic(cx, args, false, false)
}
pub fn hpexpiretime(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    httl_generic(cx, args, true, false)
}

/// HPERSIST key FIELDS numfields field…
pub fn hpersist(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    let fields = fixed_fields(args)?;
    write_hash(cx, key)?;
    let mut out = Vec::with_capacity(fields.len());
    let mut persisted = Vec::new();
    let mut missing = false;
    for f in fields {
        let r = persist_field(cx, key, f);
        match r {
            UPDATED => persisted.push(f.clone()),
            NO_FIELD => missing = true,
            _ => {}
        }
        out.push(Reply::Int(r));
    }
    if !persisted.is_empty() {
        cx.touch(key);
        cx.changes(persisted.len());
        cx.notify(notify::HASH, "hpersist", key);
        if missing {
            let n = int_bytes(persisted.len() as i64);
            propagate_fields(cx, vec![b("HPERSIST"), key.clone(), b("FIELDS"), n], persisted);
        }
    }
    Ok(Reply::Array(out))
}

/// HGETDEL key FIELDS numfields field…
pub fn hgetdel(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    let fields = fixed_fields(args)?;
    write_hash(cx, key)?;
    let mut out = Vec::with_capacity(fields.len());
    delete_fields(cx, key, fields, |cx, f| out.push(field_reply(cx, key, f)));
    Ok(Reply::Array(out))
}

#[derive(Clone, Copy, PartialEq)]
enum Ttl {
    None,
    /// EX / PX / EXAT / PXAT: absolute ms.
    At(i64),
    Persist,
    Keep,
}

#[derive(Default)]
struct ExOpts {
    nx: bool,
    xx: bool,
    fnx: bool,
    fxx: bool,
    keep: bool,
    persist: bool,
    /// The expiry option as given last: its name and argument.
    unit: Option<(&'static str, Bytes)>,
}

/// The options of HGETEX and (`set`) HSETEX, as `parseExtendedCommandArgumentsOrReply` takes them:
/// one may be repeated, the last expiry counts, and options that exclude each other are a syntax
/// error.
fn parse_ex_opts(args: &[Bytes], set: bool) -> Result<ExOpts, Error> {
    let mut o = ExOpts::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(unit) = ["ex", "px", "exat", "pxat"].into_iter().find(|u| eq(a, u)) {
            let v = args.get(i + 1).ok_or(SYNTAX)?;
            if o.keep || o.persist || o.unit.as_ref().is_some_and(|(u, _)| *u != unit) {
                return Err(SYNTAX);
            }
            o.unit = Some((unit, v.clone()));
            i += 2;
            continue;
        }
        if set && eq(a, "nx") && !o.xx {
            o.nx = true;
        } else if set && eq(a, "xx") && !o.nx {
            o.xx = true;
        } else if set && eq(a, "fnx") && !o.fxx {
            o.fnx = true;
        } else if set && eq(a, "fxx") && !o.fnx {
            o.fxx = true;
        } else if set && eq(a, "keepttl") && o.unit.is_none() {
            o.keep = true;
        } else if !set && eq(a, "persist") && o.unit.is_none() {
            o.persist = true;
        } else {
            return Err(SYNTAX);
        }
        i += 1;
    }
    Ok(o)
}

impl ExOpts {
    /// The expiry asked for, as an absolute time.
    fn ttl(&self, cx: &Cx) -> Result<Ttl, Error> {
        Ok(match &self.unit {
            Some((u, v)) => {
                let base = if u.ends_with("at") { 0 } else { cx.now };
                Ttl::At(expire_time(cx, v, u.starts_with('e'), base)?)
            }
            None if self.keep => Ttl::Keep,
            None if self.persist => Ttl::Persist,
            None => Ttl::None,
        })
    }
}

/// HGETEX key [EX s | PX ms | EXAT ts | PXAT ms | PERSIST] FIELDS numfields field…
pub fn hgetex(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    let fields_at = find_fields(args, 2)?;
    let opts = parse_ex_opts(&args[2..fields_at], false)?;
    let fields = counted_fields(args, fields_at + 1, 1)?;
    read_hash(cx, key)?;
    let ttl = opts.ttl(cx)?;
    let mut out = Vec::with_capacity(fields.len());
    let (mut updated, mut deleted) = (Vec::new(), Vec::new());
    for f in fields {
        out.push(field_reply(cx, key, f));
        let r = match ttl {
            Ttl::At(at) => expire_field(cx, key, f, at, Cond::default()),
            Ttl::Persist => persist_field(cx, key, f),
            _ => continue,
        };
        match r {
            UPDATED => updated.push(f.clone()),
            DELETED => deleted.push(f.clone()),
            _ => {}
        }
    }
    let n = updated.len() + deleted.len();
    if n == 0 {
        return Ok(Reply::Array(out));
    }
    cx.touch(key);
    cx.changes(n);
    let count = int_bytes(updated.len() as i64);
    if !deleted.is_empty() {
        cx.eng.stats.expired_fields += deleted.len() as u64;
        cx.notify(notify::HASH, "hexpired", key);
        drop_if_empty(cx, key);
        propagate_fields(cx, vec![b("HDEL"), key.clone()], deleted);
    } else if let Ttl::At(at) = ttl {
        cx.notify(notify::HASH, "hexpire", key);
        propagate_fields(cx, vec![b("HPEXPIREAT"), key.clone(), int_bytes(at), b("FIELDS"), count], updated);
    } else {
        cx.notify(notify::HASH, "hpersist", key);
        propagate_fields(cx, vec![b("HPERSIST"), key.clone(), b("FIELDS"), count], updated);
    }
    Ok(Reply::Array(out))
}

/// HSETEX key [NX | XX] [FNX | FXX] [EX s | PX ms | EXAT ts | PXAT ms | KEEPTTL] FIELDS numfields
/// field value…
pub fn hsetex(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let key = &args[1];
    let fields_at = find_fields(args, 2)?;
    let opts = parse_ex_opts(&args[2..fields_at], true)?;
    let pairs = counted_fields(args, fields_at + 1, 2)?;
    let found = write_hash(cx, key)?;
    if (opts.nx && found) || (opts.xx && !found) {
        return Ok(Reply::Int(0));
    }
    let ttl = opts.ttl(cx)?;
    let field = |i: usize| &pairs[2 * i];
    let n = pairs.len() / 2;
    if (opts.fnx || opts.fxx) && (0..n).any(|i| visible(cx, key, field(i)).is_some() != opts.fxx) {
        return Ok(Reply::Int(0));
    }
    if !found {
        create_hash(cx, key);
    }
    match ttl {
        Ttl::At(at) if already_expired(cx, at) => {
            // Set and expired at once: the fields go.
            let gone: Vec<Bytes> = (0..n).filter(|&i| with_hash(cx, key, |h| h.remove(field(i))) == Some(true)).map(|i| field(i).clone()).collect();
            cx.eng.stats.expired_fields += n as u64;
            if gone.is_empty() {
                cx.no_propagate();
            } else {
                cx.touch(key);
                cx.changes(gone.len());
                propagate_fields(cx, vec![b("HDEL"), key.clone()], gone);
            }
            for event in ["hset", "hexpire", "hexpired"] {
                cx.notify(notify::HASH, event, key);
            }
            drop_if_empty(cx, key);
        }
        _ => {
            let (at, keep) = match ttl {
                Ttl::At(at) => (at, false),
                ttl => (0, ttl == Ttl::Keep),
            };
            let mut gone = Vec::new();
            for kv in pairs.chunks(2) {
                if set_field(cx, key, &kv[0], &kv[1], at, keep).1 {
                    gone.push(kv[0].clone());
                }
            }
            if keep {
                // A replica can't tell that these fields had expired, and would keep their TTL.
                let db = cx.client.db;
                propagate_deletion(cx.eng, db, key, &gone);
            }
            cx.touch(key);
            cx.changes(n);
            overwrote_expired(cx, key, gone.len());
            cx.notify(notify::HASH, "hset", key);
            if at != 0 {
                cx.notify(notify::HASH, "hexpire", key);
            }
            // Unconditional, with an absolute time.
            let mut prop = vec![b("HSETEX"), key.clone()];
            if at != 0 {
                prop.extend([b("PXAT"), int_bytes(at)]);
            } else if keep {
                prop.push(b("KEEPTTL"));
            }
            prop.extend([b("FIELDS"), int_bytes(n as i64)]);
            propagate_fields(cx, prop, pairs.to_vec());
        }
    }
    Ok(Reply::Int(1))
}

#[cfg(test)]
mod tests {
    use crate::{Client, Engine, Reply};
    use bytes::Bytes;

    fn run(e: &mut Engine, c: &mut Client, line: &str) -> Reply {
        let args: Vec<Bytes> = line.split_whitespace().map(|s| Bytes::copy_from_slice(s.as_bytes())).collect();
        e.call(c, &args).unwrap_reply()
    }

    fn bulk(s: &str) -> Reply {
        Reply::bulk(s)
    }

    #[test]
    fn basics_and_encodings() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        assert_eq!(run(&mut e, &mut c, "HSET h a 1 b 2"), Reply::Int(2));
        assert_eq!(run(&mut e, &mut c, "HSET h a 3"), Reply::Int(0));
        assert_eq!(run(&mut e, &mut c, "HGET h a"), bulk("3"));
        assert_eq!(run(&mut e, &mut c, "HLEN h"), Reply::Int(2));
        assert_eq!(run(&mut e, &mut c, "OBJECT ENCODING h"), bulk("listpack"));
        assert_eq!(run(&mut e, &mut c, "HINCRBY h a 5"), Reply::Int(8));
        assert_eq!(run(&mut e, &mut c, "HINCRBYFLOAT h a 0.5"), bulk("8.5"));
        assert_eq!(run(&mut e, &mut c, "HDEL h a b c"), Reply::Int(2));
        assert_eq!(run(&mut e, &mut c, "EXISTS h"), Reply::Int(0));
        assert_eq!(run(&mut e, &mut c, "HSET h x 1234567890123456789012345678901234567890123456789012345678901234567890"), Reply::Int(1));
        assert_eq!(run(&mut e, &mut c, "OBJECT ENCODING h"), bulk("hashtable"));
        assert!(matches!(run(&mut e, &mut c, "HSET h a"), Reply::Error(_)));
        run(&mut e, &mut c, "SET s v");
        assert!(matches!(run(&mut e, &mut c, "HGET s a"), Reply::Error(m) if m.starts_with("WRONGTYPE")));
    }

    #[test]
    fn field_ttls_expire_and_register() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        run(&mut e, &mut c, "HSET h a 1 b 2");
        assert_eq!(run(&mut e, &mut c, "HPEXPIRE h 100000 FIELDS 1 a"), Reply::Array(vec![Reply::Int(1)]));
        assert_eq!(run(&mut e, &mut c, "OBJECT ENCODING h"), bulk("listpackex"));
        assert_eq!(e.dbs[0].subexpires.len(), 1);
        // Expire it "in the past" by rewriting the field's expiry directly.
        assert_eq!(run(&mut e, &mut c, "HPEXPIREAT h 1 FIELDS 1 b"), Reply::Array(vec![Reply::Int(2)]));
        assert_eq!(run(&mut e, &mut c, "HKEYS h"), Reply::Array(vec![bulk("a")]));
        let effects = e.take_effects();
        assert!(effects.iter().any(|x| x.args[0].as_ref() == b"HDEL"));
        assert!(effects.iter().any(|x| x.args[0].as_ref() == b"HPEXPIREAT"));
        // Active expiry deletes due fields of registered hashes.
        if let Some(crate::Value::Hash(h)) = e.dbs[0].keys.get_mut(&b"h"[..]).and_then(|e| e.into_aggregate_mut()) {
            h.set_expire(b"a", 1);
            h.set_subexpiry(1);
        }
        e.dbs[0].sync_subexpiry(b"h");
        e.active_expire(1_000_000);
        assert_eq!(run(&mut e, &mut c, "EXISTS h"), Reply::Int(0));
        assert_eq!(e.dbs[0].subexpires.len(), 0);
        let effects = e.take_effects();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].args, vec![Bytes::from("HDEL"), Bytes::from("h"), Bytes::from("a")]);
    }

    #[test]
    fn hincrbyfloat_propagates_hsetex() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        run(&mut e, &mut c, "HINCRBYFLOAT h f 1.5");
        let eff = e.take_effects();
        let args: Vec<&[u8]> = eff[0].args.iter().map(|a| a.as_ref()).collect();
        assert_eq!(args, vec![&b"HSETEX"[..], b"h", b"KEEPTTL", b"FIELDS", b"1", b"f", b"1.5"]);
        run(&mut e, &mut c, "HEXPIRE h 100 FIELDS 1 f");
        let eff = e.take_effects();
        assert_eq!(eff[0].args[0].as_ref(), b"HPEXPIREAT");
    }

    fn effects(e: &mut Engine) -> Vec<String> {
        e.take_effects()
            .iter()
            .map(|x| x.args.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" "))
            .collect()
    }

    #[test]
    fn propagation_rewrites_and_replay() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        run(&mut e, &mut c, "HSET h a 1 b 2 c 3");
        effects(&mut e);
        // Only updated fields, relative time made absolute; a deleted field goes as HDEL first.
        run(&mut e, &mut c, "HPEXPIREAT h 9999999999999 FIELDS 1 c");
        run(&mut e, &mut c, "HEXPIRE h 100 NX FIELDS 3 a c nofield");
        let eff = effects(&mut e);
        assert_eq!(eff[0], "HPEXPIREAT h 9999999999999 FIELDS 1 c");
        assert!(eff[1].starts_with("HPEXPIREAT h ") && eff[1].ends_with(" NX FIELDS 1 a"), "{eff:?}");
        run(&mut e, &mut c, "HEXPIRE h 100 GT FIELDS 1 b");
        assert!(effects(&mut e).is_empty());
        run(&mut e, &mut c, "HSETEX h EX 100 FIELDS 1 d 4");
        let eff = effects(&mut e);
        assert!(eff[0].starts_with("HSETEX h PXAT ") && eff[0].ends_with(" FIELDS 1 d 4"), "{eff:?}");
        run(&mut e, &mut c, "HGETDEL h FIELDS 2 d nofield");
        assert_eq!(effects(&mut e), vec!["HDEL h d nofield"]);
        run(&mut e, &mut c, "HPEXPIREAT h 1 FIELDS 1 b");
        assert_eq!(effects(&mut e), vec!["HDEL h b"]);
        run(&mut e, &mut c, "HGETEX h PERSIST FIELDS 1 a");
        assert_eq!(effects(&mut e), vec!["HPERSIST h FIELDS 1 a"]);
        // Reads don't propagate.
        run(&mut e, &mut c, "HGETALL h");
        run(&mut e, &mut c, "HRANDFIELD h 2");
        assert!(effects(&mut e).is_empty());

        // A replica applying a past expiry keeps the field until the primary's HDEL arrives.
        let mut r = Engine::standalone();
        r.replica = true;
        let mk = |s: &str| crate::engine::Effect { db: 0, args: s.split(' ').map(|a| Bytes::copy_from_slice(a.as_bytes())).collect() };
        r.apply(&mk("HSET k a 1 b 2"));
        r.apply(&mk("HPEXPIREAT k 1 FIELDS 1 a"));
        let mut rc = Client::new(2);
        assert_eq!(run(&mut r, &mut rc, "HLEN k"), Reply::Int(2));
        assert_eq!(run(&mut r, &mut rc, "HGET k a"), Reply::Nil);
        assert_eq!(run(&mut r, &mut rc, "HLEN k"), Reply::Int(2));
        r.apply(&mk("HDEL k a"));
        assert_eq!(run(&mut r, &mut rc, "HLEN k"), Reply::Int(1));
    }

    /// `h` with fields `a`..: `expired` of them (from the first) expired in the past, unregistered
    /// (so nothing but the commands themselves deletes them).
    fn with_expired(e: &mut Engine, c: &mut Client, fields: &[&str], expired: usize) {
        run(e, c, "DEL h");
        let mut line = String::from("HSET h");
        for f in fields {
            line.push_str(&format!(" {f} v{f}"));
        }
        run(e, c, &line);
        if let Some(crate::Value::Hash(h)) = e.dbs[0].keys.get_mut(&b"h"[..]).and_then(|e| e.into_aggregate_mut()) {
            for f in &fields[..expired] {
                h.set_expire(f.as_bytes(), 1);
            }
        }
        e.take_effects();
    }

    #[test]
    fn lazy_expiry_propagates_hdels_in_the_commands_unit() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        // Hidden but kept: HGETALL, HLEN.
        with_expired(&mut e, &mut c, &["a", "b", "c"], 1);
        assert_eq!(run(&mut e, &mut c, "HGETALL h"), Reply::Map(vec![(bulk("b"), bulk("vb")), (bulk("c"), bulk("vc"))]));
        assert_eq!(run(&mut e, &mut c, "HLEN h"), Reply::Int(3));
        assert!(effects(&mut e).is_empty());
        // One deleted field: a lone HDEL.
        assert_eq!(run(&mut e, &mut c, "HGET h a"), Reply::Nil);
        assert_eq!(effects(&mut e), vec!["HDEL h a"]);
        assert_eq!(run(&mut e, &mut c, "HLEN h"), Reply::Int(2));
        // Several: one transaction, with the command's own effect last.
        with_expired(&mut e, &mut c, &["a", "b", "c"], 2);
        run(&mut e, &mut c, "HMGET h a b c");
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h a", "HDEL h b", "EXEC"]);
        with_expired(&mut e, &mut c, &["a", "b", "c"], 1);
        assert_eq!(run(&mut e, &mut c, "HSETNX h a z"), Reply::Int(1));
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h a", "HSETNX h a z", "EXEC"]);
        with_expired(&mut e, &mut c, &["a", "b", "c"], 1);
        run(&mut e, &mut c, "HINCRBYFLOAT h a 1.5");
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h a", "HSETEX h KEEPTTL FIELDS 1 a 1.5", "EXEC"]);
        with_expired(&mut e, &mut c, &["a", "b", "c"], 1);
        run(&mut e, &mut c, "HGETDEL h FIELDS 3 a b zz");
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h a", "HDEL h a b zz", "EXEC"]);
        with_expired(&mut e, &mut c, &["a", "b", "c"], 2);
        run(&mut e, &mut c, "HRANDFIELD h");
        // In expiry order (`b` got the same TTL later, so it sorts first).
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h b", "HDEL h a", "EXEC"]);
        // HSET overwrites an expired field without expiring it (and counts it as existing).
        with_expired(&mut e, &mut c, &["a", "b"], 1);
        assert_eq!(run(&mut e, &mut c, "HSET h a z"), Reply::Int(0));
        assert_eq!(effects(&mut e), vec!["HSET h a z"]);
        assert_eq!(run(&mut e, &mut c, "HGET h a"), bulk("z"));
        // The last field: its HDEL deletes the key on the replica too, no DEL.
        with_expired(&mut e, &mut c, &["a"], 1);
        assert_eq!(run(&mut e, &mut c, "HGET h a"), Reply::Nil);
        assert_eq!(run(&mut e, &mut c, "EXISTS h"), Reply::Int(0));
        assert_eq!(effects(&mut e), vec!["HDEL h a"]);
        // Transactions and scripts: the unit is the whole EXEC / script.
        with_expired(&mut e, &mut c, &["a", "b", "c"], 1);
        run(&mut e, &mut c, "MULTI");
        run(&mut e, &mut c, "HGET h a");
        run(&mut e, &mut c, "HSET h d 1");
        run(&mut e, &mut c, "EXEC");
        assert_eq!(effects(&mut e), vec!["MULTI", "HDEL h a", "HSET h d 1", "EXEC"]);
    }

    #[test]
    fn replicas_hide_expired_fields_without_deleting() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        with_expired(&mut e, &mut c, &["a", "b"], 1);
        with_expired(&mut e, &mut c, &["a"], 1);
        e.replica = true;
        assert_eq!(run(&mut e, &mut c, "HGET h a"), Reply::Nil);
        assert_eq!(run(&mut e, &mut c, "HEXISTS h a"), Reply::Int(0));
        assert_eq!(run(&mut e, &mut c, "HGETALL h"), Reply::Map(vec![]));
        assert_eq!(run(&mut e, &mut c, "HLEN h"), Reply::Int(1));
        // No expiry on a replica: HRANDFIELD picks among every field.
        assert_eq!(run(&mut e, &mut c, "HRANDFIELD h"), bulk("a"));
        assert_eq!(run(&mut e, &mut c, "HRANDFIELD h -2"), Reply::Array(vec![bulk("a"), bulk("a")]));
        assert_eq!(run(&mut e, &mut c, "EXISTS h"), Reply::Int(1));
        assert!(effects(&mut e).is_empty());
        assert_eq!(e.stats.expired_subkeys, 0);
        // Promoted: the next access deletes it.
        e.replica = false;
        assert_eq!(run(&mut e, &mut c, "HGET h a"), Reply::Nil);
        assert_eq!(run(&mut e, &mut c, "EXISTS h"), Reply::Int(0));
        assert_eq!(e.stats.expired_subkeys, 1);
    }

    #[test]
    fn memory_is_tracked() {
        let mut e = Engine::standalone();
        let mut c = Client::new(1);
        let base = e.used_memory();
        for i in 0..300 {
            run(&mut e, &mut c, &format!("HSET h field:{i} value-{i}-xxxxxxxxxxxxxxxxxxxxxxxx"));
        }
        run(&mut e, &mut c, "HEXPIRE h 1000 FIELDS 2 field:1 field:2");
        assert!(e.used_memory() > base + 300 * 40);
        run(&mut e, &mut c, "DEL h");
        // Only the (empty) hash tables remain.
        assert_eq!(e.dbs[0].mem, 0);
    }
}

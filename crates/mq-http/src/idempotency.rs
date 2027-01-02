//! `Idempotency-Key`: the first response to a key is stored (memory + metadata store) and
//! replayed for the key's lifetime, so retried publishes don't duplicate messages. One that says of some messages that they weren't
//! confirmed is stored too, and the request runs again for those.

use crate::HttpApi;
use crate::error::ApiError;
use crate::publish::{all_confirmed, better};
use axum::http::{HeaderMap, StatusCode};
use mq_core::meta::MetaStore;
use parking_lot::Mutex;
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tracing::debug;

pub const HEADER: &str = "idempotency-key";

#[derive(Clone)]
enum Entry {
    /// `at`: the version of the record in the metadata store as it began.
    InFlight { fingerprint: String, at: Option<i64> },
    Done(Stored),
}

#[derive(Clone, Debug)]
pub struct Stored {
    pub status: StatusCode,
    pub body: Value,
    fingerprint: String,
    expires_ms: u64,
}

pub enum Begin {
    /// Run the request, then call [`IdemStore::finish`] (or [`IdemStore::abort`]). With what it was answered before, if not all of its
    /// messages were confirmed then.
    Run(Option<Value>),
    Replay(Stored),
}

/// Until when answers are good, and their keys, in the order they came.
type Answered = VecDeque<(u64, String)>;

pub struct IdemStore {
    meta: Arc<dyn MetaStore>,
    ttl_ms: u64,
    max: usize,
    mem: Mutex<(HashMap<String, Entry>, Answered)>,
}

/// A key in flight that is given back unless it's kept: whoever asked may go while the metadata store is asked.
struct Claimed<'a> {
    store: &'a IdemStore,
    key: &'a str,
    kept: bool,
}

impl Claimed<'_> {
    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.store.abort(self.key);
        }
    }
}

/// Storage key: the caller, the endpoint and their key, hashed.
pub fn scoped_key(identity: &str, method: &str, path: &str, key: &str) -> String {
    hex::encode(Sha256::digest(format!("{identity}\n{method} {path}\n{key}").as_bytes()))
}

pub fn fingerprint(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// The request's `Idempotency-Key`, validated.
pub fn header_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(v) = headers.get(HEADER) else { return Ok(None) };
    let s = v.to_str().map_err(|_| ApiError::bad_request("Idempotency-Key must be ASCII"))?.trim();
    if s.is_empty() || s.len() > 255 {
        return Err(ApiError::bad_request("Idempotency-Key must be 1-255 characters"));
    }
    Ok(Some(s.to_string()))
}

impl IdemStore {
    pub fn new(meta: Arc<dyn MetaStore>, ttl_ms: u64, max: usize) -> Self {
        IdemStore { meta, ttl_ms, max: max.max(1), mem: Mutex::new((HashMap::new(), VecDeque::new())) }
    }

    /// Whether the request under `key` runs, or was answered already. What another broker has answered since counts, so an answer that isn't
    /// whole is only good from the metadata store.
    pub async fn begin(&self, key: &str, fingerprint: &str) -> Result<Begin, ApiError> {
        let now = mq_core::now_ms();
        let reused = || ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "idempotency_key_reused", "this Idempotency-Key was used with a different request body");
        let (claimed, mut had) = {
            let mut g = self.mem.lock();
            let had = match g.0.get(key) {
                Some(Entry::Done(s)) if s.expires_ms > now => {
                    if s.fingerprint != fingerprint {
                        return Err(reused());
                    }
                    if all_confirmed(&s.body) {
                        return Ok(Begin::Replay(s.clone()));
                    }
                    Some(s.body.clone())
                }
                Some(Entry::InFlight { fingerprint: f, .. }) => {
                    return Err(match f == fingerprint {
                        true => ApiError::conflict("idempotency_in_progress", "a request with this Idempotency-Key is still in progress"),
                        false => reused(),
                    });
                }
                _ => None,
            };
            g.0.insert(key.to_string(), Entry::InFlight { fingerprint: fingerprint.to_string(), at: None });
            (Claimed { store: self, key, kept: false }, had)
        };
        let row = self.meta.get_versioned(crate::kind::IDEMPOTENCY, key).await.map_err(|e| {
            debug!(error = %e, "an idempotency record can't be read");
            ApiError::unavailable("it can't be told just now whether this Idempotency-Key was used before: try again in a moment")
        })?;
        if let Some((v, version)) = row {
            if let Some(s) = decode(&v).filter(|s| s.expires_ms > now) {
                if s.fingerprint != fingerprint {
                    return Err(reused());
                }
                let body = better(s.body.clone(), had.take());
                if all_confirmed(&body) {
                    let s = Stored { body, ..s };
                    self.done(key, s.clone());
                    return Ok(Begin::Replay(s));
                }
                had = Some(body);
            }
            if let Some(Entry::InFlight { at, .. }) = self.mem.lock().0.get_mut(key) {
                *at = Some(version);
            }
        }
        claimed.keep();
        Ok(Begin::Run(had))
    }

    pub async fn finish(&self, key: &str, status: StatusCode, body: &Value) {
        let (fingerprint, mut at) = match self.mem.lock().0.get(key) {
            Some(Entry::InFlight { fingerprint, at }) => (fingerprint.clone(), *at),
            _ => return,
        };
        // Server errors aren't replayed: the client should retry for real.
        if status.is_server_error() {
            self.abort(key);
            return;
        }
        let mut s = Stored { status, body: body.clone(), fingerprint, expires_ms: mq_core::now_ms() + self.ttl_ms };
        // Another broker may have answered the same request meanwhile: what was confirmed there stays so.
        for _ in 0..5 {
            let written = async {
                if self.meta.cas(crate::kind::IDEMPOTENCY, key, at, &encode(&s)).await?.is_some() {
                    return anyhow::Ok(true);
                }
                let row = self.meta.get_versioned(crate::kind::IDEMPOTENCY, key).await?;
                at = row.as_ref().map(|(_, version)| *version);
                let other = row.and_then(|(v, _)| decode(&v)).filter(|o| o.fingerprint == s.fingerprint && o.expires_ms > mq_core::now_ms());
                s.body = better(s.body.take(), other.map(|o| o.body));
                Ok(false)
            };
            match written.await {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => {
                    debug!(error = %e, "idempotency record not persisted");
                    break;
                }
            }
        }
        self.done(key, s);
    }

    fn done(&self, key: &str, s: Stored) {
        let mut g = self.mem.lock();
        let (map, order) = &mut *g;
        order.push_back((s.expires_ms, key.to_string()));
        map.insert(key.to_string(), Entry::Done(s));
        while order.len() > self.max {
            let Some((until, old)) = order.pop_front() else { break };
            if matches!(map.get(&old), Some(Entry::Done(s)) if s.expires_ms == until) {
                map.remove(&old);
            }
        }
    }

    pub fn abort(&self, key: &str) {
        let mut g = self.mem.lock();
        if matches!(g.0.get(key), Some(Entry::InFlight { .. })) {
            g.0.remove(key);
        }
    }

    /// Drop expired records, and the oldest ones beyond the cap.
    pub async fn cleanup(&self) -> anyhow::Result<()> {
        let now = mq_core::now_ms();
        {
            let mut g = self.mem.lock();
            g.0.retain(|_, e| !matches!(e, Entry::Done(s) if s.expires_ms <= now));
            let (map, order) = &mut *g;
            order.retain(|(until, k)| matches!(map.get(k), Some(Entry::Done(s)) if s.expires_ms == *until));
        }
        let mut rows: Vec<(String, u64)> =
            self.meta.list(crate::kind::IDEMPOTENCY).await?.into_iter().map(|(k, v)| (k, v["expires_ms"].as_u64().unwrap_or(0))).collect();
        rows.sort_by_key(|(_, e)| *e);
        let excess = rows.len().saturating_sub(self.max);
        for (i, (k, exp)) in rows.iter().enumerate() {
            if *exp <= now || i < excess {
                self.meta.delete(crate::kind::IDEMPOTENCY, k).await?;
            }
        }
        Ok(())
    }
}

fn encode(s: &Stored) -> Value {
    json!({"status": s.status.as_u16(), "body": s.body, "fingerprint": s.fingerprint, "expires_ms": s.expires_ms})
}

fn decode(v: &Value) -> Option<Stored> {
    Some(Stored {
        status: StatusCode::from_u16(v["status"].as_u64()? as u16).ok()?,
        body: v["body"].clone(),
        fingerprint: v["fingerprint"].as_str()?.into(),
        expires_ms: v["expires_ms"].as_u64()?,
    })
}

pub async fn cleanup_loop(api: Weak<HttpApi>) {
    let Some(mut stop) = api.upgrade().map(|a| a.stop_rx()) else { return };
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(600)) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        let Some(a) = api.upgrade() else { return };
        if let Err(e) = a.idem.cleanup().await {
            debug!(error = %e, "idempotency cleanup failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_and_mismatch() {
        let meta = mq_core::meta::MemMeta::new();
        let s = IdemStore::new(meta.clone(), 60_000, 2);
        assert!(matches!(s.begin("k", "f1").await.unwrap(), Begin::Run(None)));
        assert_eq!(s.begin("k", "f1").await.err().unwrap().code, "idempotency_in_progress");
        s.finish("k", StatusCode::OK, &json!({"confirmed": true})).await;
        match s.begin("k", "f1").await.unwrap() {
            Begin::Replay(r) => assert_eq!(r.body, json!({"confirmed": true})),
            Begin::Run(_) => panic!("expected replay"),
        }
        assert_eq!(s.begin("k", "f2").await.err().unwrap().status, StatusCode::UNPROCESSABLE_ENTITY);
        // A fresh store (another broker) replays from the metadata store.
        let s2 = IdemStore::new(meta.clone(), 60_000, 2);
        assert!(matches!(s2.begin("k", "f1").await.unwrap(), Begin::Replay(_)));
        // What wasn't confirmed runs again, on any broker, and by one request at a time.
        let partly = json!({"results": [{"confirmed": true}, {"confirmed": false}]});
        s.begin("p", "f").await.unwrap();
        s.finish("p", StatusCode::OK, &partly).await;
        for s in [&s, &s2] {
            assert!(matches!(s.begin("p", "f").await.unwrap(), Begin::Run(Some(had)) if had == partly));
            assert_eq!(s.begin("p", "f").await.err().unwrap().code, "idempotency_in_progress");
        }
        // What one broker got confirmed stays so, whoever is done last, and the other goes by it.
        let rest = json!({"results": [{"confirmed": false}, {"confirmed": true}]});
        s2.finish("p", StatusCode::OK, &rest).await;
        s.finish("p", StatusCode::OK, &partly).await;
        let whole = json!({"results": [{"confirmed": true}, {"confirmed": true}]});
        for s in [&s, &s2, &IdemStore::new(meta.clone(), 60_000, 2)] {
            assert!(matches!(s.begin("p", "f").await.unwrap(), Begin::Replay(r) if r.body == whole));
        }
        // Server errors aren't stored.
        assert!(matches!(s.begin("e", "f").await.unwrap(), Begin::Run(None)));
        s.finish("e", StatusCode::INTERNAL_SERVER_ERROR, &json!({})).await;
        assert!(matches!(s.begin("e", "f").await.unwrap(), Begin::Run(None)));
        // The cap applies to stored records.
        for k in ["a", "b", "c"] {
            s.begin(k, "f").await.unwrap();
            s.finish(k, StatusCode::OK, &json!({"confirmed": true})).await;
        }
        s.cleanup().await.unwrap();
        assert!(meta.list(crate::kind::IDEMPOTENCY).await.unwrap().len() <= 2);
    }
}

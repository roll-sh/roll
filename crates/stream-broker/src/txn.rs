//! Transaction coordinator: transactional ids → producer id/epoch, the partitions and groups in
//! the open transaction, and the two-phase end (persist `Prepare*`, write markers, persist
//! `Complete*`) so a crash between the phases is finished on restart. Offsets committed in a
//! transaction wait in the catalog (`txn_offsets`) and become the groups' in the write that
//! completes it.

use crate::broker::Broker;
use crate::ids::now_ms;
use crate::store::{OffsetRow, TxnRow, is_fenced};
use kafka_protocol::ResponseError;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;
use tracing::{debug, info, warn};

/// Whether a transaction's records may still wait for its end.
pub(crate) fn is_open(state: &str) -> bool {
    [ONGOING, PREPARE_COMMIT, PREPARE_ABORT].contains(&state)
}

pub const EMPTY: &str = "Empty";
pub const ONGOING: &str = "Ongoing";
pub const PREPARE_COMMIT: &str = "PrepareCommit";
pub const PREPARE_ABORT: &str = "PrepareAbort";
pub const COMPLETE_COMMIT: &str = "CompleteCommit";
pub const COMPLETE_ABORT: &str = "CompleteAbort";

type Key = (String, String);
type Entry = Arc<tokio::sync::Mutex<TxnRow>>;

/// Each transaction is here as it is stored: whatever changes its state, its producer or its epoch makes a copy, stores that, and only
/// then is it so ([`Txns::become_`]). `Prepare*` above all is a decision that whoever has the stream next carries out.
#[derive(Default)]
pub struct Txns {
    map: Mutex<HashMap<Key, Entry>>,
    /// `(stream, producer id) → transactional id`, to check transactional produce requests.
    by_pid: Mutex<HashMap<(String, i64), String>>,
}

pub struct InitResult {
    pub error: i16,
    pub producer_id: i64,
    pub epoch: i16,
}

/// What a client hears when a transaction can't be stored: to find its coordinator and try again.
fn unsaved(e: &anyhow::Error) -> ResponseError {
    if is_fenced(e) {
        return ResponseError::NotCoordinator;
    }
    warn!(error = %e, "storing a transaction");
    ResponseError::CoordinatorNotAvailable
}

/// There's no such transaction, or a takeover hasn't loaded it yet.
fn unknown(b: &Broker, stream: &str) -> ResponseError {
    match b.fleet.is_none() || b.stream_cached(stream).is_some_and(|s| s.tenure.generation().is_some()) {
        true => ResponseError::InvalidProducerIdMapping,
        false => ResponseError::NotCoordinator,
    }
}

/// `t` as it is aborted for its producer, whose epoch is over: nothing of it counts from here on. (The same id: its markers are that one's.)
fn aborted(t: &TxnRow) -> TxnRow {
    TxnRow { state: PREPARE_ABORT.into(), epoch: t.epoch.saturating_add(1), updated_at: now_ms(), ..t.clone() }
}

impl Txns {
    /// Whether `e` is still the one there is of `t`. Whoever waited for its lock asks: the stream may
    /// have moved meanwhile, and be here again with what its last owner stored.
    fn is_current(&self, e: &Entry, t: &TxnRow) -> bool {
        self.map.lock().unwrap().get(&(t.stream_id.clone(), t.txn_id.clone())).is_some_and(|now| Arc::ptr_eq(now, e))
    }

    fn entry(&self, stream: &str, txn_id: &str) -> Option<Entry> {
        self.map.lock().unwrap().get(&(stream.to_string(), txn_id.to_string())).cloned()
    }

    pub fn drop_stream(&self, stream: &str) {
        self.map.lock().unwrap().retain(|(s, _), _| s != stream);
        self.by_pid.lock().unwrap().retain(|(s, _), _| s != stream);
    }

    /// Load persisted transactions and finish any that were mid-commit/abort. On the fleet
    /// nothing is loaded at startup: each stream's are, by its owner ([`Txns::recover_stream`]).
    pub async fn recover(&self, b: &Broker) -> anyhow::Result<()> {
        if b.fleet.is_some() {
            return Ok(());
        }
        let unfinished = self.load(b, b.store.txns()?)?;
        self.finish(b, unfinished).await;
        Ok(())
    }

    /// Taking a stream over: load its transactions. Returns those the last owner left
    /// mid-commit/abort, for [`Txns::finish`] once the stream is served (their markers need its
    /// write-ahead log). Until then requests for them wait.
    pub fn recover_stream(&self, b: &Broker, stream: &str) -> anyhow::Result<Vec<(String, String)>> {
        self.drop_stream(stream);
        self.load(b, b.store.txns_of(stream)?)
    }

    fn load(&self, b: &Broker, rows: Vec<TxnRow>) -> anyhow::Result<Vec<Key>> {
        let mut unfinished = Vec::new();
        for mut row in rows {
            if row.offsets_missing && !row.groups.is_empty() {
                // Its offsets were in the memory of a server from before `txn_offsets`. Committed
                // without them, its input would be read again: it's aborted, as if it had run
                // out, and its producer starts it over. One that is half committed can't be.
                if row.state == ONGOING {
                    warn!(stream = %row.stream_id, txn = %row.txn_id, "aborting a transaction whose offsets an older server had in memory");
                    row = aborted(&row);
                    b.store.save_txn(&row, b.store.tenure(&row.stream_id))?;
                } else if row.state == PREPARE_COMMIT {
                    warn!(stream = %row.stream_id, txn = %row.txn_id, groups = ?row.groups, "completing a transaction an older server was committing: its offsets may be missing");
                }
            }
            let key = (row.stream_id.clone(), row.txn_id.clone());
            self.by_pid.lock().unwrap().insert((row.stream_id.clone(), row.producer_id), row.txn_id.clone());
            if row.state == PREPARE_COMMIT || row.state == PREPARE_ABORT {
                unfinished.push(key.clone());
            }
            self.map.lock().unwrap().insert(key, Arc::new(tokio::sync::Mutex::new(row)));
        }
        Ok(unfinished)
    }

    /// Write the markers of transactions left mid-commit/abort, and complete them. Its client may
    /// have done so since they were listed, and be in the next transaction already.
    pub async fn finish(&self, b: &Broker, unfinished: Vec<Key>) {
        for (stream, id) in unfinished {
            if let Some(e) = self.entry(&stream, &id) {
                let mut t = e.lock().await;
                if !self.is_current(&e, &t) || (t.state != PREPARE_COMMIT && t.state != PREPARE_ABORT) {
                    continue;
                }
                let commit = t.state == PREPARE_COMMIT;
                info!(%stream, txn = %id, commit, "finishing transaction interrupted by restart");
                if let Err(e) = self.complete(b, &e, &mut t, commit).await {
                    warn!(%stream, txn = %id, error = %e, "finishing transaction");
                }
            }
        }
    }

    /// InitProducerId. Without a transactional id this just allocates (or bumps) an idempotent
    /// producer id.
    pub async fn init(&self, b: &Broker, stream: &str, txn_id: Option<&str>, timeout_ms: i32, pid: i64, epoch: i16) -> InitResult {
        let err = |e: ResponseError| InitResult { error: e.code(), producer_id: -1, epoch: -1 };
        let Some(txn_id) = txn_id.filter(|t| !t.is_empty()) else {
            // KIP-360: an idempotent producer may ask to bump its epoch after a sequence error.
            if pid >= 0 && (0..i16::MAX - 1).contains(&epoch) {
                return InitResult { error: 0, producer_id: pid, epoch: epoch + 1 };
            }
            return match b.next_producer_id() {
                Ok(id) => InitResult { error: 0, producer_id: id, epoch: 0 },
                Err(e) => err(unsaved(&e)),
            };
        };
        if timeout_ms <= 0 || timeout_ms > b.config.txn.max_timeout_ms {
            return err(ResponseError::InvalidTransactionTimeout);
        }
        let key = (stream.to_string(), txn_id.to_string());
        let entry = {
            let known = self.map.lock().unwrap().get(&key).cloned();
            match known {
                Some(e) => e,
                None => {
                    // (Nobody waits for the others' transactions meanwhile.)
                    let id = match b.next_producer_id() {
                        Ok(id) => id,
                        Err(e) => return err(unsaved(&e)),
                    };
                    let row = TxnRow {
                        stream_id: stream.into(),
                        txn_id: txn_id.into(),
                        producer_id: id,
                        epoch: -1,
                        state: EMPTY.into(),
                        timeout_ms,
                        partitions: BTreeMap::new(),
                        groups: vec![],
                        started_at: 0,
                        updated_at: now_ms(),
                        offsets_missing: false,
                    };
                    self.map.lock().unwrap().entry(key).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(row))).clone()
                }
            }
        };
        let mut t = entry.lock().await;
        if !self.is_current(&entry, &t) {
            return err(ResponseError::NotCoordinator);
        }
        if pid >= 0 && (pid != t.producer_id || epoch != t.epoch) && t.epoch >= 0 {
            // KIP-360 retry with a stale identity.
            return err(ResponseError::ProducerFenced);
        }
        match t.state.as_str() {
            PREPARE_COMMIT | PREPARE_ABORT => {
                let commit = t.state == PREPARE_COMMIT;
                if let Err(e) = self.complete(b, &entry, &mut t, commit).await {
                    warn!(error = %e, "completing transaction");
                    return err(ResponseError::ConcurrentTransactions);
                }
            }
            ONGOING => {
                // A new instance fences the old one: abort its transaction with a bumped epoch.
                let next = aborted(&t);
                if let Err(e) = self.become_(b, &entry, &mut t, next) {
                    return err(e);
                }
                if let Err(e) = self.complete(b, &entry, &mut t, false).await {
                    warn!(error = %e, "aborting fenced transaction");
                    return err(ResponseError::ConcurrentTransactions);
                }
                // (The last epoch there is only ends a transaction. The producer gets another id then.)
                if t.epoch < i16::MAX {
                    // (Its end is stored, with this epoch.)
                    let next = TxnRow { state: EMPTY.into(), timeout_ms, ..t.clone() };
                    let _ = self.become_(b, &entry, &mut t, next);
                    return InitResult { error: 0, producer_id: t.producer_id, epoch: t.epoch };
                }
            }
            _ => {}
        }
        let mut next = t.clone();
        if t.epoch >= i16::MAX - 1 {
            next.producer_id = match b.next_producer_id() {
                Ok(id) => id,
                Err(e) => return err(unsaved(&e)),
            };
            next.epoch = 0;
        } else {
            next.epoch += 1;
        }
        next.state = EMPTY.into();
        next.timeout_ms = timeout_ms;
        next.partitions.clear();
        next.groups.clear();
        match self.become_(b, &entry, &mut t, next) {
            Ok(()) => InitResult { error: 0, producer_id: t.producer_id, epoch: t.epoch },
            Err(e) => err(e),
        }
    }

    /// The tenure under which the stream is served here and `e` is what it has of `t`: first the one,
    /// then the other, so what's stored under it can't be from before. (`None` on one node.)
    fn ours(&self, b: &Broker, e: &Entry, t: &TxnRow) -> Result<Option<i64>, ResponseError> {
        let tenure = match b.fleet {
            None => None,
            Some(_) => Some(b.stream_cached(&t.stream_id).and_then(|s| s.tenure.generation()).ok_or(ResponseError::NotCoordinator)?),
        };
        match self.is_current(e, t) {
            true => Ok(tenure),
            false => Err(ResponseError::NotCoordinator),
        }
    }

    /// Store it as `next`, and only then is it so.
    fn become_(&self, b: &Broker, e: &Entry, t: &mut TxnRow, next: TxnRow) -> Result<(), ResponseError> {
        let tenure = self.ours(b, e, t)?;
        b.store.save_txn(&next, tenure).map_err(|e| unsaved(&e))?;
        if (t.producer_id, t.epoch) != (next.producer_id, next.epoch) {
            let mut ids = self.by_pid.lock().unwrap();
            ids.remove(&(t.stream_id.clone(), t.producer_id));
            ids.insert((next.stream_id.clone(), next.producer_id), next.txn_id.clone());
        }
        *t = next;
        Ok(())
    }

    async fn locked(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16) -> Result<OwnedMutexGuard<TxnRow>, ResponseError> {
        let e = self.entry(stream, txn_id).ok_or_else(|| unknown(b, stream))?;
        let t = e.clone().lock_owned().await;
        if !self.is_current(&e, &t) {
            return Err(ResponseError::NotCoordinator);
        }
        if t.producer_id != pid {
            return Err(ResponseError::InvalidProducerIdMapping);
        }
        if epoch < t.epoch {
            return Err(ResponseError::ProducerFenced);
        }
        if epoch > t.epoch {
            return Err(ResponseError::InvalidProducerEpoch);
        }
        Ok(t)
    }

    /// AddPartitionsToTxn for one transaction. `partitions` must already be validated as existing.
    pub async fn add_partitions(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16, partitions: &[(String, i32)]) -> Result<(), ResponseError> {
        let mut t = self.locked(b, stream, txn_id, pid, epoch).await?;
        if t.state == PREPARE_COMMIT || t.state == PREPARE_ABORT {
            return Err(ResponseError::ConcurrentTransactions);
        }
        let mut changed = t.state != ONGOING;
        let mut next = t.clone();
        if t.state != ONGOING {
            next.state = ONGOING.into();
            next.started_at = now_ms();
            next.partitions.clear();
            next.groups.clear();
        }
        for (topic, p) in partitions {
            let ps = next.partitions.entry(topic.clone()).or_default();
            if !ps.contains(p) {
                ps.push(*p);
                ps.sort();
                changed = true;
            }
        }
        if changed {
            next.updated_at = now_ms();
            self.become_(b, &OwnedMutexGuard::mutex(&t).clone(), &mut t, next)?;
        }
        Ok(())
    }

    /// Check whether a partition is part of a transaction (verification of transactional produce,
    /// as in KIP-890), returning the error to report otherwise.
    pub async fn verify(&self, b: &Broker, stream: &str, pid: i64, epoch: i16, topic: &str, partition: i32) -> Result<(), ResponseError> {
        let Some(txn_id) = self.by_pid.lock().unwrap().get(&(stream.to_string(), pid)).cloned() else {
            return Err(unknown(b, stream));
        };
        let t = self.locked(b, stream, &txn_id, pid, epoch).await?;
        if t.state == ONGOING && t.partitions.get(topic).is_some_and(|ps| ps.contains(&partition)) {
            Ok(())
        } else {
            Err(ResponseError::InvalidTxnState)
        }
    }

    pub async fn add_offsets(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16, group: &str) -> Result<(), ResponseError> {
        let mut t = self.locked(b, stream, txn_id, pid, epoch).await?;
        if t.state == PREPARE_COMMIT || t.state == PREPARE_ABORT {
            return Err(ResponseError::ConcurrentTransactions);
        }
        let mut next = t.clone();
        if t.state != ONGOING {
            next.state = ONGOING.into();
            next.started_at = now_ms();
            next.partitions.clear();
            next.groups.clear();
        }
        if !next.groups.iter().any(|g| g == group) {
            next.groups.push(group.into());
        }
        next.updated_at = now_ms();
        self.become_(b, &OwnedMutexGuard::mutex(&t).clone(), &mut t, next)
    }

    /// TxnOffsetCommit is only valid for a group added to the producer's open transaction.
    pub async fn check_offsets(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16, group: &str) -> Result<(), ResponseError> {
        let t = self.locked(b, stream, txn_id, pid, epoch).await?;
        if t.state != ONGOING || !t.groups.iter().any(|g| g == group) {
            return Err(ResponseError::InvalidTxnState);
        }
        Ok(())
    }

    /// Keep offsets of a TxnOffsetCommit with the transaction, until it ends.
    #[allow(clippy::too_many_arguments)]
    pub async fn stage_offsets(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16, group: &str, rows: &[OffsetRow]) -> Result<(), ResponseError> {
        // Checked and written under the transaction's lock: it can't end in between.
        let t = self.locked(b, stream, txn_id, pid, epoch).await?;
        if t.state != ONGOING || !t.groups.iter().any(|g| g == group) {
            return Err(ResponseError::InvalidTxnState);
        }
        let tenure = self.ours(b, OwnedMutexGuard::mutex(&t), &t)?;
        match b.store.stage_offsets(&t, tenure, group, rows) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ResponseError::InvalidCommitOffsetSize),
            Err(e) => Err(unsaved(&e)),
        }
    }

    pub async fn end(&self, b: &Broker, stream: &str, txn_id: &str, pid: i64, epoch: i16, commit: bool) -> Result<(), ResponseError> {
        let mut t = self.locked(b, stream, txn_id, pid, epoch).await?;
        match (t.state.as_str(), commit) {
            (ONGOING, _) => {}
            (COMPLETE_COMMIT, true) | (COMPLETE_ABORT, false) => return Ok(()),
            (PREPARE_COMMIT, true) | (PREPARE_ABORT, false) => {}
            (PREPARE_COMMIT | PREPARE_ABORT, _) => return Err(ResponseError::ConcurrentTransactions),
            _ => return Err(ResponseError::InvalidTxnState),
        }
        let mut next = t.clone();
        next.state = if commit { PREPARE_COMMIT } else { PREPARE_ABORT }.into();
        next.updated_at = now_ms();
        let e = OwnedMutexGuard::mutex(&t).clone();
        self.become_(b, &e, &mut t, next)?;
        // (Ending it again goes on from here.)
        self.complete(b, &e, &mut t, commit).await.map_err(|e| unsaved(&e))
    }

    /// Phase two: markers on every partition, then the group offsets and `Complete*` in one
    /// write. If that fails, or a marker can't be kept, it stays as it is, and ending it again does it: by its client, by
    /// [`Txns::expire`], or by the stream's next owner. (A second marker ends nothing: the first did.)
    async fn complete(&self, b: &Broker, e: &Entry, t: &mut TxnRow, commit: bool) -> anyhow::Result<()> {
        let stream = b.stream(&t.stream_id).ok_or_else(|| anyhow::anyhow!("stream is gone"))?;
        let tenure = self.ours(b, e, t).map_err(|_| anyhow::anyhow!("the stream isn't served here any more"))?;
        let mut waits = Vec::new();
        for (topic_name, parts) in &t.partitions {
            let Some(topic) = stream.topic(topic_name) else { continue };
            for &i in parts {
                let Some(p) = topic.partition(i) else { continue };
                // The marker and its row together, as far as a branch's cut can tell.
                let _marking = b.markers.read().await;
                // (Nothing waits from here to the marker.)
                let log = b.log_to_write(&stream, &topic, &p).map_err(|e| anyhow::anyhow!(e.message()))?;
                anyhow::ensure!(log.tenure() == tenure, "the stream has moved meanwhile");
                let (offset, aborted) = log
                    .append_marker(t.producer_id, t.epoch, commit, 0, now_ms())
                    .map_err(|e| anyhow::anyhow!("marker on {topic_name}-{i}: {e}"))?;
                // (An earlier try may have ended it, or the stream's owner before: that has the same range.)
                let ended = || log.aborted().into_iter().filter(|a| a.producer_id == t.producer_id).max_by_key(|a| a.last_offset);
                if !commit && let Some(a) = aborted.or_else(ended) {
                    b.store.insert_aborted(&stream.id, tenure, &topic.id, i, &a, aborted.is_some())?;
                }
                drop(_marking);
                b.request_flush(&p, &log, 0);
                waits.push((log.subscribe(), offset + 1));
            }
        }
        if b.acks_wait() {
            // It's complete once they are kept.
            let kept = async {
                for (rx, target) in &mut waits {
                    rx.wait_for(|hw| *hw >= *target).await?;
                }
                anyhow::Ok(())
            };
            tokio::time::timeout(b.config.txn.markers_timeout, kept).await.map_err(|_| anyhow::anyhow!("its markers aren't durable yet"))??;
        }
        let mut done = t.clone();
        done.state = if commit { COMPLETE_COMMIT } else { COMPLETE_ABORT }.into();
        // Markers are down; like Kafka, a completed transaction lists no partitions.
        done.partitions.clear();
        done.groups.clear();
        done.updated_at = now_ms();
        for g in b.store.complete_txn(&done, tenure, commit)? {
            b.groups.got_offsets(b, &t.stream_id, &g);
        }
        *t = done;
        debug!(stream = %t.stream_id, txn = %t.txn_id, commit, "transaction completed");
        Ok(())
    }

    /// Abort transactions open longer than their timeout, fencing the producer.
    async fn expire(&self, b: &Broker) {
        let entries: Vec<Entry> = self.map.lock().unwrap().values().cloned().collect();
        let now = now_ms();
        for e in entries {
            let Ok(mut t) = e.try_lock() else { continue };
            // (The ones before it may have taken a while.)
            let Ok(tenure) = self.ours(b, &e, &t) else { continue };
            if t.state == ONGOING && now - t.started_at > t.timeout_ms as i64 {
                info!(stream = %t.stream_id, txn = %t.txn_id, "aborting timed out transaction");
                let next = aborted(&t);
                if self.become_(b, &e, &mut t, next).is_err() {
                    continue;
                }
                if let Err(err) = self.complete(b, &e, &mut t, false).await {
                    warn!(error = %err, "aborting timed out transaction");
                }
            } else if (t.state == PREPARE_COMMIT || t.state == PREPARE_ABORT) && now - t.updated_at > b.config.txn.finish_after_ms {
                // Its client may never ask again.
                let commit = t.state == PREPARE_COMMIT;
                info!(stream = %t.stream_id, txn = %t.txn_id, commit, "finishing a transaction that was left halfway");
                if let Err(err) = self.complete(b, &e, &mut t, commit).await {
                    warn!(error = %err, "finishing a transaction");
                    t.updated_at = now_ms();
                }
            } else if (t.state == EMPTY || t.state == COMPLETE_COMMIT || t.state == COMPLETE_ABORT)
                && now - t.updated_at > b.config.txn.id_expiration_ms
            {
                let key = (t.stream_id.clone(), t.txn_id.clone());
                let _ = b.store.delete_txn(&t.stream_id, tenure, &t.txn_id);
                // (Before its lock goes: whoever waits for that finds it gone. A takeover may have
                // loaded another one since.)
                let mut map = self.map.lock().unwrap();
                if map.get(&key).is_some_and(|now| Arc::ptr_eq(now, &e)) {
                    map.remove(&key);
                    self.by_pid.lock().unwrap().remove(&(t.stream_id.clone(), t.producer_id));
                }
            }
        }
    }

    pub fn list(&self, stream: &str) -> Vec<TxnRow> {
        let entries: Vec<Entry> =
            self.map.lock().unwrap().iter().filter(|((s, _), _)| s == stream).map(|(_, e)| e.clone()).collect();
        let mut out: Vec<TxnRow> = entries.iter().filter_map(|e| e.try_lock().ok().map(|t| t.clone())).collect();
        out.sort_by(|a, b| a.txn_id.cmp(&b.txn_id));
        out
    }

    pub fn describe(&self, stream: &str, txn_id: &str) -> Option<TxnRow> {
        let e = self.entry(stream, txn_id)?;
        e.try_lock().ok().map(|t| t.clone())
    }
}

pub async fn run(b: Arc<Broker>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        b.txns.expire(&b).await;
    }
}

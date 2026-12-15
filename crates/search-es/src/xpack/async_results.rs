//! Results of asynchronous requests (async search, ES|QL / SQL / EQL async queries) and SQL
//! cursors, kept while the cluster is loaded.
//!
//! Elasticsearch stores them in the `.async-search` system index for `keep_alive` (5 days by
//! default); roll keeps them in memory (they are results of requests, not data), expiring them
//! on access past their `keep_alive`, and bounds their number and total size so a client that
//! never deletes them can't grow a cluster without limit. Every query runs to completion before
//! its submit request answers, so stored results are always complete.
//!
//! What a stored result holds in memory is charged to the cluster's `request` breaker (and
//! through it to the node's budget, [`crate::breaker`]) from when it is stored until it is
//! removed, expires or is pushed out, so kept results count against the memory requests may
//! hold. A result that the breaker refuses, or that is larger than the store itself
//! ([`MAX_BYTES`]), is not stored: the request that would keep it fails. A durable result read
//! back on a wake that doesn't fit then is never deleted for it: it stays in the index,
//! deferred, and the first get reads and charges it ([`crate::Cluster::kept_result`]). The
//! reaper sweeps expired ones ([`Results::sweep`]).
//!
//! A durable cluster unloads when idle, which an Elasticsearch node never does, so there the
//! results also go to the `.async-search` system index, as on Elasticsearch: once
//! [`Results::track_changes`] is on, every id put, touched or removed is noted, and the server
//! writes the noted entries to the index before it acknowledges the request that changed them
//! (and before unloading); a wake reads them back (search-es `persist_hooks`).

use crate::json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// The kind of request a result belongs to (ids aren't valid across kinds, as on Elasticsearch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Search,
    Esql,
    Sql,
    Eql,
    SqlCursor,
}

/// A stored result.
#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    /// The response to return (without `id`/`is_running` decoration).
    pub response: Value,
    pub start_ms: i64,
    pub expiration_ms: i64,
    /// Bytes this entry accounts for (what its trees hold in memory).
    pub bytes: usize,
    /// Extra state a kind needs (SQL cursors: the remaining rows and columns).
    pub extra: Value,
    /// Who opened it ([`crate::xpack::security::resource_owner`]): anyone else finds it missing.
    /// `None` for results stored before owners were recorded: the superuser's alone.
    pub owner: Option<String>,
}

/// Stored result `id` of `kind` if the request's caller opened it: anyone else's answers as a
/// missing one (`AsyncTaskIndexService.ensureAuthenticatedUserIsSame`), whatever its roles.
/// Its opener is checked first ([`opened`]); then a deferred result is read back
/// ([`crate::Cluster::kept_result`]): the breaker's 429 while there is no room for it, for its
/// opener alone.
pub fn get_own(ctx: &crate::rest::Ctx, id: &str, kind: Kind) -> crate::error::EsResult<Option<Entry>> {
    if opened(ctx, id, kind) != Some(true) {
        return Ok(None);
    }
    Ok(ctx.cluster.kept_result(id, kind, ctx.now_ms)?.filter(|e| opened_by_caller(ctx, e)))
}

/// Whether the caller opened stored result `id` of `kind` (`None`: nothing is stored under it),
/// from what memory holds, which for a deferred result is its opener and no more
/// ([`Results::owner_of`]). So whoever may not have a result finds it missing before it is read
/// back and charged, and before the breaker's 429 tells them it exists.
fn opened(ctx: &crate::rest::Ctx, id: &str, kind: Kind) -> Option<bool> {
    let owner = ctx.cluster.xpack.results.owner_of(id, kind, ctx.now_ms)?;
    Some(owned_by_caller(ctx, owner.as_deref()))
}

/// The cluster action of `GET _async_search/status/{id}` (`GetAsyncStatusAction`). Holding it
/// (cluster `monitor`, `manage` or `all`, or the action itself in a role) is also what lets a
/// caller read the status of a result somebody else opened, of every kind: Elasticsearch 9.5.5
/// asks for this one action behind the SQL and EQL status APIs too, once their own actions let
/// the request in.
pub const STATUS_ACTION: &str = "cluster:monitor/async_search/status";

/// Stored result `id` of `kind` for its status alone (`GET _async_search/status/{id}`,
/// `_sql/async/status/{id}`, `_eql/search/status/{id}`): the opener's, and anyone's to a caller
/// holding [`STATUS_ACTION`]. Everyone else finds it missing, as [`get_own`]; so does a holder
/// when it really is missing, so the 404 tells nobody more than Elasticsearch's does. The result
/// itself, and its delete, stay the opener's ([`get_own`], [`remove_own`]).
pub fn get_for_status(ctx: &crate::rest::Ctx, id: &str, kind: Kind) -> crate::error::EsResult<Option<Entry>> {
    let any = crate::xpack::security::allows_cluster_action(ctx, STATUS_ACTION);
    // Before a deferred result is read back, as [`get_own`].
    if !any && opened(ctx, id, kind) != Some(true) {
        return Ok(None);
    }
    Ok(ctx.cluster.kept_result(id, kind, ctx.now_ms)?.filter(|e| any || opened_by_caller(ctx, e)))
}

/// Removes stored result `id` of `kind` if the caller opened it, or may cancel tasks
/// (`cancel_task`); `false` when it's missing to the caller.
pub fn remove_own(ctx: &crate::rest::Ctx, id: &str, kind: Kind) -> bool {
    // A deferred result goes without being read back: its opener is in memory.
    let may = opened(ctx, id, kind).is_some_and(|own| own || crate::xpack::security::allows_cluster_action(ctx, "cluster:admin/tasks/cancel"));
    may && ctx.cluster.xpack.results.remove(id, kind)
}

/// `keep_alive` on a stored result's get (an async search's status too): its opener's result
/// now ends that long from now, sooner as well as later (`AsyncTaskIndexService
/// .updateExpirationTime`, which Elasticsearch 9.5.5 runs for an async search, SQL, EQL and
/// ES|QL alike). A millisecond or more moves it (more is a submit's rule: a second for an async
/// search, a minute for the others); 0, `-1`, less than a millisecond and none leave it.
///
/// Elasticsearch moves the expiry before it checks who asks, so there anyone let in ends or
/// extends somebody else's result with it, a 404 in hand. Here it is the opener's alone: call
/// this only with a result [`opened_by_caller`] ([`get_own`] returns no other).
pub fn move_expiry(ctx: &crate::rest::Ctx, id: &str, e: &mut Entry, keep_alive_ms: i64) {
    if keep_alive_ms > 0 {
        e.expiration_ms = ctx.now_ms.saturating_add(keep_alive_ms);
        ctx.cluster.xpack.results.set_expiry(id, e.expiration_ms);
    }
}

/// The owner a result the request stores gets.
pub fn owner(ctx: &crate::rest::Ctx) -> Option<String> {
    Some(crate::xpack::security::resource_owner(ctx))
}

/// Whether the caller opened `e`. A result stored before owners were recorded has none: only the
/// cluster's superuser reaches it (to read, extend or delete).
pub fn opened_by_caller(ctx: &crate::rest::Ctx, e: &Entry) -> bool {
    owned_by_caller(ctx, e.owner.as_deref())
}

fn owned_by_caller(ctx: &crate::rest::Ctx, owner: Option<&str>) -> bool {
    match owner {
        Some(o) => o == crate::xpack::security::resource_owner(ctx),
        None => crate::xpack::security::principal(ctx).is_superuser(),
    }
}

/// At most this many stored results per cluster...
const MAX_ENTRIES: usize = 1024;
/// ...and this many bytes of them.
pub const MAX_BYTES: usize = 256 << 20;

#[derive(Default)]
pub struct Results {
    inner: parking_lot::Mutex<Inner>,
    /// Some change is noted, or taken and not written yet ([`Results::has_changes`], checked
    /// after every request): set by a note, cleared only by [`Results::written`].
    changed: AtomicBool,
    /// One save at a time ([`Results::save_turn`]): a request whose change another's save took
    /// waits for that save, so it's never acknowledged before its result is stored.
    saving: tokio::sync::Mutex<()>,
    /// The cluster's `request` budget the entries are charged to ([`Results::charge_to`]).
    budget: std::sync::OnceLock<std::sync::Arc<search_aggs::memory::MemoryBudget>>,
}

impl Drop for Results {
    fn drop(&mut self) {
        let charged = self.inner.get_mut().charged;
        if let Some(b) = self.budget.get() {
            b.release(charged as u64);
        }
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    bytes: usize,
    /// What the budget holds for the entries (`bytes`, once [`Results::settle`] ran).
    charged: usize,
    /// Durable results not read back yet (the budget had no room on the wake). Their stored
    /// copies stay.
    deferred: HashMap<String, Deferred>,
    /// Note changed ids ([`Results::track_changes`]); in memory nobody would take them.
    track: bool,
    /// Ids put, touched or removed since the last [`Results::take_changes`].
    dirty: HashSet<String>,
}

/// What memory keeps of a deferred result: enough to say whose it is and when it ends without
/// reading it back.
struct Deferred {
    kind: Kind,
    expiration_ms: i64,
    owner: Option<String>,
}

impl Inner {
    fn expire(&mut self, now: i64) {
        let dead: Vec<String> = self.entries.iter().filter(|(_, e)| e.expiration_ms <= now).map(|(k, _)| k.clone()).collect();
        for k in dead {
            if let Some(e) = self.entries.remove(&k) {
                self.bytes -= e.bytes;
                self.note(&k);
            }
        }
        let dead: Vec<String> = self.deferred.iter().filter(|(_, d)| d.expiration_ms <= now).map(|(k, _)| k.clone()).collect();
        for k in dead {
            self.deferred.remove(&k);
            self.note(&k);
        }
    }

    fn note(&mut self, id: &str) {
        if self.track && !self.dirty.contains(id) {
            self.dirty.insert(id.to_string());
        }
    }

    /// The entries that expire first, dropped until `need` more bytes and one more entry fit,
    /// and what they hold.
    fn victims(&self, need: usize) -> (Vec<String>, usize) {
        let fits = |n: usize, bytes: usize| n < MAX_ENTRIES && bytes + need <= MAX_BYTES;
        if fits(self.entries.len(), self.bytes) {
            return (Vec::new(), 0);
        }
        let mut by_expiry: Vec<(&String, &Entry)> = self.entries.iter().collect();
        by_expiry.sort_by_key(|(_, e)| e.expiration_ms);
        let (mut n, mut freed, mut out) = (self.entries.len(), 0, Vec::new());
        for (k, e) in by_expiry {
            if fits(n, self.bytes - freed) {
                break;
            }
            out.push(k.clone());
            n -= 1;
            freed += e.bytes;
        }
        (out, freed)
    }
}

/// A new result id: Elasticsearch's are base64 of a document id and a task id; roll's are 30
/// random bytes in the same alphabet.
pub fn new_id() -> String {
    use base64::Engine;
    let bytes: [u8; 30] = roll_crypto::random_array();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// An id in Elasticsearch's `AsyncExecutionId` format: URL-safe base64 (padded) of the stored
/// document's id and the task id (`<node id>:<task number>`), each a vint-length-prefixed string.
pub fn async_id(node_id: &str) -> String {
    use base64::Engine;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TASK: AtomicU64 = AtomicU64::new(1);
    let doc_bytes: [u8; 16] = roll_crypto::random_array();
    let doc = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(doc_bytes);
    let task = format!("{node_id}:{}", TASK.fetch_add(1, Ordering::Relaxed));
    let mut raw = Vec::with_capacity(doc.len() + task.len() + 4);
    for s in [&doc, &task] {
        write_vint(&mut raw, s.len() as u32);
        raw.extend_from_slice(s.as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE.encode(raw)
}

fn write_vint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Checks that an id decodes as an `AsyncExecutionId`, failing like Elasticsearch
/// (`invalid id: [<id>]` caused by the stream error) when it doesn't.
pub fn check_id(id: &str) -> Result<(), crate::error::EsError> {
    task_of(id).map(|_| ())
}

/// The task id (`<node id>:<task number>`) an `AsyncExecutionId` holds, failing like
/// [`check_id`].
pub fn task_of(id: &str) -> Result<String, crate::error::EsError> {
    use base64::Engine;
    let invalid = |cause: crate::error::EsError| crate::error::EsError::illegal_argument(format!("invalid id: [{id}]")).caused_by(cause);
    let cfg = base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true);
    let lenient = base64::engine::GeneralPurpose::new(&base64::alphabet::URL_SAFE, cfg);
    let raw = lenient.decode(id.trim_end_matches('=')).map_err(|e| invalid(crate::error::EsError::illegal_argument(e.to_string())))?;
    let mut pos = 0usize;
    let mut task = String::new();
    for _ in 0..2 {
        let mut len = 0u32;
        let mut shift = 0;
        loop {
            let Some(&b) = raw.get(pos) else {
                return Err(invalid(crate::error::EsError::new(400, "e_o_f_exception", "tried to read: 1 bytes but only 0 remaining")));
            };
            pos += 1;
            len |= ((b & 0x7f) as u32) << shift;
            shift += 7;
            if b & 0x80 == 0 || shift > 28 {
                break;
            }
        }
        let rest = raw.len() - pos;
        if (len as usize) > rest {
            return Err(invalid(crate::error::EsError::new(400, "e_o_f_exception", format!("tried to read: {len} bytes but only {rest} remaining"))));
        }
        task = String::from_utf8_lossy(&raw[pos..pos + len as usize]).into_owned();
        pos += len as usize;
    }
    if pos != raw.len() {
        return Err(crate::error::EsError::illegal_argument(format!("invalid id: [{id}]"))
            .caused_by(crate::error::EsError::illegal_argument(format!("invalid id: [{id}]"))));
    }
    Ok(task)
}

/// What an entry's trees hold in memory.
fn entry_bytes(e: &Entry) -> usize {
    crate::breaker::json_bytes(&e.response) + crate::breaker::json_bytes(&e.extra)
}

impl Results {
    /// Charges the entries to `budget` from now on (the cluster's `request` breaker).
    pub fn charge_to(&self, budget: std::sync::Arc<search_aggs::memory::MemoryBudget>) {
        let _ = self.budget.set(budget);
    }

    /// Gives back what the budget holds for entries that are gone.
    fn settle(&self, g: &mut Inner) {
        if g.charged > g.bytes {
            if let Some(b) = self.budget.get() {
                b.release((g.charged - g.bytes) as u64);
            }
            g.charged = g.bytes;
        }
    }

    /// Makes room for `need` more bytes and charges them (settled first): what the entries pushed
    /// out held moves over to the new one, so only the rest is reserved, and a refusal pushes
    /// nobody out. The caller adds `need` to `bytes`.
    fn charge_in(&self, g: &mut Inner, need: usize) -> crate::error::EsResult<()> {
        self.settle(g);
        let (out, freed) = g.victims(need);
        let more = need.saturating_sub(freed);
        if let Some(b) = self.budget.get() {
            b.reserve(more as u64, "<async_result>").map_err(crate::search::aggs::agg_error)?;
        }
        for k in out {
            if let Some(e) = g.entries.remove(&k) {
                g.bytes -= e.bytes;
                g.note(&k);
            }
        }
        g.charged += more;
        Ok(())
    }

    /// Stores `entry` under `id`, charged to the budget; refused (and not stored) when larger
    /// than the store or when the breaker refuses it.
    pub fn put(&self, id: String, mut entry: Entry, now: i64) -> crate::error::EsResult<()> {
        entry.bytes = entry_bytes(&entry);
        if entry.bytes > MAX_BYTES {
            return Err(crate::error::EsError::illegal_argument(format!("Can't store an async search response larger than [{MAX_BYTES}] bytes.")));
        }
        let mut g = self.inner.lock();
        g.expire(now);
        if let Some(old) = g.entries.remove(&id) {
            g.bytes -= old.bytes;
            g.note(&id);
        }
        if let Err(e) = self.charge_in(&mut g, entry.bytes) {
            self.flag(&g);
            return Err(e);
        }
        g.bytes += entry.bytes;
        self.settle(&mut g);
        g.note(&id);
        g.entries.insert(id, entry);
        self.flag(&g);
        Ok(())
    }

    /// Expires what is past its keep-alive (the reaper's round), giving its memory back.
    pub fn sweep(&self, now: i64) {
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        self.flag(&g);
    }

    /// Whether `id` is a durable result of `kind` not read back yet ([`Results::admit`]).
    pub fn is_deferred(&self, id: &str, kind: Kind, now: i64) -> bool {
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        self.flag(&g);
        g.deferred.get(id).is_some_and(|d| d.kind == kind)
    }

    /// Who opened live result `id` of `kind` (`Some(None)`: stored before owners were recorded),
    /// a deferred one too, which this never reads back. `None`: nothing live is stored under it.
    pub fn owner_of(&self, id: &str, kind: Kind, now: i64) -> Option<Option<String>> {
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        self.flag(&g);
        if let Some(e) = g.entries.get(id) {
            return (e.kind == kind).then(|| e.owner.clone());
        }
        g.deferred.get(id).filter(|d| d.kind == kind).map(|d| d.owner.clone())
    }

    /// Reads back a deferred result now that it is asked for: charged and kept (its stored copy
    /// is unchanged), or refused by the breaker and left deferred.
    /// `None`: it is no longer deferred and not in memory either (deleted or expired since).
    pub fn admit(&self, id: &str, mut entry: Entry, now: i64) -> crate::error::EsResult<Option<Entry>> {
        entry.bytes = entry_bytes(&entry);
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        // Another get read it back first, or it went: never charged twice, never resurrected.
        if !g.deferred.contains_key(id) {
            return Ok(g.entries.get(id).cloned());
        }
        // A refusal evicts nobody, and it stays deferred.
        self.charge_in(&mut g, entry.bytes)?;
        g.deferred.remove(id);
        g.bytes += entry.bytes;
        self.settle(&mut g);
        g.entries.insert(id.to_string(), entry.clone());
        self.flag(&g);
        Ok(Some(entry))
    }

    /// A live result of the given kind.
    pub fn get(&self, id: &str, kind: Kind, now: i64) -> Option<Entry> {
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        g.entries.get(id).filter(|e| e.kind == kind).cloned()
    }

    /// Moves a result's expiry, sooner as well as later ([`move_expiry`]).
    pub fn set_expiry(&self, id: &str, expiration_ms: i64) {
        let mut g = self.inner.lock();
        if let Some(e) = g.entries.get_mut(id)
            && expiration_ms != e.expiration_ms
        {
            e.expiration_ms = expiration_ms;
            g.note(id);
            self.flag(&g);
        }
    }

    pub fn remove(&self, id: &str, kind: Kind) -> bool {
        let mut g = self.inner.lock();
        if g.deferred.get(id).is_some_and(|d| d.kind == kind) {
            g.deferred.remove(id);
            g.note(id);
            self.flag(&g);
            return true;
        }
        match g.entries.get(id) {
            Some(e) if e.kind == kind => {
                let e = g.entries.remove(id).expect("present");
                g.bytes -= e.bytes;
                g.note(id);
                self.settle(&mut g);
                self.flag(&g);
                true
            }
            _ => false,
        }
    }

    fn flag(&self, g: &Inner) {
        if !g.dirty.is_empty() {
            self.changed.store(true, Ordering::Release);
        }
    }

    /// Notes every change from now on, for [`Results::take_changes`] (a durable cluster).
    pub fn track_changes(&self) {
        self.inner.lock().track = true;
    }

    /// Whether changes are noted that [`Results::take_changes`] would return (one atomic load).
    pub fn has_changes(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }

    /// The ids changed since the last call, each with its live entry (`None`: removed or
    /// expired), sorted by id; the notes are cleared, but [`Results::has_changes`] stays set until
    /// the taker says they're [`Results::written`] (or notes them again). Take them during a
    /// [`Results::save_turn`].
    pub fn take_changes(&self, now: i64) -> Vec<(String, Option<Entry>)> {
        let mut g = self.inner.lock();
        g.expire(now);
        self.settle(&mut g);
        let dirty = std::mem::take(&mut g.dirty);
        // A deferred result's stored copy stays as it is (nothing to write, nothing to delete).
        let mut out: Vec<(String, Option<Entry>)> = dirty.into_iter().filter(|id| !g.deferred.contains_key(id)).map(|id| { let e = g.entries.get(&id).cloned(); (id, e) }).collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The changes taken are written (or noted again): [`Results::has_changes`] clears unless
    /// something was noted meanwhile.
    pub fn written(&self) {
        let g = self.inner.lock();
        if g.dirty.is_empty() {
            self.changed.store(false, Ordering::Release);
        }
    }

    /// The turn to save changes in, one save at a time.
    pub async fn save_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.saving.lock().await
    }

    /// Notes `ids` as changed again (writing them failed: the next call retries).
    pub fn note_changed(&self, ids: impl IntoIterator<Item = String>) {
        let mut g = self.inner.lock();
        for id in ids {
            g.note(&id);
        }
        self.flag(&g);
    }

    /// Notes every live entry as changed (their copies were lost: rewrite them all).
    pub fn note_all(&self) {
        let mut g = self.inner.lock();
        if g.track {
            let ids: Vec<String> = g.entries.keys().cloned().collect();
            g.dirty.extend(ids);
        }
        self.flag(&g);
    }

    /// Puts an entry read back from storage, without noting a change (unless it doesn't fit
    /// or has expired: then its stored copy is noted for removal).
    pub fn restore(&self, id: String, mut entry: Entry, now: i64) {
        let mut g = self.inner.lock();
        if entry.expiration_ms <= now {
            g.note(&id);
            self.flag(&g);
            return;
        }
        entry.bytes = entry_bytes(&entry);
        if let Some(old) = g.entries.remove(&id) {
            g.bytes -= old.bytes;
        }
        if entry.bytes > MAX_BYTES {
            // Never fits: its stored copy goes.
            g.note(&id);
            self.flag(&g);
            return;
        }
        if self.charge_in(&mut g, entry.bytes).is_err() {
            // No room now: it evicted nobody and stays stored, read back when asked for
            // ([`Results::admit`]).
            g.deferred.insert(id, Deferred { kind: entry.kind, expiration_ms: entry.expiration_ms, owner: entry.owner });
            self.flag(&g);
            return;
        }
        g.bytes += entry.bytes;
        self.settle(&mut g);
        g.entries.insert(id, entry);
        self.flag(&g);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    /// An owner with only an index's `read` reaches its own async results (get, stop, delete),
    /// as on Elasticsearch: the handlers check the owner, not a cluster privilege. A running
    /// query's status still needs `monitor`.
    #[tokio::test]
    async fn an_owner_with_only_read_reaches_its_own_results() {
        use base64::Engine;
        let c = crate::Cluster::in_memory("own").await;
        let call = async |m: &str, uri: &str, body: &str, user: bool| {
            let mut req = if body.is_empty() { crate::EsRequest::new(m, uri) } else { crate::EsRequest::json(m, uri, body.to_string()) };
            if user {
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("rd:pw123456"))));
            }
            let r = crate::rest::handle(&c, req).await;
            (r.status, String::from_utf8_lossy(&r.body).into_owned())
        };
        for (m, uri, body) in [
            ("PUT", "/i/_doc/1?refresh=true", r#"{"n":1}"#),
            ("PUT", "/_security/role/rd", r#"{"indices":[{"names":["i"],"privileges":["read"]}]}"#),
            ("PUT", "/_security/user/rd", r#"{"password":"pw123456","roles":["rd"]}"#),
        ] {
            let (s, b) = call(m, uri, body, false).await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
        }
        let (s, b) = call("POST", "/_query/async", r#"{"query":"FROM i | LIMIT 1","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#, true).await;
        assert_eq!(s, 200, "{b}");
        let id = crate::json::parse(b.as_bytes()).unwrap().unwrap().get("id").and_then(crate::json::Value::as_str).unwrap().to_string();
        // A running query's status isn't the owner's: it needs `monitor`, as on Elasticsearch.
        let (s, b) = call("GET", &format!("/_query/queries/{id}"), "", true).await;
        assert_eq!(s, 403, "{b}");
        for (m, uri) in [("GET", format!("/_query/async/{id}")), ("POST", format!("/_query/async/{id}/stop")), ("DELETE", format!("/_query/async/{id}"))] {
            let (s, b) = call(m, &uri, "", true).await;
            assert_eq!(s, 200, "{m} {uri}: {b}");
        }
    }

    /// Who reads a stored result's status, as observed on Elasticsearch 9.5.5 with security on:
    /// cluster `monitor` reads anyone's, of every kind; the opener its own where the status
    /// action lets it in (an index's `read` does for async search, not for SQL or EQL); a status
    /// action without `monitor` lets its holder in and shows it nothing of anyone else's. The
    /// results themselves and their deletes stay the opener's, and a missing id answers a
    /// `monitor` user as somebody else's answers everyone else: 404. A status holds
    /// Elasticsearch's fields and no more: never the search's error or its shards' failures; a
    /// failed search's has the shards it had and when it ended, one that failed before its shards
    /// were known zeros and no end. An API key reads what its own descriptors and its owner's both
    /// allow, and a request run as another user what that user may. A raw action name in a role
    /// is a prefix. `keep_alive` moves the expiry for the opener, sooner as well as later, and
    /// for nobody else: on an async search's status and get, and on SQL's, EQL's and ES|QL's get.
    // On a runtime that takes a search off the reactor, as the server's does: a failed search's
    // shards are noted for the task that asked from in there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn monitor_reads_anyones_status_and_nothing_more() {
        use base64::Engine;
        let c = crate::Cluster::in_memory("status").await;
        // `who`: nobody (the cluster's superuser), `ApiKey <encoded>`, a user, or `user>target`
        // to run as `target`.
        let call = async |m: &str, uri: &str, body: &str, who: &str| {
            let mut req = if body.is_empty() { crate::EsRequest::new(m, uri) } else { crate::EsRequest::json(m, uri, body.to_string()) };
            if who.starts_with("ApiKey ") {
                req.headers.push(("Authorization".into(), who.to_string()));
            } else if !who.is_empty() {
                let (user, target) = who.split_once('>').unwrap_or((who, ""));
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:pw123456")))));
                if !target.is_empty() {
                    req.headers.push((crate::xpack::security::RUN_AS_HEADER.into(), target.to_string()));
                }
            }
            let r = crate::rest::handle(&c, req).await;
            (r.status, String::from_utf8_lossy(&r.body).into_owned())
        };
        // A status body holds only what Elasticsearch's does, and `_shards` only its four counts.
        let status_fields_only = |b: &str| {
            let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
            for k in v.as_object().unwrap().keys() {
                let known = ["id", "is_running", "is_partial", "start_time_in_millis", "expiration_time_in_millis", "completion_time_in_millis", "_shards", "completion_status"];
                assert!(known.contains(&k.as_str()), "{k} in a status: {b}");
            }
            if let Some(shards) = v.get("_shards") {
                let mut counts: Vec<&str> = shards.as_object().unwrap().keys().map(String::as_str).collect();
                counts.sort_unstable();
                assert_eq!(counts, ["failed", "skipped", "successful", "total"], "{b}");
            }
        };
        let field = |body: &str, k: &str| crate::json::parse(body.as_bytes()).ok().flatten().and_then(|v| v.get(k).map(|x| x.to_es_string())).unwrap_or_else(|| panic!("no {k} in {body}"));
        for (m, uri, body) in [
            ("PUT", "/i", r#"{"mappings":{"properties":{"@timestamp":{"type":"date"},"event":{"properties":{"category":{"type":"keyword"}}},"n":{"type":"long"}}}}"#),
            ("PUT", "/i/_doc/1?refresh=true", r#"{"@timestamp":"2026-01-01T00:00:00Z","event":{"category":"process"},"n":1}"#),
            ("PUT", "/j", r#"{"mappings":{"properties":{"n":{"type":"keyword"}}}}"#),
            ("PUT", "/j/_doc/1?refresh=true", r#"{"n":"one"}"#),
            ("PUT", "/_security/role/rd", r#"{"indices":[{"names":["i","j","missing*"],"privileges":["read"]}]}"#),
            ("PUT", "/_security/role/mon", r#"{"cluster":["monitor"]}"#),
            ("PUT", "/_security/role/stat", r#"{"cluster":["cluster:monitor/async_search/stat"]}"#),
            ("PUT", "/_security/role/sub", r#"{"indices":[{"names":["i"],"privileges":["indices:data/read/async_search/sub"]}]}"#),
            ("PUT", "/_security/role/rdk", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["i"],"privileges":["read"]}]}"#),
            ("PUT", "/_security/role/monk", r#"{"cluster":["monitor","manage_own_api_key"]}"#),
            ("PUT", "/_security/role/ras", r#"{"cluster":["monitor"],"run_as":["plain"]}"#),
            ("PUT", "/_security/role/canc", r#"{"cluster":["cancel_task"]}"#),
            ("PUT", "/_security/role/kinds", r#"{"cluster":["cluster:monitor/xpack/sql/async/status","cluster:monitor/eql/async/status"]}"#),
            ("PUT", "/_security/role/wr", r#"{"indices":[{"names":["i"],"privileges":["write"]}]}"#),
        ] {
            let (s, b) = call(m, uri, body, "").await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
        }
        for (user, role) in [("owner", "rd"), ("plain", "rd"), ("monu", "mon"), ("statu", "stat"), ("subu", "sub"), ("cancu", "canc"), ("kinds", "kinds"), ("writer", "wr"), ("rdkeys", "rdk"), ("monkeys", "monk"), ("runner", "ras")] {
            let (s, b) = call("PUT", &format!("/_security/user/{user}"), &format!(r#"{{"password":"pw123456","roles":["{role}"]}}"#), "").await;
            assert_eq!(s, 200, "{user}: {b}");
        }
        let mut ids = Vec::new();
        for (uri, body) in [
            ("/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", r#"{"query":{"match_all":{}}}"#),
            ("/_sql?format=json", r#"{"query":"SELECT n FROM i","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#),
            ("/i/_eql/search", r#"{"query":"process where true","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#),
            ("/_query/async", r#"{"query":"FROM i | LIMIT 1","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#),
        ] {
            let (s, b) = call("POST", uri, body, "owner").await;
            assert_eq!(s, 200, "{uri}: {b}");
            ids.push(field(&b, "id"));
        }
        let [search, sql, eql, esql] = [&ids[0], &ids[1], &ids[2], &ids[3]];
        let statuses = [format!("/_async_search/status/{search}"), format!("/_sql/async/status/{sql}"), format!("/_eql/search/status/{eql}")];
        // API keys: one reads what its own descriptors and its owner's roles both allow, so
        // `monitor` on one side alone is refused, as on Elasticsearch.
        let mut keys = Vec::new();
        for (user, descriptor) in [
            ("rdkeys", r#"{"cluster":["monitor"]}"#),
            ("monkeys", r#"{"indices":[{"names":["i"],"privileges":["read"]}]}"#),
            ("monkeys", r#"{"cluster":["monitor"]}"#),
        ] {
            let (s, b) = call("POST", "/_security/api_key", &format!(r#"{{"name":"k{}","role_descriptors":{{"r":{descriptor}}}}}"#, keys.len()), user).await;
            assert_eq!(s, 200, "{user}'s key: {b}");
            keys.push(format!("ApiKey {}", field(&b, "encoded")));
        }
        // The status of the owner's results, per caller: async search, SQL, EQL. The cluster's
        // superuser ("") opened none of them and reads them all, as `elastic` does. A request
        // run as `plain` is `plain`'s, whatever the user behind it holds.
        for (who, want) in [
            ("monu", [200, 200, 200]),
            // A raw action name is a prefix, as on Elasticsearch: the status action by its start
            // reads anyone's async search (SQL's and EQL's ask for their own action first), and
            // the submit action by its start lets its holder in.
            ("statu", [200, 403, 403]),
            ("subu", [404, 403, 403]),
            ("", [200, 200, 200]),
            ("owner", [200, 403, 403]),
            ("plain", [404, 403, 403]),
            ("kinds", [403, 404, 404]),
            ("cancu", [403, 403, 403]),
            ("writer", [403, 403, 403]),
            (keys[0].as_str(), [403, 403, 403]),
            (keys[1].as_str(), [403, 403, 403]),
            (keys[2].as_str(), [200, 200, 200]),
            ("runner", [200, 200, 200]),
            ("runner>plain", [404, 403, 403]),
        ] {
            for (uri, want) in statuses.iter().zip(want) {
                let (s, b) = call("GET", uri, "", who).await;
                assert_eq!(s, want, "{who:?} GET {uri}: {b}");
                if s == 200 {
                    assert_eq!(field(&b, "id"), uri.rsplit('/').next().unwrap(), "{b}");
                    assert_eq!(field(&b, "completion_status"), "200", "{b}");
                    status_fields_only(&b);
                }
            }
        }
        // The whole body of an async search's status, as Elasticsearch's.
        {
            let (_, b) = call("GET", &statuses[0], "", "monu").await;
            let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
            let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            fields.sort_unstable();
            assert_eq!(fields, ["_shards", "completion_status", "completion_time_in_millis", "expiration_time_in_millis", "id", "is_partial", "is_running", "start_time_in_millis"], "{b}");
            assert_eq!((field(&b, "is_running"), field(&b, "is_partial")), ("false".to_string(), "false".to_string()), "{b}");
            assert_eq!(v.get("_shards").map(|s| s.to_json()), Some(r#"{"total":1,"successful":1,"skipped":0,"failed":0}"#.to_string()), "{b}");
        }
        // SQL's and EQL's, of a finished query: no times but the expiry.
        for uri in &statuses[1..] {
            let (_, b) = call("GET", uri, "", "monu").await;
            let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
            let fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(fields, ["id", "is_running", "is_partial", "expiration_time_in_millis", "completion_status"], "{uri}: {b}");
        }
        // A search that failed, and one that failed on one of its shards: the status says so
        // (`completion_status`, the counts) and holds nothing of the error, which quotes the
        // query, for `monitor` or for the opener.
        {
            let failing = r#"{"query":{"term":{"n":"SECRETVALUE_abc"}}}"#;
            let (s, b) = call("POST", "/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", failing, "owner").await;
            assert_eq!((s, b.contains("SECRETVALUE_abc")), (400, true), "{b}");
            let failed = field(&b, "id");
            // Its opener gets, beside the error, the response Elasticsearch had by then.
            assert!(b.contains(r#""hits":{"total":{"value":0,"relation":"gte"},"max_score":null,"hits":[]}"#) && b.contains(r#""_shards":{"total":1,"successful":0,"skipped":0,"failed":1,"failures":[{"shard":0,"index":"i","#), "{b}");
            // One that failed in the reduce (no shard failed), and one before its shards were known.
            let (s, b) = call("POST", "/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", r#"{"size":0,"aggs":{"a":{"terms":{"field":"n","size":1},"aggs":{"b":{"bucket_script":{"buckets_path":{"x":"_count"},"script":"1/0"}}}}}}"#, "owner").await;
            assert_eq!(s, 400, "{b}");
            let reduced = field(&b, "id");
            let (s, b) = call("POST", "/missing-idx/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", r#"{"query":{"match_all":{}}}"#, "owner").await;
            assert_eq!((s, b.contains("index_not_found_exception"), b.contains("completion_time_in_millis"), b.contains("\"response\"")), (404, true, false, false), "{b}");
            let early = field(&b, "id");
            let (s, b) = call("POST", "/i,j/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", failing, "owner").await;
            assert_eq!((s, b.contains("\"failures\""), b.contains("SECRETVALUE_abc")), (200, true, true), "{b}");
            let partial = field(&b, "id");
            for who in ["monu", "owner"] {
                let (s, b) = call("GET", &format!("/_async_search/status/{failed}"), "", who).await;
                assert_eq!((s, field(&b, "completion_status"), field(&b, "is_partial")), (200, "400".to_string(), "true".to_string()), "{who}: {b}");
                status_fields_only(&b);
                assert!(!b.contains("error") && !b.contains("failures") && !b.contains("SECRETVALUE"), "{who}: {b}");
                // Elasticsearch's fields, in its order: the shards it had and when it ended.
                let fields_and_shards = |b: &str| {
                    let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
                    (v.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(","), v.get("_shards").map(|s| s.to_json()).unwrap_or_default())
                };
                let ended = "id,is_running,is_partial,start_time_in_millis,expiration_time_in_millis,completion_time_in_millis,_shards,completion_status";
                assert_eq!(fields_and_shards(&b), (ended.to_string(), r#"{"total":1,"successful":0,"skipped":0,"failed":1}"#.to_string()), "{who}: {b}");
                let (s, b) = call("GET", &format!("/_async_search/status/{reduced}"), "", who).await;
                assert_eq!((s, field(&b, "completion_status")), (200, "400".to_string()), "{who}: {b}");
                assert_eq!(fields_and_shards(&b), (ended.to_string(), r#"{"total":1,"successful":0,"skipped":0,"failed":0}"#.to_string()), "{who}: {b}");
                let (s, b) = call("GET", &format!("/_async_search/status/{early}"), "", who).await;
                assert_eq!((s, field(&b, "completion_status")), (200, "404".to_string()), "{who}: {b}");
                assert_eq!(fields_and_shards(&b), (ended.replace("completion_time_in_millis,", ""), r#"{"total":0,"successful":0,"skipped":0,"failed":0}"#.to_string()), "{who}: {b}");
                assert!(!b.contains("error") && !b.contains("missing-idx"), "{who}: {b}");
                let (s, b) = call("GET", &format!("/_async_search/status/{partial}"), "", who).await;
                assert_eq!((s, field(&b, "completion_status")), (200, "200".to_string()), "{who}: {b}");
                status_fields_only(&b);
                let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
                assert_eq!(v.get("_shards").map(|s| s.to_json()), Some(r#"{"total":2,"successful":1,"skipped":0,"failed":1}"#.to_string()), "{who}: {b}");
                assert!(!b.contains("failures") && !b.contains("SECRETVALUE"), "{who}: {b}");
            }
        }
        let (_, b) = call("GET", &statuses[0], "", "writer").await;
        assert!(b.contains("action [cluster:monitor/async_search/status] is unauthorized for user [writer] with effective roles [wr], this action is granted by the cluster privileges [monitor,manage,all]"), "{b}");
        // ES|QL has no status API.
        let (s, b) = call("GET", &format!("/_query/async/status/{esql}"), "", "monu").await;
        assert_eq!((s, b.contains("no handler found")), (400, true), "{b}");
        // An id nothing is stored under: 404 to `monitor` too, with the body somebody else's
        // result gives a caller without it.
        let missing = async_id("W6qZ2sOTRAub1GCZ-RsTIg");
        for kind in ["_async_search/status", "_sql/async/status", "_eql/search/status"] {
            let (s, b) = call("GET", &format!("/{kind}/{missing}"), "", "monu").await;
            assert_eq!((s, field(&b, "status")), (404, "404".to_string()), "{kind}: {b}");
            assert!(b.contains("resource_not_found_exception"), "{b}");
        }
        // `keep_alive` on a status or a get moves the opener's result to end that long from now,
        // sooner as well as later, a time under a second too; 0 and `-1` leave it.
        let expiry_of = |b: &str| field(b, "expiration_time_in_millis").parse::<i64>().unwrap();
        let from_now = |b: &str| expiry_of(b) - crate::time::now_millis();
        let (hour, day, slack) = (3_600_000i64, 86_400_000i64, 60_000i64);
        for (uri, keep_alive, want) in [
            (statuses[0].clone(), "30d", Some(30 * day)),
            (statuses[0].clone(), "2h", Some(2 * hour)),
            (format!("/_async_search/{search}"), "10d", Some(10 * day)),
            (format!("/_async_search/{search}"), "1h", Some(hour)),
            (statuses[0].clone(), "0", None),
            (statuses[0].clone(), "-1", None),
            (format!("/_async_search/{search}"), "0", None),
        ] {
            let before = expiry_of(&call("GET", &statuses[0], "", "owner").await.1);
            let (s, b) = call("GET", &format!("{uri}?keep_alive={keep_alive}"), "", "owner").await;
            assert_eq!(s, 200, "{uri} {keep_alive}: {b}");
            match want {
                Some(ms) => assert!((ms - slack..=ms).contains(&from_now(&b)), "{uri} {keep_alive}: ends in {} ms: {b}", from_now(&b)),
                None => assert_eq!(expiry_of(&b), before, "{uri} {keep_alive}: {b}"),
            }
            // Kept, not only answered.
            assert_eq!(expiry_of(&call("GET", &statuses[0], "", "owner").await.1), expiry_of(&b), "{uri} {keep_alive}");
        }
        let (s, b) = call("GET", &format!("{}?keep_alive=nope", statuses[0]), "", "owner").await;
        assert_eq!(s, 400, "{b}");
        // Under a second too (only the submit asks for one): on a result nothing reads again.
        let (_, b) = call("POST", "/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", r#"{"query":{"match_all":{}}}"#, "owner").await;
        let (s, b) = call("GET", &format!("/_async_search/status/{}?keep_alive=900ms", field(&b, "id")), "", "owner").await;
        assert!(s == 200 && from_now(&b) <= 900, "{s} {b}");
        // A time past the clock's range keeps the result (the sum saturates), on the submit, the
        // status and the get.
        let (s, b) = call("POST", "/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s&keep_alive=106751991167d", r#"{"query":{"match_all":{}}}"#, "owner").await;
        assert_eq!(s, 200, "{b}");
        let (kept, far) = (field(&b, "id"), expiry_of(&b));
        assert!(far > crate::time::now_millis(), "{b}");
        for uri in [format!("/_async_search/status/{kept}"), format!("/_async_search/{kept}")] {
            let (s, b) = call("GET", &format!("{uri}?keep_alive=9223372036854775807ms"), "", "owner").await;
            assert_eq!((s, expiry_of(&b)), (200, i64::MAX), "{uri}: {b}");
        }
        assert_eq!(call("GET", &format!("/_async_search/status/{kept}"), "", "owner").await.0, 200);
        // Nobody else's does, whatever they're answered: `monitor`'s 200 (Elasticsearch moves it
        // for both, before it checks who asks), another reader's 404, a refused caller's 403.
        let expiry = field(&call("GET", &statuses[0], "", "owner").await.1, "expiration_time_in_millis");
        for (who, uri, want) in [("monu", statuses[0].clone(), 200), ("statu", statuses[0].clone(), 200), ("plain", statuses[0].clone(), 404), ("plain", format!("/_async_search/{search}"), 404), ("monu", format!("/_async_search/{search}"), 404), ("writer", statuses[0].clone(), 403)] {
            for keep_alive in ["30d", "1s"] {
                let (s, b) = call("GET", &format!("{uri}?keep_alive={keep_alive}"), "", who).await;
                assert_eq!(s, want, "{who} {uri} {keep_alive}: {b}");
                if s == 200 {
                    assert_eq!(field(&b, "expiration_time_in_millis"), expiry, "{who} {uri} {keep_alive}: {b}");
                }
                assert_eq!(field(&call("GET", &statuses[0], "", "owner").await.1, "expiration_time_in_millis"), expiry, "{who} {uri} {keep_alive}");
            }
        }
        // SQL's, EQL's and ES|QL's get take `keep_alive` the same way, as on Elasticsearch: a
        // millisecond or more moves the opener's result, sooner as well as later; 0, `-1` and
        // less than a millisecond leave it; one that doesn't parse is 400. Nobody else's moves
        // it, and SQL's and EQL's statuses have no such parameter.
        let stored_expiry = |id: &str, kind: Kind| c.xpack.results.get(id, kind, crate::time::now_millis()).map(|e| e.expiration_ms).unwrap_or_else(|| panic!("{kind:?} {id} is gone"));
        for (get, id, kind) in [(format!("/_sql/async/{sql}?format=json&"), sql, Kind::Sql), (format!("/_eql/search/{eql}?"), eql, Kind::Eql), (format!("/_query/async/{esql}?"), esql, Kind::Esql)] {
            for (keep_alive, want) in [("30d", Some(30 * day)), ("2h", Some(2 * hour)), ("3h", Some(3 * hour)), ("90s", Some(90_000)), ("0", None), ("-1", None), ("999micros", None)] {
                let before = stored_expiry(id, kind);
                let (s, b) = call("GET", &format!("{get}keep_alive={keep_alive}"), "", "owner").await;
                assert_eq!(s, 200, "{get} {keep_alive}: {b}");
                let ends_in = stored_expiry(id, kind) - crate::time::now_millis();
                match want {
                    Some(ms) => assert!((ms - slack..=ms).contains(&ends_in), "{get} {keep_alive}: ends in {ends_in} ms"),
                    None => assert_eq!(stored_expiry(id, kind), before, "{get} {keep_alive}"),
                }
            }
            let before = stored_expiry(id, kind);
            for who in ["plain", "monu"] {
                for keep_alive in ["30d", "1ms"] {
                    let (s, b) = call("GET", &format!("{get}keep_alive={keep_alive}"), "", who).await;
                    assert_eq!((s, stored_expiry(id, kind)), (404, before), "{who} {get} {keep_alive}: {b}");
                }
            }
            let (s, b) = call("GET", &format!("{get}keep_alive=nope"), "", "owner").await;
            assert!(s == 400 && b.contains("failed to parse"), "{get}: {s} {b}");
        }
        // The expiry a status shows is the one the get left.
        for (status, id, kind) in [(&statuses[1], sql, Kind::Sql), (&statuses[2], eql, Kind::Eql)] {
            assert_eq!(expiry_of(&call("GET", status, "", "monu").await.1), stored_expiry(id, kind), "{status}");
            let (s, b) = call("GET", &format!("{status}?keep_alive=1d"), "", "monu").await;
            assert!(s == 400 && b.contains("contains unrecognized parameter: [keep_alive]"), "{status}: {s} {b}");
        }
        // Sooner too: a millisecond, and the result is gone, its status with it.
        for (submit, body, get, status) in [
            ("/_sql?format=json", r#"{"query":"SELECT n FROM i","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#, "/_sql/async/{id}?format=json", Some("/_sql/async/status/{id}")),
            ("/i/_eql/search", r#"{"query":"process where true","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#, "/_eql/search/{id}", Some("/_eql/search/status/{id}")),
            ("/_query/async", r#"{"query":"FROM i | LIMIT 1","keep_on_completion":true,"wait_for_completion_timeout":"10s"}"#, "/_query/async/{id}", None),
        ] {
            let (s, b) = call("POST", submit, body, "owner").await;
            assert_eq!(s, 200, "{submit}: {b}");
            let id = field(&b, "id");
            let get = get.replace("{id}", &id);
            let (s, b) = call("GET", &format!("{get}{}keep_alive=1ms", if get.contains('?') { '&' } else { '?' }), "", "owner").await;
            assert_eq!(s, 200, "{get}: {b}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert_eq!(call("GET", &get, "", "owner").await.0, 404, "{get}");
            if let Some(status) = status {
                assert_eq!(call("GET", &status.replace("{id}", &id), "", "monu").await.0, 404, "{status}");
            }
        }
        // `monitor` reads no result and deletes none.
        let results = [format!("/_async_search/{search}"), format!("/_sql/async/{sql}?format=json"), format!("/_eql/search/{eql}"), format!("/_query/async/{esql}")];
        let deletes = [format!("/_async_search/{search}"), format!("/_sql/async/delete/{sql}"), format!("/_eql/search/{eql}"), format!("/_query/async/{esql}")];
        for user in ["monu", "plain"] {
            for (m, uri) in results.iter().map(|u| ("GET", u)).chain(deletes.iter().map(|u| ("DELETE", u))) {
                let (s, b) = call(m, uri, "", user).await;
                assert_eq!(s, 404, "{user} {m} {uri}: {b}");
            }
        }
        // All still there, for their owner; `cancel_task` deletes one, as before.
        for uri in &results {
            let (s, b) = call("GET", uri, "", "owner").await;
            assert_eq!(s, 200, "{uri}: {b}");
        }
        assert_eq!(field(&call("GET", &statuses[0], "", "owner").await.1, "expiration_time_in_millis"), expiry);
        assert_eq!(call("DELETE", &deletes[1], "", "cancu").await.0, 200);
        assert_eq!(call("GET", &statuses[1], "", "monu").await.0, 404);
    }

    /// A durable result a wake found no room for answers its opener the breaker's 429, and
    /// anyone who may not have it the 404 any other id answers: it isn't read back or charged for
    /// them, and `cancel_task` deletes it without reading it back.
    #[tokio::test]
    async fn a_deferred_result_is_missing_to_others_before_it_is_read_back() {
        use base64::Engine;
        let c = crate::Cluster::in_memory("deferred").await;
        c.xpack.results.track_changes();
        let call = async |m: &str, uri: &str, body: &str, who: &str| {
            let mut req = if body.is_empty() { crate::EsRequest::new(m, uri) } else { crate::EsRequest::json(m, uri, body.to_string()) };
            if !who.is_empty() {
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{who}:pw123456")))));
            }
            let r = crate::rest::handle(&c, req).await;
            (r.status, String::from_utf8_lossy(&r.body).into_owned())
        };
        for (m, uri, body) in [
            ("PUT", "/i/_doc/1?refresh=true", r#"{"n":1}"#),
            ("PUT", "/_security/role/rd", r#"{"indices":[{"names":["i"],"privileges":["read"]}]}"#),
            ("PUT", "/_security/role/mon", r#"{"cluster":["monitor"]}"#),
            ("PUT", "/_security/role/canc", r#"{"cluster":["cancel_task"]}"#),
            ("PUT", "/_security/user/owner", r#"{"password":"pw123456","roles":["rd"]}"#),
            ("PUT", "/_security/user/plain", r#"{"password":"pw123456","roles":["rd"]}"#),
            ("PUT", "/_security/user/monu", r#"{"password":"pw123456","roles":["mon"]}"#),
            ("PUT", "/_security/user/cancu", r#"{"password":"pw123456","roles":["canc"]}"#),
        ] {
            let (s, b) = call(m, uri, body, "").await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
        }
        let mut ids = Vec::new();
        for _ in 0..2 {
            let (s, b) = call("POST", "/i/_async_search?keep_on_completion=true&wait_for_completion_timeout=10s", r#"{"query":{"match_all":{}}}"#, "owner").await;
            assert_eq!(s, 200, "{b}");
            ids.push(crate::json::parse(b.as_bytes()).unwrap().unwrap().get("id").and_then(Value::as_str).unwrap().to_string());
        }
        c.sync_async_results().await.unwrap();
        // As a wake with no room does: the stored copies stay, memory keeps whose they are.
        let limit = async |v: &str| {
            let (s, b) = call("PUT", "/_cluster/settings", &format!(r#"{{"persistent":{{"indices.breaker.request.limit":{v}}}}}"#), "").await;
            assert_eq!(s, 200, "{b}");
            c.breakers.request(&c, &c.state())
        };
        let now = crate::time::now_millis();
        let kept: Vec<Entry> = ids.iter().map(|id| c.xpack.results.get(id, Kind::Search, now).unwrap()).collect();
        for id in &ids {
            assert!(c.xpack.results.remove(id, Kind::Search));
        }
        let budget = limit(r#""1b""#).await;
        for (id, e) in ids.iter().zip(kept) {
            c.xpack.results.restore(id.clone(), e, now);
            assert!(c.xpack.results.is_deferred(id, Kind::Search, now));
        }
        let used = budget.used();
        let (a, b) = (&ids[0], &ids[1]);
        let others = [("plain", "GET", format!("/_async_search/{a}")), ("plain", "GET", format!("/_async_search/status/{a}")), ("plain", "DELETE", format!("/_async_search/{a}")), ("monu", "GET", format!("/_async_search/{a}")), ("monu", "DELETE", format!("/_async_search/{a}"))];
        for (who, m, uri) in &others {
            let (s, body) = call(m, uri, "", who).await;
            assert_eq!((s, body.contains("resource_not_found_exception")), (404, true), "{who} {m} {uri}: {body}");
        }
        // Its opener, and `monitor` for the status it may read, are told there's no room.
        for (who, uri) in [("owner", format!("/_async_search/{a}")), ("owner", format!("/_async_search/status/{a}")), ("monu", format!("/_async_search/status/{a}"))] {
            let (s, body) = call("GET", &uri, "", who).await;
            assert_eq!((s, body.contains("circuit_breaking_exception")), (429, true), "{who} {uri}: {body}");
        }
        // `cancel_task` deletes one as it is.
        assert_eq!(call("DELETE", &format!("/_async_search/{b}"), "", "cancu").await.0, 200);
        assert_eq!((budget.used(), c.xpack.results.is_deferred(a, Kind::Search, now), c.xpack.results.is_deferred(b, Kind::Search, now)), (used, true, false));
        // With room again it still isn't read back for anyone else: only for its opener.
        let budget = limit("null").await;
        for (who, m, uri) in &others[..2] {
            assert_eq!(call(m, uri, "", who).await.0, 404, "{who} {m} {uri}");
        }
        assert_eq!((budget.used(), c.xpack.results.is_deferred(a, Kind::Search, now)), (used, true));
        let (s, body) = call("GET", &format!("/_async_search/{a}"), "", "owner").await;
        assert_eq!(s, 200, "{body}");
        assert!(budget.used() > used && !c.xpack.results.is_deferred(a, Kind::Search, now));
    }

    use super::*;
    use crate::obj;

    fn entry(kind: Kind, exp: i64) -> Entry {
        Entry { kind, response: obj! { "a" => 1 }, start_ms: 0, expiration_ms: exp, bytes: 0, extra: Value::Null, owner: None }
    }

    /// A cluster-state store whose saves wait while `held` is set, counting the saves waiting.
    struct HeldSaves {
        inner: crate::cluster::MemoryStore,
        held: tokio::sync::watch::Receiver<bool>,
        waiting: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    #[async_trait::async_trait]
    impl crate::cluster::MetaStore for HeldSaves {
        async fn load(&self) -> anyhow::Result<Option<bytes::Bytes>> {
            crate::cluster::MetaStore::load(&self.inner).await
        }
        async fn save(&self, version: u64, state: bytes::Bytes) -> anyhow::Result<()> {
            if *self.held.borrow() {
                self.waiting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = self.held.clone().wait_for(|h| !*h).await;
                self.waiting.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }
            crate::cluster::MetaStore::save(&self.inner, version, state).await
        }
    }

    async fn stored(c: &crate::Cluster) -> String {
        let _ = crate::rest::handle(c, crate::EsRequest::new("POST", "/.async-search/_refresh")).await;
        let r = crate::rest::handle(c, crate::EsRequest::new("GET", "/.async-search/_count")).await;
        crate::json::parse(&r.body).ok().flatten().and_then(|v| v.get("count").map(|n| n.to_json())).unwrap_or_else(|| format!("{} {}", r.status, String::from_utf8_lossy(&r.body)))
    }

    /// A request whose async result change another request's save took waits for that save
    /// (it's never acknowledged before its result is stored): the first save takes both
    /// changes and is held creating `.async-search`; the second, polled once, doesn't finish.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_whose_change_another_save_took_waits_for_it() {
        use futures::FutureExt;
        use std::sync::atomic::Ordering;
        let (held, rx) = tokio::sync::watch::channel(false);
        let waiting = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let cfg = crate::cluster::ClusterConfig { unsealed_secrets: true, ..crate::cluster::ClusterConfig::new("held") };
        let store = HeldSaves { inner: crate::cluster::MemoryStore::new(), held: rx, waiting: waiting.clone() };
        let c = std::sync::Arc::new(crate::Cluster::open(cfg, std::sync::Arc::new(store)).await.unwrap());
        c.xpack.results.track_changes();
        let now = crate::time::now_millis();
        c.xpack.results.put("a".into(), entry(Kind::Eql, now + 3_600_000), now).unwrap();
        c.xpack.results.put("b".into(), entry(Kind::Eql, now + 3_600_000), now).unwrap();
        held.send_replace(true);
        let c1 = c.clone();
        let first = tokio::spawn(async move { c1.sync_async_results().await });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while waiting.load(Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline, "the first save started");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(c.sync_async_results().now_or_never().is_none(), "finished while another save held its change unwritten");
        held.send_replace(false);
        first.await.unwrap().unwrap();
        c.sync_async_results().await.unwrap();
        assert_eq!(stored(&c).await, "2");
    }

    #[test]
    fn put_get_expire_remove() {
        let r = Results::default();
        r.put("a".into(), entry(Kind::Search, 100), 0).unwrap();
        assert!(r.get("a", Kind::Search, 50).is_some());
        assert!(r.get("a", Kind::Esql, 50).is_none());
        assert!(r.get("a", Kind::Search, 100).is_none());
        r.put("b".into(), entry(Kind::Sql, 100), 0).unwrap();
        assert!(!r.remove("b", Kind::Search));
        assert!(r.remove("b", Kind::Sql));
        assert!(r.is_empty());
    }

    #[test]
    fn a_result_restored_without_room_stays_stored_and_comes_back_when_asked() {
        let budget = search_aggs::memory::MemoryBudget::new(64);
        let r = Results::default();
        r.charge_to(budget.clone());
        r.track_changes();
        r.restore("a".into(), entry(Kind::Esql, 100), 0);
        // No room: not in memory, not charged, and its stored copy isn't deleted.
        assert!(r.get("a", Kind::Esql, 1).is_none());
        assert!(r.is_deferred("a", Kind::Esql, 1));
        assert_eq!(budget.used(), 0);
        assert!(r.take_changes(1).is_empty(), "nothing to write or delete");
        assert!(r.admit("a", entry(Kind::Esql, 100), 1).is_err(), "still no room");
        budget.set_limit(1 << 20);
        let e = r.admit("a", entry(Kind::Esql, 100), 2).unwrap().unwrap();
        assert_eq!(e.kind, Kind::Esql);
        // A second get that read it too charges nothing more.
        assert!(r.admit("a", entry(Kind::Esql, 100), 2).unwrap().is_some());
        assert_eq!(budget.used() as usize, e.bytes);
        assert!(r.get("a", Kind::Esql, 3).is_some());
        assert_eq!(budget.used() as usize, e.bytes);
        // Expired, it goes for good.
        r.sweep(100);
        assert_eq!(budget.used(), 0);
        assert!(r.take_changes(100).iter().any(|(id, e)| id == "a" && e.is_none()));
    }

    #[test]
    fn bounded() {
        // A breaker with room for the store's entries and no more: a put that pushes one out
        // reuses its charge.
        let one = entry_bytes(&entry(Kind::Search, 1000));
        let budget = search_aggs::memory::MemoryBudget::new((MAX_ENTRIES * one + one / 2) as u64);
        let r = Results::default();
        r.charge_to(budget.clone());
        for i in 0..(MAX_ENTRIES + 10) {
            r.put(format!("{i}"), entry(Kind::Search, 1000 + i as i64), 0).unwrap();
        }
        assert_eq!(r.len(), MAX_ENTRIES);
        assert_eq!(budget.used() as usize, MAX_ENTRIES * one);
        assert!(r.get("0", Kind::Search, 1).is_none());
        assert!(r.get(&format!("{}", MAX_ENTRIES + 9), Kind::Search, 1).is_some());
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn changes_are_noted_only_when_tracked() {
        let r = Results::default();
        r.put("a".into(), entry(Kind::Search, 100), 0).unwrap();
        assert!(!r.has_changes(), "in memory nothing is noted");
        assert!(r.take_changes(0).is_empty());
        r.track_changes();
        r.put("b".into(), entry(Kind::Eql, 100), 0).unwrap();
        r.set_expiry("a", 100); // the expiry it has: no change
        assert!(r.has_changes());
        let c = r.take_changes(0);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, "b");
        assert_eq!(c[0].1.as_ref().map(|e| e.kind), Some(Kind::Eql));
        assert!(r.has_changes(), "taken, not written yet");
        r.written();
        assert!(!r.has_changes());
        r.set_expiry("a", 200);
        assert!(r.remove("b", Kind::Eql));
        let c = r.take_changes(0);
        assert_eq!(c.iter().map(|(id, e)| (id.as_str(), e.as_ref().map(|e| e.expiration_ms))).collect::<Vec<_>>(), vec![("a", Some(200)), ("b", None)]);
        // Expired entries are noted as removed; a failed write is noted again.
        r.put("c".into(), entry(Kind::Sql, 10), 0).unwrap();
        let _ = r.take_changes(0);
        let c = r.take_changes(20);
        assert_eq!(c.iter().map(|(id, e)| (id.as_str(), e.is_some())).collect::<Vec<_>>(), vec![("c", false)]);
        r.note_changed(["c".to_string()]);
        assert!(r.has_changes());
        assert_eq!(r.take_changes(20).len(), 1);
        r.written();
        // Restored entries aren't changes, unless they expired meanwhile.
        r.restore("d".into(), entry(Kind::SqlCursor, 100), 30);
        assert!(!r.has_changes());
        assert!(r.get("d", Kind::SqlCursor, 30).is_some());
        r.restore("e".into(), entry(Kind::Esql, 25), 30);
        assert!(r.get("e", Kind::Esql, 30).is_none());
        assert_eq!(r.take_changes(30).iter().map(|(id, e)| (id.as_str(), e.is_some())).collect::<Vec<_>>(), vec![("e", false)]);
        r.note_all();
        assert_eq!(r.take_changes(30).iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["a", "d"]);
    }

    #[test]
    fn async_ids() {
        let id = async_id("W6qZ2sOTRAub1GCZ-RsTIg");
        assert!(check_id(&id).is_ok());
        check_id("FklOZ0dOakZhUV9xQlBvRURvZ3B0WGccVzZxWjJzT1RSQXViMUdDWi1Sc1RJZzoxNTY2NA==").unwrap();
        let e = check_id("abc").unwrap_err();
        assert_eq!(e.reason(), "invalid id: [abc]");
        assert_eq!(e.to_value(false).get("caused_by").and_then(|c| c.get("reason")).and_then(Value::as_str), Some("tried to read: 105 bytes but only 1 remaining"));
    }
}

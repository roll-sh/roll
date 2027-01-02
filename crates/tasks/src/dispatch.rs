//! Workers: find due messages, lease them, deliver them, and record the outcome.
//!
//! Lanes (due-index partitions) are spread over live workers by rendezvous hashing on their
//! heartbeats, so adding or removing a worker moves only its share. Claims are compare-and-set
//! with a lease: if a worker dies mid-delivery, the lease lapses and another worker retries.
//! Delivery is therefore at least once; receivers dedupe on `webhook-id`. A worker that stops
//! while a request is out leaves it the same way, marked as cut ([`drain`]): the next request
//! doesn't go out before the first one's timeout is over; for a timeout over five minutes, its
//! lease as after a crash, if that's sooner.

use crate::engine::Tasks;
use crate::flow::{self, Acquire};
use crate::model::*;
use crate::store::{self, Expect};
use crate::workflow::Turn;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore, watch};
use tokio::task::{AbortHandle, JoinSet};
use tracing::{debug, info, warn};

pub(crate) struct Inflight {
    pub msg: Option<Arc<Mutex<Message>>>,
    pub slots: Vec<String>,
    pub abort: Option<AbortHandle>,
    /// The delivery repeats a call a drain cut short.
    pub repeat: bool,
    /// The request, once it went out.
    pub call: Option<Call>,
}

/// A request that went out. Whoever got it may work on it until `ends`, its timeout, even when
/// nobody here waits for the answer any more.
#[derive(Clone, Copy)]
pub(crate) struct Call {
    at: Ms,
    ends: Ms,
    /// It was answered or failed: nobody works on it any more.
    over: bool,
}

/// A cut call with a timeout up to this isn't sent again before it's over.
const WAITS_FOR_ALL: Ms = 5 * 60_000;

impl Call {
    /// When it may be sent again, for a message whose lease ends at `lease`.
    fn again(&self, lease: Ms) -> Ms {
        match self.over {
            // Its outcome didn't get written, but nothing overlaps with a repeat any more.
            true => now_ms(),
            false if self.ends - self.at <= WAITS_FOR_ALL => self.ends,
            false => self.ends.min(lease),
        }
    }
}

/// Note that a message's request goes out now. False when a drain took the message meanwhile:
/// it's handed back already, so this request must not go out.
pub(crate) fn calling(t: &Tasks, id: &str, timeout_ms: i64, bytes: usize) -> bool {
    let repeat = {
        let mut inflight = t.inflight.lock().unwrap();
        let Some(i) = inflight.get_mut(id) else { return false };
        let at = now_ms();
        i.call = Some(Call { at, ends: at + timeout_ms, over: false });
        i.repeat
    };
    t.count(|u| {
        // The cut call was counted, and it's roll's doing that there's a second one.
        u.deliveries += u64::from(!repeat);
        u.bytes_out += bytes as u64;
    });
    true
}

/// Note that a message's call is over, whatever came of it.
pub(crate) fn called(t: &Tasks, id: &str) {
    if let Some(call) = t.inflight.lock().unwrap().get_mut(id).and_then(|i| i.call.as_mut()) {
        call.over = true;
    }
}

/// How a delivery went.
pub(crate) enum Done {
    Ok(Outcome),
    /// Another invocation is still being published; hand back without charging an attempt.
    Deferred(Ms),
    Failed {
        outcome: Outcome,
        /// Server-requested delay (`Retry-After`).
        after_ms: Option<Ms>,
        retryable: bool,
    },
    /// Nothing left to do (stale tick, finished run …).
    Skip(String),
}

// --- HTTP client ---

/// What a request whose redirect leads to a private address fails with: never what is there.
pub(crate) const LED_INSIDE: &str = "It redirected to a private address, which Tasks doesn't call";
/// What one to a private address kept from before they were refused fails with.
pub(crate) const PRIVATE: &str = "This is a private address, which Tasks doesn't call";

/// At most five redirects. Where private addresses are refused, each one is looked at like the
/// address somebody gave: one written out never reaches the resolver.
fn redirects(block_private: bool) -> Policy {
    let limited = Policy::limited(5);
    if !block_private {
        return limited;
    }
    Policy::custom(move |hop| if crate::engine::private(hop.url()) { hop.error(LED_INSIDE) } else { limited.redirect(hop) })
}

/// Whether an address that was let in once isn't any more.
pub(crate) fn refused(t: &Tasks, url: &str) -> bool {
    t.config.block_private_urls && crate::engine::check_url(url, true).is_err()
}

/// What went wrong. Of a redirect reqwest's own words say only that there was one.
pub(crate) fn why(e: &reqwest::Error) -> String {
    if e.is_redirect() { root_cause(e) } else { e.to_string() }
}

pub(crate) fn client(config: &crate::engine::Config) -> anyhow::Result<reqwest::Client> {
    Ok(client_builder(config).build()?)
}

fn client_builder(config: &crate::engine::Config) -> reqwest::ClientBuilder {
    let mut b = reqwest::Client::builder()
        .user_agent(&config.user_agent)
        .redirect(redirects(config.block_private_urls))
        // Keep connections to endpoints open between deliveries: a new TLS handshake sends
        // more bytes (billed egress) than a typical message.
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10));
    if config.block_private_urls {
        // A proxy would look the name up itself.
        b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
    }
    b
}

// --- the worker loop ---

pub struct Worker {
    stop: watch::Sender<bool>,
    join: tokio::task::JoinHandle<()>,
}

impl Worker {
    /// Stop taking work, let deliveries in flight finish (up to `drain_ms`), hand the rest back.
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.join.await;
    }

    /// Stop abruptly, as if the process died: leases are left to lapse.
    pub fn kill(self) {
        self.join.abort();
    }
}

pub fn start(t: Arc<Tasks>) -> Worker {
    let (stop, rx) = watch::channel(false);
    // Everything a worker writes is redone if lost (at worst as a redelivery), so it never waits
    // for durability.
    let join = tokio::spawn(store::relaxed(run(t, rx)));
    Worker { stop, join }
}

fn owner<'a>(lane: &str, nodes: &'a [Node]) -> Option<&'a str> {
    nodes
        .iter()
        .max_by_key(|n| {
            let mut h: u64 = 0xcbf29ce484222325;
            for b in n.id.bytes().chain(*b"|").chain(lane.bytes()) {
                h ^= b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            // murmur3 fmix64: FNV alone barely separates short, similar keys.
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 33;
            h = h.wrapping_mul(0xc4ceb9fe1a85ec53);
            h ^ (h >> 33)
        })
        .map(|n| n.id.as_str())
}

async fn run(t: Arc<Tasks>, mut stop: watch::Receiver<bool>) {
    let started_at = now_ms();
    let sem = Arc::new(Semaphore::new(t.config.max_inflight));
    let mut lanes: HashMap<String, Ms> = HashMap::new();
    let mut set: JoinSet<()> = JoinSet::new();
    let mut next_heartbeat = 0;
    let mut next_sweep = now_ms() + 5_000;
    info!(node = %t.config.node_id, "worker started");
    loop {
        if *stop.borrow() {
            break;
        }
        while set.try_join_next().is_some() {}
        let now = now_ms();
        if now >= next_heartbeat {
            match heartbeat(&t, started_at, lanes.len()).await {
                Ok(owned) => {
                    lanes.retain(|l, _| owned.contains(l));
                    for l in owned {
                        lanes.entry(l).or_insert(now);
                    }
                }
                Err(e) => warn!(error = %e, "heartbeat failed"),
            }
            next_heartbeat = now + t.config.heartbeat_ms;
            if now >= next_sweep {
                next_sweep = now + 60_000;
                match t.store.sweep(now).await {
                    Ok(n) if n > 0 => debug!(n, "swept expired records"),
                    Err(e) => warn!(error = %e, "sweep failed"),
                    _ => {}
                }
            }
        }
        {
            let mut hints = t.hints.lock().unwrap();
            for (lane, at) in hints.drain() {
                if let Some(next) = lanes.get_mut(&lane) {
                    *next = (*next).min(at);
                }
            }
        }

        let mut order: Vec<(String, Ms)> = lanes.iter().filter(|(_, n)| **n <= now).map(|(l, n)| (l.clone(), *n)).collect();
        order.sort_by_key(|(_, n)| *n);
        // (Each function has a queue, and they're looked through even when nothing comes.)
        let mut turn = Turn::begins();
        for (lane, _) in order {
            turn.rest().await;
            if sem.available_permits() == 0 {
                break;
            }
            let next = poll_lane(&t, &lane, &sem, &mut set).await.unwrap_or_else(|e| {
                warn!(lane, error = %e, "poll failed");
                now_ms() + t.config.poll_ms
            });
            lanes.insert(lane, next);
        }

        let wake_at = lanes.values().copied().min().unwrap_or(i64::MAX).min(next_heartbeat);
        let sleep = (wake_at - now_ms()).clamp(1, t.config.poll_ms.max(1)) as u64;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(sleep)) => {}
            _ = t.wake.notified() => {}
            _ = stop.changed() => {}
        }
    }
    drain(&t, set).await;
}

/// Poll one lane; returns when to poll it next.
async fn poll_lane(t: &Arc<Tasks>, lane: &str, sem: &Arc<Semaphore>, set: &mut JoinSet<()>) -> anyhow::Result<Ms> {
    let now = now_ms();
    let idle = now + t.config.poll_ms;
    let mut limit = t.config.batch.min(sem.available_permits());
    if let Some(rest) = lane.strip_prefix("q:") {
        let name = rest.rsplit_once(':').map(|(n, _)| n).unwrap_or(rest);
        let Some(q) = t.queue_cached(name) else { return Ok(idle) };
        if q.paused {
            return Ok(idle);
        }
        if let Some(p) = q.parallelism {
            let busy = flow::slot_holders(t, &format!("q:{name}")).await?;
            let free = (p as usize).saturating_sub(busy);
            if free == 0 {
                return Ok(idle);
            }
            limit = limit.min(free);
        }
        if let Some(rate) = q.rate {
            let at = flow::next_free(t, &format!("q:{name}"), rate).await?;
            if at > now {
                return Ok(at.min(idle));
            }
            limit = limit.min(rate.limit as usize);
        }
    }
    if limit == 0 {
        return Ok(now + 10);
    }
    let due = t.store.msg_due(lane, now, limit).await?;
    let mut spawned = 0;
    for id in &due.ids {
        {
            let mut inflight = t.inflight.lock().unwrap();
            if inflight.contains_key(id) {
                continue;
            }
            inflight.insert(id.clone(), Inflight { msg: None, slots: vec![], abort: None, repeat: false, call: None });
        }
        let Ok(permit) = sem.clone().try_acquire_owned() else {
            t.inflight.lock().unwrap().remove(id);
            break;
        };
        let (t2, id2) = (t.clone(), id.clone());
        let abort = set.spawn(store::relaxed(async move {
            if let Err(e) = process(&t2, &id2).await {
                warn!(message = id2, error = %e, "processing failed");
            }
            t2.inflight.lock().unwrap().remove(&id2);
            drop(permit);
        }));
        if let Some(i) = t.inflight.lock().unwrap().get_mut(id) {
            i.abort = Some(abort);
        }
        spawned += 1;
    }
    Ok(if due.ids.len() >= limit && spawned > 0 {
        now
    } else if due.ids.len() >= limit {
        now + 20
    } else {
        due.next_at.map(|n| n.min(idle)).unwrap_or(idle)
    })
}

async fn heartbeat(t: &Tasks, started_at: Ms, lanes: usize) -> anyhow::Result<Vec<String>> {
    let now = now_ms();
    let inflight = t.inflight.lock().unwrap().len();
    if t.config.emf_metrics {
        // Share of delivery slots in use: what the ECS service scales on.
        let saturation = 100.0 * inflight as f64 / t.config.max_inflight.max(1) as f64;
        println!(
            "{}",
            json!({
                "_aws": {
                    "Timestamp": now,
                    "CloudWatchMetrics": [{
                        "Namespace": "roll/tasks",
                        "Dimensions": [["Service"]],
                        "Metrics": [{ "Name": "Saturation", "Unit": "Percent" }],
                    }],
                },
                "Service": "worker",
                "Saturation": saturation,
                "Inflight": inflight,
                "Lanes": lanes,
            })
        );
    }
    let me = Node { id: t.config.node_id.clone(), seen_at: now, started_at, inflight, lanes };
    store::put_doc(&*t.store, crate::engine::KIND_NODE, &me.id, &me, Expect::Any).await?;
    let all: Vec<Node> = store::list_docs(&*t.store, crate::engine::KIND_NODE).await?;
    let mut live = Vec::new();
    for n in all {
        if n.seen_at > now - t.config.node_ttl_ms {
            live.push(n);
        } else if n.seen_at < now - 10 * t.config.node_ttl_ms {
            let _ = t.store.doc_delete(crate::engine::KIND_NODE, &n.id).await;
        }
    }
    if !live.iter().any(|n| n.id == me.id) {
        live.push(me);
    }
    live.sort_by(|a, b| a.id.cmp(&b.id));
    t.refresh().await?;
    t.cache.write().unwrap().nodes = live.clone();

    let mut all_lanes: Vec<String> = (0..t.store.shards()).map(|s| format!("s{s}")).collect();
    for q in t.cache.read().unwrap().queues.values() {
        all_lanes.extend(q.push_lanes());
    }
    let owned = all_lanes.into_iter().filter(|l| owner(l, &live) == Some(t.config.node_id.as_str())).collect();

    extend_leases(t).await;
    if let Err(e) = t.flush_usage().await {
        warn!(error = %e, "usage flush failed");
    }
    Ok(owned)
}

/// Keep leases of long deliveries alive.
async fn extend_leases(t: &Tasks) {
    let cells: Vec<(Arc<Mutex<Message>>, Vec<String>)> = t
        .inflight
        .lock()
        .unwrap()
        .values()
        .filter_map(|i| i.msg.clone().map(|m| (m, i.slots.clone())))
        .collect();
    let now = now_ms();
    for (cell, slots) in cells {
        let mut c = cell.lock().await;
        if c.state != MsgState::Active || c.due_at - now > t.config.lease_ms / 2 + t.config.heartbeat_ms {
            continue;
        }
        let v = c.version;
        let mut next = c.clone();
        next.due_at = now + t.config.lease_ms + t.config.heartbeat_ms;
        if let Ok(true) = t.store.msg_update(&next, v).await {
            next.version = v + 1;
            *c = next;
            for s in &slots {
                let _ = flow::extend(t, s, &c.id, c.due_at).await;
            }
        }
    }
}

async fn drain(t: &Arc<Tasks>, mut set: JoinSet<()>) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(t.config.drain_ms.max(0) as u64);
    let pending = set.len();
    if pending > 0 {
        info!(pending, "draining deliveries");
    }
    while !set.is_empty() {
        match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    // Whatever is still running goes to another worker: at once when its request never went out.
    // One that did may still be worked on where it was sent, so it stays claimed, as after a
    // crash, until its timeout is over. It keeps its places (flow control, its group) until then.
    // One canceled while its call runs keeps them in flow control too.
    let left: Vec<(String, Inflight)> = t.inflight.lock().unwrap().drain().collect();
    set.abort_all();
    for (id, inf) in left {
        let mut held_until = None;
        if let Some(cell) = inf.msg {
            let mut c = cell.lock().await;
            if c.state == MsgState::Active {
                if let Some(call) = inf.call {
                    match cut(t, c.clone(), call).await {
                        Ok(until) => held_until = until,
                        Err(e) => {
                            warn!(message = id, error = %e, "handing back failed; its lease has to run out");
                            continue;
                        }
                    }
                } else {
                    let v = c.version;
                    c.lease = None;
                    c.state = MsgState::Pending;
                    c.attempts = c.attempts.saturating_sub(1);
                    c.due_at = now_ms();
                    let _ = t.store.msg_update(&c, v).await;
                }
            }
        }
        for s in inf.slots {
            let _ = match held_until {
                Some(until) => flow::extend(t, &s, &id, until).await,
                None => flow::release(t, &s, &id).await.map(|_| ()),
            };
        }
    }
    let _ = t.flush_usage().await;
    let _ = t.store.doc_delete(crate::engine::KIND_NODE, &t.config.node_id).await;
    info!(node = %t.config.node_id, "worker stopped");
}

/// Mark a message's call as cut: until when it keeps its places. `None` when its outcome is
/// written already, or it was canceled and the call is over: nothing waits for it.
async fn cut(t: &Tasks, mut c: Message, call: Call) -> anyhow::Result<Option<Ms>> {
    loop {
        let mut next = c.clone();
        next.lease = None;
        next.cut.push(c.attempts);
        next.due_at = call.again(c.due_at);
        if t.store.msg_update(&next, c.version).await? {
            if next.state == MsgState::Active {
                log_cut(t, &next, call).await;
            }
            return Ok(Some(next.due_at));
        }
        // Written meanwhile: its lease, its outcome, or that it's canceled, which stops no call.
        match t.store.msg_get(&c.id).await? {
            Some(m) if m.attempts == c.attempts && (m.state == MsgState::Active || (m.state == MsgState::Canceled && !call.over)) => c = m,
            _ => return Ok(None),
        }
    }
}

/// A cut call in the message's log. It isn't a failure: nothing counts it as one.
async fn log_cut(t: &Tasks, c: &Message, call: Call) {
    let attempt = Attempt {
        message_id: c.id.clone(),
        n: c.attempts,
        at: call.at,
        duration_ms: now_ms() - call.at,
        status: None,
        error: Some("roll moved to another server during this call, so it's sent again".into()),
        response: None,
        next_at: Some(c.due_at),
        cut: true,
    };
    if let Err(e) = t.store.attempt_add(&attempt).await {
        warn!(error = %e, "attempt log failed");
    }
}

// --- one message ---

/// How long an invocation waits for its run to appear before it counts as an orphan.
const ORPHAN_GRACE_MS: Ms = 30_000;

pub(crate) async fn process(t: &Arc<Tasks>, id: &str) -> anyhow::Result<()> {
    let Some(m) = t.store.msg_get(id).await? else { return Ok(()) };
    let now = now_ms();
    if !matches!(m.state, MsgState::Pending | MsgState::Active) || m.due_at > now || m.target == Target::Pull {
        return Ok(());
    }
    let v = m.version;
    let repeat = m.repeats();
    let mut c = m;
    c.state = MsgState::Active;
    c.attempts += 1;
    c.lease = Some(crate::ids::ulid());
    // Short requests are covered by the first lease; longer ones get it extended by heartbeats.
    c.due_at = now + t.config.lease_ms.max(c.timeout_ms.min(t.config.lease_ms * 4) + t.config.lease_ms / 2);
    c.updated_at = now;
    if !t.store.msg_update(&c, v).await? {
        return Ok(());
    }
    c.version = v + 1;
    let cell = Arc::new(Mutex::new(c.clone()));
    if let Some(i) = t.inflight.lock().unwrap().get_mut(id) {
        i.msg = Some(cell.clone());
        i.repeat = repeat;
    }

    // A run is written just after its invocation (so a crash leaves an orphan message, never a
    // run nobody calls); a fresh invocation may get here first. Give the run a moment.
    if let Target::Run { run_id } = &c.target
        && now - c.created_at < ORPHAN_GRACE_MS
        && t.store.run_get(run_id).await?.is_none()
    {
        return park(t, &cell, (50i64 << c.deferrals.min(6)).min(2_000)).await;
    }

    if let Some(g) = &c.group
        && t.store.msg_group_head(g).await?.as_deref() != Some(id)
    {
        // Not this message's turn; the one ahead wakes it when it finishes.
        let wait = (5_000i64 << c.deferrals.min(6)).min(t.config.max_park_ms.max(5_000) * 5);
        return park(t, &cell, wait).await;
    }

    let mut held = Vec::new();
    if let Some(wait) = acquire_flow(t, &c, &mut held).await? {
        release_slots(t, id, &held).await;
        return park(t, &cell, wait).await;
    }
    if let Some(i) = t.inflight.lock().unwrap().get_mut(id) {
        i.slots = held.clone();
    }

    let done = match &c.target {
        Target::Http { url, method, headers } => Ok(deliver_http(t, &c, url, method, headers).await),
        Target::Tick { .. } => crate::schedules::fire(t, &c).await,
        Target::Run { .. } => crate::workflow::invoke(t, &cell).await,
        Target::Timer { .. } => crate::workflow::timer(t, &c).await,
        Target::Flush { .. } => crate::workflow::flush(t, &c).await,
        Target::Pull => Ok(Done::Skip("pull".into())),
    };
    called(t, id);
    let done = done.unwrap_or_else(|e| Done::Failed {
        outcome: Outcome { at: now_ms(), error: Some(format!("{e:#}")), ..Default::default() },
        after_ms: None,
        retryable: true,
    });
    let result = finish(t, &cell, done).await;
    release_slots(t, id, &held).await;
    if let Some(i) = t.inflight.lock().unwrap().get_mut(id) {
        i.slots.clear();
    }
    result
}

/// The limits on how many run at once that a message comes under, by their slots' names.
fn slots_of(c: &Message, queue: Option<&Queue>) -> Vec<(String, u32)> {
    let queue = queue.and_then(|q| Some((format!("q:{}", q.name), q.parallelism?)));
    queue.into_iter().chain(c.flows.iter().filter_map(|f| Some((format!("f:{}", f.key), f.parallelism?)))).collect()
}

/// For a message that waits only for calls a drain cut ([`drain`]): when the first of them is sent
/// again. Nothing before that lets it go.
pub(crate) async fn held_until(t: &Tasks, m: &Message) -> anyhow::Result<Option<Ms>> {
    // Turned away, or due and not even tried, as in a queue whose places are all taken. Any other has a time of its own.
    if m.state != MsgState::Pending || (m.deferrals == 0 && m.due_at > now_ms()) {
        return Ok(None);
    }
    let mut ahead = Vec::new();
    if let Some(g) = &m.group {
        ahead.extend(t.store.msg_group_head(g).await?.filter(|head| *head != m.id));
    }
    if ahead.is_empty() {
        let queue = m.queue.as_deref().and_then(|q| t.queue_cached(q));
        for (name, limit) in slots_of(m, queue.as_ref()) {
            let holders = flow::holders(t, &name).await?;
            if holders.len() >= limit as usize && !holders.contains(&m.id) {
                ahead = holders;
                break;
            }
        }
    }
    // One that wasn't cut can end any moment.
    let mut until = None;
    for id in ahead.iter().take(100) {
        match t.store.msg_get(id).await? {
            // Canceled meanwhile, it still has its place: the call it cut may go on until then.
            Some(b) if b.repeats() && b.state != MsgState::Pending => until = Some(until.map_or(b.due_at, |u: Ms| u.min(b.due_at))),
            _ => return Ok(None),
        }
    }
    Ok(until)
}

/// Take every flow-control slot and rate unit the message needs. `Some(wait)`: try again later.
async fn acquire_flow(t: &Tasks, c: &Message, held: &mut Vec<String>) -> anyhow::Result<Option<Ms>> {
    let queue = c.queue.as_deref().and_then(|q| t.queue_cached(q));
    let slots = slots_of(c, queue.as_ref());
    let mut rates: Vec<(String, Rate)> = Vec::new();
    if let Some(q) = &queue
        && let Some(r) = q.rate
    {
        rates.push((format!("q:{}", q.name), r));
    }
    for f in &c.flows {
        if let Some(r) = f.rate {
            rates.push((format!("f:{}", f.key), r));
        }
    }
    let park_full = t.config.max_park_ms;
    for (name, limit) in slots {
        match flow::acquire(t, &name, limit, &c.id, c.due_at).await? {
            Acquire::Granted => held.push(name),
            Acquire::Full => return Ok(Some(park_full)),
        }
    }
    for (name, rate) in rates {
        let wait = flow::take(t, &name, rate).await?;
        if wait > 0 {
            return Ok(Some(wait));
        }
    }
    Ok(None)
}

async fn release_slots(t: &Tasks, id: &str, held: &[String]) {
    for name in held {
        match flow::release(t, name, id).await {
            Ok(Some(next)) => t.wake_message(&next).await,
            Ok(None) => {}
            Err(e) => warn!(slot = name, error = %e, "slot release failed"),
        }
        if let Some(q) = name.strip_prefix("q:")
            && let Some(queue) = t.queue_cached(q)
        {
            for lane in queue.push_lanes() {
                t.nudge_lane(&lane, now_ms());
            }
        }
    }
}

/// Hand a claimed message back without counting the attempt.
async fn park(t: &Tasks, cell: &Arc<Mutex<Message>>, wait_ms: Ms) -> anyhow::Result<()> {
    let mut c = cell.lock().await;
    let v = c.version;
    let mut next = c.clone();
    let now = now_ms();
    next.state = MsgState::Pending;
    next.attempts = next.attempts.saturating_sub(1);
    next.lease = None;
    next.deferrals += 1;
    next.due_at = now + wait_ms.max(1);
    next.updated_at = now;
    if t.store.msg_update(&next, v).await? {
        next.version = v + 1;
        *c = next;
    }
    Ok(())
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Ms> {
    let v = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(s) = v.parse::<f64>() {
        return Some((s * 1000.0) as i64);
    }
    let at = chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp_millis();
    Some((at - now_ms()).max(0))
}

async fn read_limited(mut resp: reqwest::Response, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let room = max.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() >= max {
            break;
        }
    }
    out
}

pub(crate) fn text_or_base64(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => format!("base64:{}", B64.encode(b)),
    }
}

async fn deliver_http(t: &Tasks, c: &Message, url: &str, method: &str, headers: &[(String, String)]) -> Done {
    if refused(t, url) {
        return Done::Failed {
            outcome: Outcome { at: now_ms(), error: Some(PRIVATE.into()), ..Default::default() },
            after_ms: None,
            retryable: false,
        };
    }
    let body = match t.store.msg_body(&c.id).await {
        Ok(b) => b.unwrap_or_default(),
        Err(e) => {
            return Done::Failed {
                outcome: Outcome { at: now_ms(), error: Some(format!("reading body: {e}")), ..Default::default() },
                after_ms: None,
                retryable: true,
            };
        }
    };
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::POST);
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    let mut h = HeaderMap::new();
    for (k, v) in headers {
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(k.as_str()), HeaderValue::try_from(v.as_str())) {
            h.append(k, v);
        }
    }
    // Ours replace any the publisher set, so receivers can trust them.
    let mut set = |k: &str, v: &str| {
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(k), HeaderValue::try_from(v)) {
            h.insert(k, v);
        }
    };
    if let Some(ct) = &c.content_type {
        set("content-type", ct);
    }
    for (k, v) in t.sign_headers(&c.id, &body) {
        set(&k, &v);
    }
    set("roll-message-id", &c.id);
    set("roll-retried", &c.attempts.saturating_sub(1).to_string());
    // A call roll cut uses up no retry, but it's one more: `roll-retried` never goes above this.
    set("roll-retries", &(c.retries + c.cut.len() as u32).to_string());
    for (k, v) in [("roll-queue", &c.queue), ("roll-topic", &c.topic), ("roll-schedule-id", &c.schedule_id), ("roll-label", &c.label)] {
        if let Some(v) = v {
            set(k, v);
        }
    }
    let timeout_ms = c.timeout_ms.max(1);
    let req = t.http.request(method, url).timeout(Duration::from_millis(timeout_ms as u64)).headers(h);
    if !calling(t, &c.id, timeout_ms, body.len()) {
        return Done::Deferred(0);
    }
    let started = std::time::Instant::now();
    let at = now_ms();
    match req.body(body).send().await {
        Ok(resp) => {
            let status = resp.status();
            let after = retry_after(resp.headers());
            let non_retryable = status.as_u16() == 489 || resp.headers().contains_key("roll-non-retryable");
            let bytes = read_limited(resp, t.config.response_max_bytes).await;
            let outcome = Outcome {
                at,
                status: Some(status.as_u16()),
                error: None,
                body: (!bytes.is_empty()).then(|| text_or_base64(&bytes)),
                duration_ms: started.elapsed().as_millis() as i64,
            };
            if status.is_success() {
                Done::Ok(outcome)
            } else {
                Done::Failed { outcome, after_ms: after, retryable: !non_retryable }
            }
        }
        Err(e) => {
            let error = if e.is_timeout() {
                format!("timed out after {}ms", c.timeout_ms)
            } else if e.is_connect() {
                format!("connection failed: {}", root_cause(&e))
            } else {
                root_cause(&e)
            };
            Done::Failed {
                outcome: Outcome { at, error: Some(error), duration_ms: started.elapsed().as_millis() as i64, ..Default::default() },
                after_ms: None,
                retryable: true,
            }
        }
    }
}

fn root_cause(e: &dyn std::error::Error) -> String {
    let mut cur = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

/// Record a delivery's outcome: delivered, retry later, or dead-letter.
async fn finish(t: &Arc<Tasks>, cell: &Arc<Mutex<Message>>, done: Done) -> anyhow::Result<()> {
    let mut c = cell.lock().await;
    let v = c.version;
    let now = now_ms();
    let mut next = c.clone();
    next.lease = None;
    next.updated_at = now;
    next.deferrals = 0;
    let (outcome, log) = match done {
        Done::Deferred(wait_ms) => {
            next.state = MsgState::Pending;
            next.attempts = next.attempts.saturating_sub(1);
            next.deferrals = c.deferrals + 1;
            next.due_at = now + wait_ms.max(1);
            (c.last.clone(), false)
        }
        Done::Ok(o) => {
            next.state = MsgState::Delivered;
            next.expires_at = Some(now + t.config.retention_ms);
            next.reason = None;
            (Some(o), true)
        }
        Done::Skip(reason) => {
            next.state = MsgState::Delivered;
            next.expires_at = Some(now + t.config.retention_ms);
            next.reason = Some(reason);
            (None, false)
        }
        Done::Failed { outcome, after_ms, retryable } => {
            if retryable && next.tries() <= next.retries {
                let delay = after_ms
                    .map(|a| a.min(next.backoff.max_ms.max(1000)))
                    .unwrap_or_else(|| next.backoff.delay_ms(next.tries(), crate::ids::random_f64()));
                next.state = MsgState::Pending;
                next.due_at = now + delay.max(0);
            } else {
                next.state = MsgState::Failed;
                next.expires_at = Some(now + t.config.retention_ms);
                next.reason = Some(match (&outcome.status, &outcome.error) {
                    (_, Some(e)) => e.clone(),
                    (Some(s), _) if !retryable => format!("HTTP {s} (not retryable)"),
                    (Some(s), _) => format!("HTTP {s}"),
                    _ => "failed".into(),
                });
            }
            (Some(outcome), true)
        }
    };
    next.last = outcome.clone();
    // Log first: the attempt happened whatever becomes of the outcome, and readers never see
    // a finished message without its log.
    if log && let Some(o) = &outcome {
        let attempt = Attempt {
            message_id: next.id.clone(),
            n: next.attempts,
            at: o.at,
            duration_ms: o.duration_ms,
            status: o.status,
            error: o.error.clone(),
            response: o.body.clone(),
            next_at: (next.state == MsgState::Pending).then_some(next.due_at),
            cut: false,
        };
        if let Err(e) = t.store.attempt_add(&attempt).await {
            warn!(error = %e, "attempt log failed");
        }
    }
    if !t.store.msg_update(&next, v).await? {
        // Canceled meanwhile, or the lease was lost: someone else owns the outcome.
        debug!(message = %c.id, "outcome dropped; message changed during delivery");
        return Ok(());
    }
    next.version = v + 1;
    *c = next.clone();
    drop(c);

    // Calls to a function's app count as runs, not as messages.
    let sent = matches!(next.target, Target::Http { .. });
    match next.state {
        MsgState::Delivered => {
            if sent {
                t.count(|u| u.delivered += 1);
            }
        }
        MsgState::Pending => {
            if log && sent {
                t.count(|u| u.failed_attempts += 1);
            }
            t.nudge_lane(&next.lane, next.due_at);
        }
        MsgState::Failed => {
            if sent {
                t.count(|u| {
                    u.failed_attempts += 1;
                    u.dead += 1;
                });
            }
            if let Err(e) = crate::workflow::on_dead(t, &next).await {
                warn!(error = %e, "dead-letter hook failed");
            }
        }
        _ => {}
    }
    if next.state.is_final() {
        t.after_final(&next).await;
        if let Err(e) = callback(t, &next, outcome.as_ref()).await {
            warn!(message = %next.id, error = %e, "callback publish failed");
        }
    }
    Ok(())
}

/// Publish the success or failure callback of a finished message.
async fn callback(t: &Tasks, m: &Message, outcome: Option<&Outcome>) -> anyhow::Result<()> {
    let url = match m.state {
        MsgState::Delivered => m.callback.as_ref(),
        MsgState::Failed => m.failure_callback.as_ref(),
        _ => None,
    };
    let Some(url) = url else { return Ok(()) };
    let source = t.store.msg_body(&m.id).await?.unwrap_or_default();
    let body = json!({
        "message_id": m.id,
        "state": m.state,
        "url": m.target.url(),
        "status": outcome.and_then(|o| o.status),
        "body": outcome.and_then(|o| o.body.clone()),
        "error": outcome.and_then(|o| o.error.clone()),
        "attempts": m.attempts,
        "retries": m.retries,
        "queue": m.queue,
        "topic": m.topic,
        "schedule_id": m.schedule_id,
        "label": m.label,
        "source_body": B64.encode(&source),
    });
    t.publish(crate::engine::PublishRequest {
        url: Some(url.clone()),
        body: Some(body),
        label: m.label.clone(),
        headers: [("roll-callback-for".to_string(), m.id.clone())].into(),
        ..Default::default()
    })
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

pub(crate) fn json_body(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// Every request `/…` a server here got, as `POST /new hello`, and what it answers: where
    /// `leads` says so for a path, a redirect to there with that path's status.
    async fn serve(leads: impl Fn(&str, u16) -> Option<(u16, String)> + Clone + Send + Sync + 'static) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let got: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let log = got.clone();
        let app = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri, body: String| {
            log.lock().unwrap().push(format!("{method} {} {body}", uri.path()));
            let to = leads(uri.path(), addr.port());
            async move {
                let mut res = axum::http::Response::new(axum::body::Body::from("here"));
                if let Some((status, to)) = to {
                    *res.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
                    res.headers_mut().insert("location", to.parse().unwrap());
                }
                res
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, got)
    }

    /// Redirects are followed, each hop checked like the first address: one that leads to a private
    /// address, written out or by name, at once or after a public one, never gets a request.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_redirect_goes_on_unless_it_leads_inside() {
        let (addr, got) = serve(|path, port| {
            let status = if path.ends_with("/307") { 307 } else { 302 };
            let to = match path.rsplit_once('/')?.0 {
                "/literal" => format!("http://127.0.0.1:{port}/inside"),
                "/mapped" => format!("http://[::ffff:127.0.0.1]:{port}/inside"),
                "/metadata" => "http://169.254.169.254/latest/meta-data".into(),
                "/localhost" => format!("http://localhost:{port}/inside"),
                "/internal" => "http://metadata.google.internal/".into(),
                "/later" => format!("http://moved.example:{port}/literal/{status}"),
                "/name" => format!("http://localtest.me:{port}/inside"),
                "/path" => "/new/".into(),
                "/host" => format!("http://moved.example:{port}/new/"),
                "/round" => path.into(),
                _ => return None,
            };
            Some((status, to))
        })
        .await;
        // Two names that lead here, as a public address would: nothing else resolves to one.
        let config = crate::Config { block_private_urls: true, poll_ms: 25, ..Default::default() };
        let http = client_builder(&config).resolve("hook.example", addr).resolve("moved.example", addr).build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::sqlite::SqliteStore::open(&dir.path().join("tasks.db"), 4).unwrap());
        let t = Tasks::with_http(config, store, http).await.unwrap();
        let worker = start(t.clone());
        let sent = async |url: String| {
            let id = t.publish(crate::engine::PublishRequest { url: Some(url), body: Some(json!("hello")), retries: Some(0), ..Default::default() }).await.unwrap().remove(0).message_id;
            for _ in 0..500 {
                let m = t.message(&id).await.unwrap();
                if m.state.is_final() {
                    return (m.state, m.reason.unwrap_or_default(), std::mem::take(&mut *got.lock().unwrap()));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{id} is still on its way");
        };
        let at = |path: &str| format!("http://hook.example:{}{path}", addr.port());

        // What people have: another path, another host. A 307 brings the body along.
        for from in ["/path", "/host"] {
            assert_eq!(sent(at(&format!("{from}/307"))).await, (MsgState::Delivered, String::new(), vec![format!("POST {from}/307 hello"), "POST /new/ hello".into()]));
            assert_eq!(sent(at(&format!("{from}/302"))).await, (MsgState::Delivered, String::new(), vec![format!("POST {from}/302 hello"), "GET /new/ ".into()]));
        }
        // http to https: what comes to the address it leads to is a TLS handshake.
        let tls = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let secure = format!("https://hook.example:{}/", tls.local_addr().unwrap().port());
        let (plain, _) = serve(move |_, _| Some((308, secure.clone()))).await;
        let hello = tokio::spawn(async move { tls.accept().await.unwrap().0.read_u8().await.unwrap() });
        sent(format!("http://hook.example:{}/", plain.port())).await;
        assert_eq!(hello.await.unwrap(), 0x16);
        // Five, and no more.
        let (state, reason, tried) = sent(at("/round/307")).await;
        assert_eq!((state, reason.as_str(), tried.len()), (MsgState::Failed, "too many redirects", 6));

        // Inside, however it's put: refused before a request, in words that tell nothing of it.
        for how in ["/literal", "/mapped", "/metadata", "/localhost", "/internal", "/later"] {
            for status in ["302", "307"] {
                let (state, reason, tried) = sent(at(&format!("{how}/{status}"))).await;
                assert_eq!((state, reason.as_str()), (MsgState::Failed, LED_INSIDE), "{how} {status}");
                assert!(!tried.iter().any(|r| r.contains("/inside")), "{how} {status}: {tried:?}");
            }
        }
        // A name is refused where it's resolved, or doesn't resolve without a network.
        for status in ["302", "307"] {
            let (state, reason, tried) = sent(at(&format!("/name/{status}"))).await;
            assert!(state == MsgState::Failed && !tried.iter().any(|r| r.contains("/inside")), "{reason} {tried:?}");
        }
        // An app asked for its functions, and one whose function is called.
        let app = |functions: Value| serde_json::from_value(json!({ "id": "shop", "url": at("/literal/307"), "functions": functions })).unwrap();
        let e = t.sync_app(app(Value::Null)).await.unwrap_err().to_string();
        assert!(e.contains(LED_INSIDE) && !e.contains("/inside"), "{e}");
        t.sync_app(app(json!([{ "id": "pay", "retries": 0 }]))).await.unwrap();
        let run = t.invoke_function("pay", serde_json::from_value(json!({ "name": "order" })).unwrap()).await.unwrap();
        let run = t.wait_run(&run, 10_000).await.unwrap();
        assert!(run.error.as_ref().is_some_and(|e| e.to_string().contains(LED_INSIDE)), "{:?}", run.error);
        assert!(!got.lock().unwrap().iter().any(|r| r.contains("/inside")));
        worker.shutdown().await;
    }

    #[test]
    fn lanes_spread_and_move_minimally() {
        let nodes = |ids: &[&str]| ids.iter().map(|id| Node { id: id.to_string(), seen_at: 0, started_at: 0, inflight: 0, lanes: 0 }).collect::<Vec<_>>();
        let three = nodes(&["a", "b", "c"]);
        let lanes: Vec<String> = (0..300).map(|i| format!("s{i}")).collect();
        let mut counts = HashMap::new();
        for l in &lanes {
            *counts.entry(owner(l, &three).unwrap()).or_insert(0) += 1;
        }
        assert!(counts.values().all(|c| *c > 60), "{counts:?}");
        // Removing a node only moves its own lanes.
        let two = nodes(&["a", "b"]);
        for l in &lanes {
            let before = owner(l, &three).unwrap();
            if before != "c" {
                assert_eq!(owner(l, &two).unwrap(), before);
            }
        }
        assert_eq!(owner("s1", &[]), None);
    }

    /// What a stopping worker finds written under it: only a call that may still run keeps its places.
    #[tokio::test]
    async fn a_cut_call_waits_only_while_it_may_run() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::sqlite::SqliteStore::open(&dir.path().join("tasks.db"), 1).unwrap();
        let t = Tasks::new(crate::engine::Config::default(), Arc::new(store)).await.unwrap();
        // Whether it's cut, and then whether it waits for its timeout.
        for (written, over, waits) in [
            (MsgState::Active, false, Some(true)), // its lease was extended
            (MsgState::Active, true, Some(false)), // and it ended, with nobody left to write how
            (MsgState::Canceled, false, Some(true)),
            (MsgState::Canceled, true, None),
            (MsgState::Delivered, true, None),
            (MsgState::Pending, true, None), // it failed, and waits for its retry
        ] {
            let to = crate::engine::PublishRequest { url: Some("https://example.com".into()), ..Default::default() };
            let id = t.publish(to).await.unwrap().remove(0).message_id;
            let mut m = t.message(&id).await.unwrap();
            let at = now_ms();
            (m.state, m.attempts, m.due_at) = (MsgState::Active, 1, at + 20_000);
            assert!(t.store.msg_update(&m, m.version).await.unwrap());
            m.version += 1;
            let mut meanwhile = m.clone();
            (meanwhile.state, meanwhile.due_at) = (written, at + 25_000);
            assert!(t.store.msg_update(&meanwhile, m.version).await.unwrap());

            let call = Call { at, ends: at + 30_000, over };
            let until = cut(&t, m, call).await.unwrap();
            assert_eq!(until.map(|at| at == call.ends), waits, "{written:?}, over: {over}: until {until:?}");
            assert!(until.is_none_or(|at| at == call.ends || at <= now_ms()), "{until:?}");
            let m = t.message(&id).await.unwrap();
            assert_eq!((m.state, m.repeats()), (written, waits.is_some()), "over: {over}");
        }
        let call = |timeout: Ms| Call { at: 0, ends: timeout, over: false };
        assert_eq!(call(300_000).again(270_000), 300_000, "a function's own time limit is waited out");
        assert_eq!(call(600_000).again(270_000), 270_000, "a longer one waits as after a crash");
    }

    #[test]
    fn retry_after_header() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(retry_after(&h), Some(3000));
        let later = chrono::Utc::now() + chrono::Duration::seconds(10);
        h.insert(reqwest::header::RETRY_AFTER, later.to_rfc2822().parse().unwrap());
        let ms = retry_after(&h).unwrap();
        assert!((8_000..=10_000).contains(&ms), "{ms}");
    }
}

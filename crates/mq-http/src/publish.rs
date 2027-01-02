//! Publishing: one message or a batch, answered once publisher confirms are in. Replays with
//! `Idempotency-Key`, and drops repeated message `id`s within the dedup window.

use crate::HttpApi;
use crate::auth::{Auth, DEFAULT_EXCHANGE, Op, P};
use crate::error::{ApiError, ApiResult};
use crate::idempotency::{self, Begin};
use crate::message::{self, InMessage};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use budget::{Hold, Share, Who};
use bytes::Bytes;
use mq_core::VHost;
use mq_core::auth::Access;
use mq_core::exchange::ExchangeKind;
use mq_core::queue::ConfirmTicket;
use mq_core::value::FieldValue;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(30);
const DEDUP_MAX: usize = 100_000;

/// What became of the message that was published for an id: `confirmed` once its confirm is in, also if nobody waits for that any more.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Told {
    routed: bool,
    confirmed: Option<bool>,
}

type ResultRx = watch::Receiver<Told>;

/// Recently published message ids and their results.
#[derive(Default)]
pub struct DedupWindow {
    inner: Mutex<Window>,
}

/// Ids with their results, and their expiry in arrival order.
#[derive(Default)]
struct Window {
    map: HashMap<String, (u64, ResultRx)>,
    order: VecDeque<(u64, String)>,
}

enum Claim {
    New(Arc<watch::Sender<Told>>),
    Dup(ResultRx),
}

impl DedupWindow {
    fn claim(&self, key: &str, window_ms: u64) -> Claim {
        let now = mq_core::now_ms();
        let mut g = self.inner.lock();
        let Window { map, order } = &mut *g;
        while let Some((exp, k)) = order.front() {
            if *exp > now && map.len() <= DEDUP_MAX {
                break;
            }
            if map.get(k).is_some_and(|(until, _)| until == exp) {
                map.remove(k);
            }
            order.pop_front();
        }
        // (One that wasn't confirmed is published again.)
        if let Some((_, rx)) = map.get(key)
            && rx.borrow().confirmed != Some(false)
        {
            return Claim::Dup(rx.clone());
        }
        let (tx, rx) = watch::channel(Told { routed: true, confirmed: None });
        map.insert(key.to_string(), (now + window_ms, rx));
        order.push_back((now + window_ms, key.to_string()));
        Claim::New(Arc::new(tx))
    }

    fn release(&self, key: &str) {
        self.inner.lock().map.remove(key);
    }
}

/// Messages handed to the engine, awaiting their confirms.
pub(crate) enum Pending {
    Sent { rx: oneshot::Receiver<bool>, routed: bool, id: String },
    Dup { rx: ResultRx, id: String },
}

/// Publish `msgs` to `exchange` (`""` = default). `queue` is set for the queue endpoint, whose
/// messages are routed by the queue name. Returns one `{id, routed, confirmed}` per message.
/// `had`: what the same request was answered before. Those confirmed by then aren't published again.
async fn publish_messages(api: &HttpApi, auth: &Auth, vh: &Arc<VHost>, exchange: &str, queue: Option<&str>, msgs: Vec<InMessage>, had: Option<Value>) -> ApiResult<Vec<Value>> {
    let mut out: Vec<Option<Value>> = had.map(results).unwrap_or_default().into_iter().map(|r| confirmed(&r).then_some(r)).collect();
    out.resize(msgs.len(), None);
    let batch = msgs.len() > 1;
    let msgs = msgs.into_iter().enumerate().filter(|(i, _)| out[*i].is_none()).map(|(i, m)| (batch.then_some(i), m)).collect();
    let mut new = confirms(send_messages(api, auth, vh, exchange, queue, msgs).await?).await.into_iter();
    Ok(out.into_iter().filter_map(|had| had.or_else(|| new.next())).collect())
}

/// An answer's results, one for each message ([`shape`]).
fn results(answer: Value) -> Vec<Value> {
    match answer.get("results") {
        Some(Value::Array(all)) => all.clone(),
        _ => vec![answer],
    }
}

fn confirmed(result: &Value) -> bool {
    result["confirmed"] == true
}

/// Whether each message of an answer was confirmed: then the request is done, and is never carried out again.
pub(crate) fn all_confirmed(answer: &Value) -> bool {
    match answer.get("results") {
        Some(Value::Array(all)) => all.iter().all(confirmed),
        _ => confirmed(answer),
    }
}

/// Of two answers to the same request, for each of its messages the result that says it was confirmed, if one does.
pub(crate) fn better(answer: Value, other: Option<Value>) -> Value {
    let Some(other) = other else { return answer };
    let batch = answer.get("results").is_some();
    let (all, others) = (results(answer), results(other));
    let mut others = others.into_iter();
    shape(all.into_iter().map(|r| others.next().filter(|o| confirmed(o) && !confirmed(&r)).unwrap_or(r)).collect(), batch)
}

/// Validate, check permissions and hand the messages to the engine, in order. Each with its place in its batch, if it came in one.
pub(crate) async fn send_messages(api: &HttpApi, auth: &Auth, vh: &Arc<VHost>, exchange: &str, queue: Option<&str>, msgs: Vec<(Option<usize>, InMessage)>) -> ApiResult<Vec<Pending>> {
    if msgs.is_empty() {
        return Err(ApiError::bad_request("no messages"));
    }
    if msgs.len() > api.config.max_batch {
        return Err(ApiError::bad_request(format!("a batch holds at most {} messages", api.config.max_batch)));
    }
    let broker = &api.broker;
    let ex = vh.exchange_or_404(exchange)?;
    if ex.internal {
        return Err(ApiError::forbidden(format!("ACCESS_REFUSED - cannot publish to internal exchange '{exchange}' in vhost '{}'", vh.name)));
    }
    let mut dedup_header = ex.kind == ExchangeKind::Dedup;
    if let Some(q) = queue {
        let q = vh.queue_for(q, Some(0))?;
        dedup_header = q.meta.arguments.get_bool("x-message-deduplication").unwrap_or(false);
    }
    let perm_name = if exchange.is_empty() { DEFAULT_EXCHANGE } else { exchange };
    let mut checked: HashSet<String> = HashSet::new();
    let mut built = Vec::with_capacity(msgs.len());
    for (place, m) in msgs {
        let at = |e: ApiError| match place {
            Some(i) => ApiError { message: format!("messages[{i}]: {}", e.message), ..e },
            None => e,
        };
        let rk = match (queue, &m.routing_key) {
            (Some(q), Some(rk)) if rk != q => return Err(at(ApiError::bad_request("routing_key must be empty or the queue name on the queue endpoint"))),
            (Some(q), _) => q.to_string(),
            (None, rk) => rk.clone().unwrap_or_default(),
        };
        if checked.insert(rk.clone()) {
            api.allow(auth, &vh.name, Op::Publish, "exchange", perm_name, exchange.is_empty().then_some(rk.as_str())).map_err(at)?;
            if ex.kind == ExchangeKind::Topic {
                broker.check_topic(&auth.user, &vh.name, exchange, &rk, Access::Write, None).map_err(|e| at(e.into()))?;
            }
        }
        let explicit = m.id.as_ref().is_some_and(|s| !s.is_empty()) || m.properties.get("message_id").is_some_and(|v| v.is_string());
        let mandatory = m.mandatory;
        let (mut msg, id) = message::build(m, exchange, &rk, &auth.user, broker.config.max_message_size).map_err(at)?;
        if dedup_header && msg.props.header("x-deduplication-header").is_none() {
            let mut p = msg.props.clone();
            p.headers.get_or_insert_default().insert("x-deduplication-header", FieldValue::str(id.clone()));
            msg = msg.with_props(&msg.exchange, &msg.routing_key, p);
        }
        built.push((msg, id, mandatory, explicit));
    }
    if broker.alarm.load(Ordering::Acquire) {
        let wait = async {
            while broker.alarm.load(Ordering::Acquire) {
                let n = broker.alarm_cleared.notified();
                if !broker.alarm.load(Ordering::Acquire) {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_secs(1), n).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), wait).await.is_err() {
            return Err(ApiError::unavailable("publishing is blocked by a resource alarm; retry later"));
        }
    }
    let mut pending = Vec::with_capacity(built.len());
    for (msg, id, mandatory, explicit) in built {
        let dkey = explicit.then(|| mq_core::meta::key(&[&vh.name, exchange, &msg.routing_key, &id]));
        let claim = match &dkey {
            Some(k) => match api.dedup.claim(k, api.config.dedup_window_ms) {
                Claim::Dup(rx) => {
                    pending.push(Pending::Dup { rx, id });
                    continue;
                }
                Claim::New(tx) => Some(tx),
            },
            None => None,
        };
        let (tx, rx) = oneshot::channel();
        let told = claim.clone();
        let ticket = ConfirmTicket::new(move |ok| {
            if let Some(c) = told {
                c.send_modify(|t| t.confirmed = Some(ok));
            }
            let _ = tx.send(ok);
        });
        match vh.publish(exchange, msg, Some(ticket)).await {
            Ok(out) => {
                if let Some(c) = claim {
                    c.send_modify(|t| t.routed = out.routed > 0);
                }
                if let Some(t) = out.confirm {
                    t.settle(true);
                }
                if out.routed == 0 && mandatory {
                    vh.stats.returned.fetch_add(1, Ordering::Relaxed);
                }
                pending.push(Pending::Sent { rx, routed: out.routed > 0, id });
            }
            Err(e) => {
                if let Some(k) = &dkey {
                    api.dedup.release(k);
                }
                return Err(e.into());
            }
        }
    }
    Ok(pending)
}

/// Wait for the confirms: one `{id, routed, confirmed}` (plus `duplicate`) per message.
pub(crate) async fn confirms(pending: Vec<Pending>) -> Vec<Value> {
    let mut out = Vec::with_capacity(pending.len());
    for p in pending {
        match p {
            Pending::Sent { rx, routed, id } => {
                let confirmed = matches!(tokio::time::timeout(CONFIRM_TIMEOUT, rx).await, Ok(Ok(true)));
                out.push(json!({"id": id, "routed": routed, "confirmed": confirmed}));
            }
            Pending::Dup { mut rx, id } => {
                let _ = tokio::time::timeout(CONFIRM_TIMEOUT, rx.wait_for(|t| t.confirmed.is_some())).await;
                let first = *rx.borrow();
                out.push(json!({"id": id, "routed": first.routed, "confirmed": first.confirmed == Some(true), "duplicate": true}));
            }
        }
    }
    out
}

/// Run `f` under the request's `Idempotency-Key` (if any): successes are stored and replayed. If not all of its messages were confirmed
/// then, it runs again, and `f` is given that answer.
async fn idempotent<F>(api: &HttpApi, auth: &Auth, path: &str, headers: &HeaderMap, body: &[u8], f: impl FnOnce(Option<Value>) -> F) -> Response
where
    F: Future<Output = ApiResult<Value>>,
{
    let key = match idempotency::header_key(headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let Some(key) = key else {
        return f(None).await.map(Json).into_response();
    };
    let skey = idempotency::scoped_key(&auth.identity(), "POST", path, &key);
    match api.idem.begin(&skey, &idempotency::fingerprint(body)).await {
        Err(e) => e.into_response(),
        Ok(Begin::Replay(s)) => (s.status, [("idempotent-replayed", "true")], Json(s.body)).into_response(),
        Ok(Begin::Run(had)) => {
            let guard = AbortGuard { api, key: &skey, armed: true };
            let r = f(had).await;
            match &r {
                Ok(v) => api.idem.finish(&skey, StatusCode::OK, v).await,
                Err(_) => api.idem.abort(&skey),
            }
            guard.disarm();
            r.map(Json).into_response()
        }
    }
}

/// Releases an in-flight idempotency key if the request is cancelled (client went away).
struct AbortGuard<'a> {
    api: &'a HttpApi,
    key: &'a str,
    armed: bool,
}

impl AbortGuard<'_> {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for AbortGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.api.idem.abort(self.key);
        }
    }
}

fn shape(results: Vec<Value>, batch: bool) -> Value {
    if batch { json!({ "results": results }) } else { results.into_iter().next().unwrap_or(Value::Null) }
}

/// What requests that publish take of a node, all of them and one user's: their bytes, and the messages they become.
pub(crate) const ROOM: Share = Share { node: 512 << 20, owner: 192 << 20, database: 192 << 20 };
/// So long one waits for that.
const WAITS: Duration = Duration::from_secs(5);

/// Room for `body` and what it's decoded to, for whoever publishes it.
pub(crate) async fn room(api: &HttpApi, auth: &Auth, body: &[u8]) -> ApiResult<Hold> {
    let takes = body.len() + budget::json::takes(body);
    if takes > ROOM.database {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the request has too many messages at once: send them in several requests"));
    }
    let who = Who::new(&auth.user.name, &auth.user.name);
    api.room.wait(&who, takes, tokio::time::Instant::now() + WAITS).await.map_err(|_| ApiError::unavailable("too much is being published at once: try again in a moment"))
}

/// `POST /v1/vhosts/{vhost}/exchanges/{exchange}/publish`
pub async fn to_exchange(State(api): State<Arc<HttpApi>>, auth: Auth, P((vhost, exchange)): P<(String, String)>, headers: HeaderMap, body: Bytes) -> Response {
    let path = format!("/v1/vhosts/{vhost}/exchanges/{exchange}/publish");
    let exchange = if exchange == DEFAULT_EXCHANGE { String::new() } else { exchange };
    idempotent(&api, &auth, &path, &headers, &body, async |had| {
        let vh = api.vhost(&auth, &vhost).await?;
        let _room = room(&api, &auth, &body).await?;
        let (msgs, batch) = message::parse_publish(&body)?;
        Ok(shape(publish_messages(&api, &auth, &vh, &exchange, None, msgs, had).await?, batch))
    })
    .await
}

/// `POST /v1/vhosts/{vhost}/queues/{queue}/messages`
pub async fn to_queue(State(api): State<Arc<HttpApi>>, auth: Auth, P((vhost, queue)): P<(String, String)>, headers: HeaderMap, body: Bytes) -> Response {
    let path = format!("/v1/vhosts/{vhost}/queues/{queue}/messages");
    idempotent(&api, &auth, &path, &headers, &body, async |had| {
        let vh = api.vhost(&auth, &vhost).await?;
        let _room = room(&api, &auth, &body).await?;
        let (msgs, batch) = message::parse_publish(&body)?;
        Ok(shape(publish_messages(&api, &auth, &vh, "", Some(&queue), msgs, had).await?, batch))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_window() {
        let d = DedupWindow::default();
        let Claim::New(tx) = d.claim("a", 60_000) else { panic!("first claim") };
        let Claim::Dup(rx) = d.claim("a", 60_000) else { panic!("duplicate") };
        tx.send_modify(|t| t.confirmed = Some(true));
        assert_eq!(rx.borrow().confirmed, Some(true));
        assert!(matches!(d.claim("a", 60_000), Claim::Dup(_)));
        tx.send_modify(|t| t.confirmed = Some(false));
        assert!(matches!(d.claim("a", 60_000), Claim::New(_)));
        d.release("a");
        assert!(matches!(d.claim("a", 60_000), Claim::New(_)));
        // Expired entries make way.
        let d = DedupWindow::default();
        assert!(matches!(d.claim("b", 0), Claim::New(_)));
        assert!(matches!(d.claim("b", 0), Claim::New(_)));
    }
}

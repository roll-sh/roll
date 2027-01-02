//! Fetch with long polling: reads come from the in-memory tail, local segments or object
//! storage; if fewer than `min_bytes` are available the request parks until a high watermark
//! moves or `max_wait_ms` passes.
//!
//! An answer is [`MAX_ANSWER`] at most, whatever the request says, and counts against what the node and
//! the stream may have in answers that aren't written yet ([`budget`]). Where little of that is left
//! answers get smaller, and the client asks for the rest with its next fetch. A batch is always whole: one for
//! which there's no room is waited for, and one answer of a stream at a time has it all the same ([`Room`]).

use super::{Ctx, Handled, Reply};
use crate::broker::{Broker, Partition, Stream, Topic};
use crate::error::KafkaError;
use budget::{Budget, Hold, Share, Who};
use bytes::Bytes;
use kafka_protocol::ResponseError;
use kafka_protocol::messages::fetch_response::{AbortedTransaction, FetchResponse, FetchableTopicResponse, PartitionData};
use kafka_protocol::messages::{FetchRequest, ProducerId, ResponseKind, TopicName};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use stream_log::{AbortedTxn, ReadError, ReadPlan, batch, read_local_within};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tracing::debug;
use uuid::Uuid;

/// The outcome of reading one partition.
pub struct PartitionRead {
    pub records: Bytes,
    pub high_watermark: i64,
    pub last_stable: i64,
    pub log_start: i64,
    pub aborted: Vec<AbortedTxn>,
    /// The first batch is larger than what may be read, by [`read_raw`]'s `whole`: so large. There are no `records`.
    pub needs: Option<usize>,
}

/// Read from `offset`, up to `max_bytes` (the first batch is always whole).
pub async fn read_partition(
    b: &Broker,
    stream: &Stream,
    topic: &Topic,
    p: &Partition,
    offset: i64,
    max_bytes: usize,
    committed: bool,
) -> Result<PartitionRead, (KafkaError, i64, i64)> {
    let r = read_raw(b, stream, topic, p, offset, max_bytes, usize::MAX, committed).await?;
    stream.usage.record_out(r.records.len() as u64);
    Ok(r)
}

/// [`read_partition`] without metering (internal lookups), and with a first batch of `whole` bytes at most.
#[allow(clippy::too_many_arguments)]
pub async fn read_raw(
    b: &Broker,
    stream: &Stream,
    topic: &Topic,
    p: &Partition,
    offset: i64,
    max_bytes: usize,
    whole: usize,
    committed: bool,
) -> Result<PartitionRead, (KafkaError, i64, i64)> {
    let log = b.log(topic, p).map_err(|e| (e, -1, -1))?;
    let mut attempt = 0;
    let (r, records) = loop {
        let r = match log.read(offset, max_bytes, committed) {
            Ok(r) => r,
            Err(ReadError::OutOfRange { start, .. }) => {
                return Err((KafkaError::code(ResponseError::OffsetOutOfRange), log.high_watermark(), start));
            }
        };
        let (offset, upper, max) = (r.offset, r.upper, r.max_bytes);
        let found = match &r.plan {
            ReadPlan::Ready(bytes) => Ok(bytes.clone()),
            ReadPlan::Local(local) => {
                let slack = topic.effective().index_interval_bytes + 64 * 1024;
                let local = local.clone();
                tokio::task::spawn_blocking(move || read_local_within(&local, offset, upper, max, slack, whole))
                    .await
                    .map_err(|e| (KafkaError::storage(e), r.high_watermark, r.log_start))?
                    .map_err(|e| (KafkaError::storage(e), r.high_watermark, r.log_start))?
            }
            ReadPlan::Remote(chunk) => match b.chunk(stream, chunk).await {
                Ok(data) => {
                    let part = batch::slice_for_fetch(&data, offset, upper, max);
                    // (A small part doesn't keep the whole chunk.)
                    Ok(if part.len() <= whole && part.len() < data.len() / 2 { Bytes::copy_from_slice(&part) } else { part })
                }
                // Compaction (or retention) replaced the chunk after the read was planned.
                Err(e) if attempt < 3 && b.chunk_replaced(topic, p, &log, chunk, &e).await => {
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err((KafkaError::storage(e), r.high_watermark, r.log_start)),
            },
        };
        break (r, found.and_then(|records| if records.len() > whole { Err(records.len()) } else { Ok(records) }));
    };
    let needs = records.as_ref().err().copied();
    let records = records.unwrap_or_default();
    let (offset, upper) = (r.offset, r.upper);
    let aborted = if committed && !records.is_empty() { log.aborted_between(offset, upper) } else { vec![] };
    Ok(PartitionRead { records, high_watermark: r.high_watermark, last_stable: r.last_stable, log_start: r.log_start, aborted, needs })
}

/// The most bytes of records in one answer, as Kafka's `fetch.max.bytes` has it. (A batch is always whole.)
const MAX_ANSWER: usize = 55 << 20;

/// However little room there is, an answer may have so much.
const ALWAYS: usize = 64 << 10;

/// The longest that a fetch waits, whatever the request says.
const MAX_WAIT: Duration = Duration::from_secs(300);

/// What answers hold until they're written: of all streams on a node, and of one.
pub fn budget() -> Arc<Budget> {
    Budget::new(Share { node: 256 << 20, owner: 128 << 20, database: 128 << 20 })
}

/// What an answer takes until it's written.
pub struct Room {
    hold: Hold,
    /// It's the stream's one that may go beyond the bounds ([`Stream::beyond`]), and one of the node's.
    beyond: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}

impl Room {
    /// For `want` bytes, or for less if there isn't so much.
    fn new(ctx: &Ctx, want: usize) -> Self {
        // (Nobody knows whose a stream is: only the operator makes them.)
        let who = Who::new(&ctx.stream.id, &ctx.stream.id);
        let mut n = want;
        while n > ALWAYS {
            if let Ok(hold) = ctx.b.answers.take(&who, n) {
                return Self { hold, beyond: None };
            }
            n /= 2;
        }
        let mut hold = ctx.b.answers.nothing(&who);
        hold.must_grow(n);
        Self { hold, beyond: None }
    }

    pub fn size(&self) -> usize {
        self.hold.size()
    }

    /// It's `n` bytes that are there.
    pub fn holds(&mut self, n: usize) {
        match n.checked_sub(self.size()) {
            Some(more) => self.hold.must_grow(more),
            None => self.hold.shrink_to(n),
        }
    }

    /// Whether the answer may come to `n` bytes, for a batch of which nothing is read yet. The first
    /// one in it may go beyond the bounds, if no other answer of the stream does.
    fn has(&mut self, n: usize, first: bool, ctx: &Ctx) -> bool {
        if n <= self.size().max(ALWAYS) || self.hold.grow(n - self.size()).is_ok() {
            return true;
        }
        if first && self.beyond.is_none() {
            let place = |of: &Arc<Semaphore>| of.clone().try_acquire_owned().ok();
            self.beyond = place(&ctx.stream.beyond).zip(place(&ctx.b.beyond));
        }
        if first && self.beyond.is_some() {
            self.holds(n);
            return true;
        }
        false
    }
}

struct Slot {
    topic: Option<Arc<Topic>>,
    partition: Option<Arc<Partition>>,
    index: i32,
    offset: i64,
    max_bytes: i32,
    leader_epoch: i32,
    /// The request has named it before.
    again: bool,
    /// Its next batch had no room when it was read last, and wants so much.
    wants: Option<usize>,
}

/// A request may name so many more partitions than the stream has. (Each is in the answer.)
const UNKNOWN_PARTITIONS: usize = 10_000;

/// So often a fetch looks whether there's room for a batch.
const LOOK: Duration = Duration::from_millis(250);

pub fn fetch(ctx: Ctx, req: FetchRequest) -> Handled {
    let named: usize = req.topics.iter().map(|t| t.partitions.len()).sum();
    if named > UNKNOWN_PARTITIONS + ctx.stream.partition_total().max(0) as usize {
        debug!(stream = ctx.stream.id, named, "a fetch names too many partitions");
        return Handled { reply: Reply::Close, throttle_ms: 0 };
    }
    let rate = ctx.stream.settings().egress_bytes_per_s;
    let throttle = ctx.stream.egress.charge(0, rate);
    let answer = async move {
        let (r, room) = run(ctx, req).await;
        (ResponseKind::Fetch(r), room)
    };
    Handled { reply: Reply::Fetch(Box::pin(answer)), throttle_ms: throttle }
}

/// The answer, and the room it takes until it's written.
async fn run(ctx: Ctx, req: FetchRequest) -> (FetchResponse, Option<Room>) {
    let v = ctx.version;
    if req.session_id != 0 {
        // We never hand out fetch sessions, so an incremental fetch can't refer to one.
        return (FetchResponse::default().with_error_code(ResponseError::FetchSessionIdNotFound.code()), None);
    }
    let committed = req.isolation_level == 1;
    let max_answer = if req.max_bytes > 0 { (req.max_bytes as usize).min(MAX_ANSWER) } else { MAX_ANSWER };
    let deadline = Instant::now() + Duration::from_millis(req.max_wait_ms.max(0) as u64).min(MAX_WAIT);
    let min_bytes = req.min_bytes.max(0) as usize;

    let mut named = HashSet::new();
    let mut topics: Vec<(TopicName, Uuid, Vec<Slot>)> = req
        .topics
        .into_iter()
        .map(|t| {
            let topic = if v >= 13 { ctx.stream.topic_by_id(&t.topic_id) } else { ctx.stream.topic(&t.topic) };
            let slots = t
                .partitions
                .into_iter()
                .map(|p| Slot {
                    again: topic.as_ref().is_some_and(|t| !named.insert((t.id, p.partition))),
                    partition: topic.as_ref().and_then(|t| t.partition(p.partition)),
                    topic: topic.clone(),
                    index: p.partition,
                    offset: p.fetch_offset,
                    max_bytes: p.partition_max_bytes,
                    leader_epoch: p.current_leader_epoch,
                    wants: None,
                })
                .collect();
            (t.topic, t.topic_id, slots)
        })
        .collect();

    loop {
        // Subscribe before reading so an append in between still wakes us.
        let mut watches: Vec<watch::Receiver<i64>> = Vec::new();
        // What the answer may come to, before anything of it is read.
        let mut want = 0usize;
        for s in topics.iter().flat_map(|(_, _, slots)| slots).filter(|s| !s.again && s.leader_epoch <= 0) {
            if let (Some(topic), Some(p)) = (&s.topic, &s.partition)
                && let Ok(log) = ctx.b.log(topic, p)
            {
                watches.push(log.subscribe());
                if log.high_watermark() > s.offset {
                    want = want.saturating_add(s.max_bytes.max(1) as usize);
                }
            }
        }
        let mut room = Room::new(&ctx, want.min(max_answer));
        let mut total = 0usize;
        // There's more, and no room for it: nothing to wait for.
        let mut more = false;
        // There's a batch, and no room for it, not even in an answer of its own.
        let mut crowded = false;
        let mut errors = false;
        let mut responses = Vec::with_capacity(topics.len());
        for (name, id, slots) in &mut topics {
            let mut tr = FetchableTopicResponse::default().with_topic(name.clone()).with_topic_id(*id);
            for slot in slots {
                let mut pd = PartitionData::default()
                    .with_partition_index(slot.index)
                    .with_high_watermark(-1)
                    .with_last_stable_offset(-1)
                    .with_log_start_offset(-1)
                    .with_preferred_read_replica(kafka_protocol::messages::BrokerId(-1))
                    .with_records(Some(Bytes::new()));
                let missing = if v >= 13 { ResponseError::UnknownTopicId } else { ResponseError::UnknownTopicOrPartition };
                match (&slot.topic, &slot.partition) {
                    (None, _) => pd.error_code = missing.code(),
                    (Some(_), None) => pd.error_code = ResponseError::UnknownTopicOrPartition.code(),
                    (Some(_), Some(_)) if slot.again => pd.error_code = ResponseError::InvalidRequest.code(),
                    (Some(_), Some(_)) if slot.leader_epoch > 0 => pd.error_code = ResponseError::UnknownLeaderEpoch.code(),
                    (Some(topic), Some(p)) => {
                        let budget = (slot.max_bytes.max(0) as usize).min(room.size().max(1).saturating_sub(total));
                        if budget == 0 && total > 0 {
                            more = true;
                            tr.partitions.push(pd);
                            continue;
                        }
                        let mut whole = room.size().max(ALWAYS).saturating_sub(total);
                        // (It isn't read again only to see that there's no room yet.)
                        if let (Some(n), Ok(log)) = (slot.wants, ctx.b.log(topic, p)) {
                            if !room.has(total + n, total == 0, &ctx) {
                                crowded = true;
                                pd.high_watermark = log.high_watermark();
                                pd.last_stable_offset = log.last_stable();
                                pd.log_start_offset = log.log_start();
                                tr.partitions.push(pd);
                                continue;
                            }
                            whole = whole.max(n);
                        }
                        let read = loop {
                            let r = read_raw(&ctx.b, &ctx.stream, topic, p, slot.offset, budget.max(1), whole, committed).await;
                            match r.as_ref().ok().and_then(|r| r.needs) {
                                Some(n) if room.has(total + n, total == 0, &ctx) => whole = n,
                                _ => break r,
                            }
                        };
                        match read {
                            Ok(r) => {
                                slot.wants = r.needs;
                                crowded |= r.needs.is_some();
                                total += r.records.len();
                                if budget < slot.max_bytes.max(0) as usize {
                                    let upper = if committed { r.last_stable } else { r.high_watermark };
                                    more |= batch::headers(&r.records).last().is_some_and(|(_, h)| h.next_offset() < upper);
                                }
                                pd.high_watermark = r.high_watermark;
                                pd.last_stable_offset = r.last_stable;
                                pd.log_start_offset = r.log_start;
                                if committed {
                                    pd.aborted_transactions = Some(
                                        r.aborted
                                            .iter()
                                            .map(|a| AbortedTransaction::default().with_producer_id(ProducerId(a.producer_id)).with_first_offset(a.first_offset))
                                            .collect(),
                                    );
                                }
                                pd.records = Some(r.records);
                            }
                            Err((e, hw, start)) => {
                                errors = true;
                                pd.error_code = e.as_i16();
                                pd.high_watermark = hw;
                                pd.log_start_offset = start;
                            }
                        }
                    }
                }
                if pd.error_code != 0 {
                    errors = true;
                }
                tr.partitions.push(pd);
            }
            responses.push(tr);
        }
        let now = Instant::now();
        more |= crowded && total > 0;
        if total >= min_bytes || more || errors || now >= deadline || watches.is_empty() {
            // (Counted once, as it goes. What was only looked at while waiting isn't.)
            ctx.stream.usage.record_out(total as u64);
            // (The next fetch is held back for it, if there's a limit.)
            ctx.stream.egress.charge(total as u64, ctx.stream.settings().egress_bytes_per_s);
            room.holds(total);
            return (FetchResponse::default().with_responses(responses), Some(room));
        }
        drop((responses, room));
        if crowded {
            tokio::time::sleep(LOOK.min(deadline - now)).await;
            continue;
        }
        // Park until any partition's high watermark moves, or the deadline.
        let changed = futures::future::select_all(watches.iter_mut().map(|w| Box::pin(w.changed())));
        let _ = tokio::time::timeout(deadline - now, changed).await;
    }
}

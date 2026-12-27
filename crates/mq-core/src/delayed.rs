//! `x-delayed-message` exchanges: messages with an `x-delay` header wait here, durably when
//! persistent, then route like the exchange's `x-delayed-type`. One leaves the log once the queues
//! it goes to have it.

use crate::log::Log;
use crate::gate::Pass;
use crate::message::{Message, MessageRef};
use crate::queue::ConfirmTicket;
use crate::queue::letters::{Arrived, Handed, Tell, wait_after};
use crate::vhost::VHost;
use bytes::{BufMut, Bytes, BytesMut};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::warn;

#[allow(clippy::large_enum_variant)] // a mailbox: boxing would allocate per message
enum Cmd {
    Schedule { msg: Message, due_ms: u64, confirm: Option<ConfirmTicket> },
    Stop { destroy: bool },
}

pub struct Delayed {
    tx: mpsc::Sender<Cmd>,
    bytes: Arc<AtomicU64>,
    pending_count: Arc<AtomicU64>,
}

struct Held {
    msg: MessageRef,
    /// Queues that have it already, and how often it was sent.
    at: Vec<String>,
    tries: u32,
    /// While it's on its way: a vhost that stops waits until it's off the log too.
    pass: Option<Arc<Pass>>,
}

impl Held {
    fn new(msg: Message) -> Self {
        Held { msg: Arc::new(msg), at: Vec::new(), tries: 0, pass: None }
    }
}

struct Actor {
    vhost: Weak<VHost>,
    exchange: String,
    log: Option<Arc<dyn Log>>,
    /// By when they're due.
    pending: BTreeMap<(u64, u64), Held>,
    /// Those sent on that haven't arrived yet, and who tells.
    out: HashMap<u64, Held>,
    tell: mpsc::UnboundedSender<(u64, Arrived)>,
    /// seq → log index of the add record.
    persisted: HashMap<u64, u64>,
    live_idx: BTreeMap<u64, u64>,
    next_seq: u64,
    /// Until then the vhost has to wait ([`crate::pace`]).
    held_until: u64,
    bytes: Arc<AtomicU64>,
    pending_count: Arc<AtomicU64>,
}

fn encode_add(seq: u64, due: u64, msg: &Message) -> Bytes {
    let mut b = BytesMut::with_capacity(17 + msg.encoded_len());
    b.put_u8(1);
    b.put_u64(seq);
    b.put_u64(due);
    msg.encode(&mut b);
    b.freeze()
}

fn encode_remove(seqs: &[u64]) -> Bytes {
    let mut b = BytesMut::with_capacity(5 + seqs.len() * 8);
    b.put_u8(2);
    b.put_u32(seqs.len() as u32);
    for s in seqs {
        b.put_u64(*s);
    }
    b.freeze()
}

/// The most messages on their way at a time: a vhost that stops waits for them.
const FIRE: usize = 1024;
/// And the most bytes that go at once, all copies together.
const FIRE_BYTES: usize = 16 << 20;

impl Delayed {
    pub async fn start(vhost: Weak<VHost>, exchange: &str, durable: bool) -> anyhow::Result<Arc<Self>> {
        let vh = vhost.upgrade().ok_or_else(|| anyhow::anyhow!("vhost gone"))?;
        let log = if durable { Some(vh.broker().logs.open(&format!("d/{}/{}", vh.name, exchange), 0).await?) } else { None };
        let bytes = Arc::new(AtomicU64::new(0));
        let pending_count = Arc::new(AtomicU64::new(0));
        let (tell, told) = mpsc::unbounded_channel();
        let mut actor = Actor {
            vhost,
            exchange: exchange.into(),
            log,
            pending: BTreeMap::new(),
            out: HashMap::new(),
            tell,
            persisted: HashMap::new(),
            live_idx: BTreeMap::new(),
            next_seq: 0,
            held_until: 0,
            bytes: bytes.clone(),
            pending_count: pending_count.clone(),
        };
        actor.recover().await?;
        let (tx, rx) = mpsc::channel(1024);
        tokio::spawn(actor.run(rx, told));
        Ok(Arc::new(Delayed { tx, bytes, pending_count }))
    }

    pub async fn schedule(&self, msg: Message, delay_ms: u64, confirm: Option<ConfirmTicket>) {
        let due_ms = crate::now_ms() + delay_ms;
        let _ = self.tx.send(Cmd::Schedule { msg, due_ms, confirm }).await;
    }

    /// Stop (shutdown or vhost suspend); pending messages stay in the log.
    pub fn stop(&self) {
        let _ = self.tx.try_send(Cmd::Stop { destroy: false });
    }

    /// Stop and delete pending messages (the exchange was deleted).
    pub fn destroy(&self) {
        let _ = self.tx.try_send(Cmd::Stop { destroy: true });
    }

    pub fn is_idle(&self) -> bool {
        self.pending_count.load(Ordering::Relaxed) == 0
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

impl Actor {
    async fn recover(&mut self) -> anyhow::Result<()> {
        let Some(log) = self.log.clone() else { return Ok(()) };
        let (first, next) = log.bounds();
        let mut live: BTreeMap<u64, (u64, Message, u64)> = BTreeMap::new();
        let mut at = first;
        while at < next {
            let batch = log.read(at, 4096, 32 << 20).await?;
            if batch.is_empty() {
                break;
            }
            for (idx, mut data) in batch {
                at = idx + 1;
                use crate::value::{get_u8, get_u32, get_u64};
                match get_u8(&mut data)? {
                    1 => {
                        let seq = get_u64(&mut data)?;
                        let due = get_u64(&mut data)?;
                        live.insert(seq, (due, Message::decode(&mut data)?, idx));
                    }
                    2 => {
                        for _ in 0..get_u32(&mut data)? {
                            live.remove(&get_u64(&mut data)?);
                        }
                    }
                    _ => {}
                }
            }
        }
        for (seq, (due, msg, idx)) in live {
            self.next_seq = self.next_seq.max(seq + 1);
            self.persisted.insert(seq, idx);
            self.live_idx.insert(idx, seq);
            self.pending.insert((due, seq), Held::new(msg));
        }
        self.update_bytes();
        Ok(())
    }

    fn update_bytes(&self) {
        self.pending_count.store((self.pending.len() + self.out.len()) as u64, Ordering::Relaxed);
        self.bytes.store(self.log.as_ref().map(|l| l.bytes()).unwrap_or(0), Ordering::Relaxed);
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Cmd>, mut told: mpsc::UnboundedReceiver<(u64, Arrived)>) {
        let Some(gate) = self.vhost.upgrade().map(|vh| vh.gate.clone()) else { return };
        loop {
            let next_due = self.pending.first_key_value().map(|((d, _), _)| (*d).max(self.held_until));
            let sleep = match next_due {
                Some(d) => Duration::from_millis(d.saturating_sub(crate::now_ms())),
                None => Duration::from_secs(3600),
            };
            // What fell due while the vhost was down waits until its queues are there.
            let room = self.out.len() < FIRE;
            let due = async {
                tokio::time::sleep(sleep).await;
                gate.opened().await
            };
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(Cmd::Schedule { msg, due_ms, confirm }) => {
                        let mut batch = vec![(msg, due_ms, confirm)];
                        while let Ok(Cmd::Schedule { msg, due_ms, confirm }) = rx.try_recv() {
                            batch.push((msg, due_ms, confirm));
                        }
                        self.add(batch).await;
                    }
                    Some(Cmd::Stop { destroy }) => {
                        if destroy {
                            if let Some(log) = self.log.take() {
                                let _ = log.destroy().await;
                            }
                        } else {
                            self.arrived(None, &mut told).await;
                        }
                        return;
                    }
                    None => return,
                },
                Some(a) = told.recv() => self.arrived(Some(a), &mut told).await,
                pass = due, if room => self.fire(pass).await,
            }
        }
    }

    async fn add(&mut self, batch: Vec<(Message, u64, Option<ConfirmTicket>)>) {
        let mut records = Vec::new();
        let mut seqs = Vec::new();
        let mut confirms = Vec::new();
        for (msg, due, confirm) in batch {
            let seq = self.next_seq;
            self.next_seq += 1;
            if self.log.is_some() && msg.props.persistent() {
                records.push(encode_add(seq, due, &msg));
                seqs.push(seq);
            }
            self.pending.insert((due, seq), Held::new(msg));
            confirms.extend(confirm);
        }
        let mut ok = true;
        if let Some(log) = &self.log
            && !records.is_empty()
        {
            match log.append(records).await {
                Ok(first) => {
                    for (i, seq) in seqs.into_iter().enumerate() {
                        self.persisted.insert(seq, first + i as u64);
                        self.live_idx.insert(first + i as u64, seq);
                    }
                }
                Err(e) => {
                    warn!(exchange = %self.exchange, error = %e, "delayed log append failed");
                    ok = false;
                }
            }
        }
        for c in confirms {
            c.settle(ok);
        }
        self.update_bytes();
    }

    async fn fire(&mut self, pass: Pass) {
        let Some(vh) = self.vhost.upgrade() else { return };
        let Some(ex) = vh.exchange(&self.exchange) else { return };
        let now = crate::now_ms();
        if let Some(wait) = vh.pace.wait() {
            self.held_until = now + wait.as_millis() as u64;
            return;
        }
        let pass = Arc::new(pass);
        let mut due = Vec::new();
        let (mut copies, mut bytes) = (0, 0);
        while self.out.len() < FIRE
            && copies < FIRE
            && bytes < FIRE_BYTES
            && let Some(first) = self.pending.first_entry()
            && first.key().0 <= now
        {
            let ((_, seq), mut h) = first.remove_entry();
            h.tries += 1;
            h.pass = Some(pass.clone());
            let to = vh.route(&ex, &h.msg).iter().filter(|q| !h.at.contains(q)).count();
            copies += to;
            bytes += to.max(1) * h.msg.size();
            due.push(Handed { msg: h.msg.clone(), at: h.at.clone(), tries: h.tries, keep: false, tell: Tell::new(seq, &self.tell) });
            self.out.insert(seq, h);
        }
        vh.send_due(&ex, due).await;
        self.update_bytes();
    }

    /// Forget what has arrived, and try the rest again later.
    async fn arrived(&mut self, first: Option<(u64, Arrived)>, told: &mut mpsc::UnboundedReceiver<(u64, Arrived)>) {
        let mut done = Vec::new();
        // Let go of below, once the log has it.
        let mut passes = Vec::new();
        let mut next = first;
        while let Some((seq, a)) = next.take().or_else(|| told.try_recv().ok()) {
            let Some(mut h) = self.out.remove(&seq) else { continue };
            passes.extend(h.pass.take());
            if a.done {
                if let Some(idx) = self.persisted.remove(&seq) {
                    self.live_idx.remove(&idx);
                    done.push(seq);
                }
                continue;
            }
            for q in a.at {
                if !h.at.contains(&q) {
                    h.at.push(q);
                }
            }
            self.pending.insert((crate::now_ms() + wait_after(h.tries).as_millis() as u64, seq), h);
        }
        if let Some(log) = &self.log
            && !done.is_empty()
        {
            let _ = log.append(vec![encode_remove(&done)]).await;
            let (_, next) = log.bounds();
            let oldest = self.live_idx.first_key_value().map(|(i, _)| *i).unwrap_or(next);
            let _ = log.truncate_prefix(oldest).await;
        }
        drop(passes);
        self.update_bytes();
    }
}

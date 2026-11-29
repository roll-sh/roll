//! RFC 2136 dynamic updates signed with TSIG (RFC 8945), for ACME dns-01 records on self-hosted
//! DNS (BIND, Knot, PowerDNS, Windows DNS): a TXT value added at a name in one zone, waited on
//! until the server answers with it, and removed by its value again (other values of the name stay,
//! another ACME client's included: an RFC 2136 delete names the one value).
//!
//! - Every message is signed with the key, and every answer is believed only once its TSIG verifies
//!   (its MAC over the request's, and its time within the fudge). A refusal of the key comes
//!   unsigned (RFC 8945 §5.3.2), so an unsigned answer is only ever taken as an error.
//! - Each exchange within [`TIMEOUT`], one after another on one TCP connection to a server, kept
//!   from one exchange to the next (RFC 1035 §4.2.2, RFC 7766 §6.2.1: each message after its
//!   length, each signed and verified on its own), so a step over many names costs one handshake,
//!   not one a name. An answer over [`MAX_MESSAGE`] bytes is refused, and what is read is read as
//!   it arrives: the length the server sends only bounds it.
//! - The server is the tenant's, so it sets how long each exchange takes: one client's exchanges,
//!   waits and lookups all spend one budget ([`Rfc2136::with_budget`]: [`CHECK_BUDGET`] for a
//!   check, [`ORDER_BUDGET`] for an order's DNS work), each exchange within what's left of it, and
//!   past it every step fails at once, saying so. A third of it is kept for removing values, so a
//!   server slow to take them still gets asked.
//! - Before the CA looks, the zone's nameservers (its NS set, as the primary answers it) are each
//!   asked until they serve every value added ([`Rfc2136::with_nameservers`]), as lego's and
//!   cert-manager's propagation checks ask the zone's authoritative servers: in a hidden-primary
//!   setup the CA asks the secondaries, and a slow transfer would fail the validation.
//! - The caller resolves names: this crate dials the addresses it's given (rolld's resolve public
//!   addresses only). Errors name the server, the step and the server's answer, never the key's
//!   secret.

use anyhow::{Context as _, anyhow, bail, ensure};
use hickory_proto::op::{Message, MessageType, Query, ResponseCode, update_message};
use hickory_proto::rr::rdata::TXT;
use hickory_proto::rr::rdata::tsig::{TsigAlgorithm, TsigError};
use hickory_proto::rr::{Name, RData, Record, RecordSet, RecordType, TSigner};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The largest message sent or answer read: a TXT name's values or a zone's SOA fit in far less.
pub const MAX_MESSAGE: usize = 16 * 1024;
/// How long one exchange (connect, send, answer) may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The TSIG algorithms taken (RFC 8945's recommended one, and SHA-512).
pub const ALGORITHMS: &[&str] = &["hmac-sha256", "hmac-sha512"];
/// A check's budget: the zone's SOA, and a probe added and removed at each name.
pub const CHECK_BUDGET: Duration = Duration::from_secs(60);
/// An order's DNS budget: its values added, waited on at every nameserver, and removed.
pub const ORDER_BUDGET: Duration = Duration::from_secs(180);
/// The most nameservers waited on (a zone has a few; the root has 13).
pub const MAX_NAMESERVERS: usize = 16;
/// The value a check adds and removes at each name: always the same, so a probe a check left
/// behind (its remove lost, or timed out) is removed by the next check of that name.
pub const PROBE: &str = "roll-check";
const TTL: u32 = 60;
/// How far apart the two clocks may be (RFC 8945 recommends 300 s).
const FUDGE: u16 = 300;

/// A nameserver's addresses (at port 53), from its name: the caller's resolver.
pub type Resolve = Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = anyhow::Result<Vec<SocketAddr>>> + Send>> + Send + Sync>;

/// A zone on one server, updated with one TSIG key.
pub struct Rfc2136 {
    server: SocketAddr,
    zone: Name,
    signer: TSigner,
    /// Values added and not yet seen served ([`Rfc2136::settle`]).
    pending: Mutex<Vec<(Name, String)>>,
    poll: Duration,
    budget: Duration,
    /// What this client's exchanges, lookups and waits took so far.
    spent: Mutex<Duration>,
    /// Resolves the zone's nameservers, to wait for each; none: only the server is waited for.
    nameservers: Option<Resolve>,
    /// The connection the last exchange left open, and to where ([`Rfc2136::send`]).
    conn: Mutex<Option<(SocketAddr, TcpStream)>>,
}

impl std::fmt::Debug for Rfc2136 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rfc2136").field("server", &self.server).field("zone", &self.zone.to_string()).finish_non_exhaustive()
    }
}

/// `name` as an absolute name, lowercased (a TSIG key's name is signed in its canonical form).
fn absolute(name: &str) -> anyhow::Result<Name> {
    let mut n = Name::from_ascii(name.trim().trim_end_matches('.')).map_err(|_| anyhow!("RFC 2136: {name:?} isn't a DNS name"))?.to_lowercase();
    n.set_fqdn(true);
    Ok(n)
}

fn txt_set(name: &Name, value: &str, ttl: u32) -> RecordSet {
    let mut set = RecordSet::with_ttl(name.clone(), RecordType::TXT, ttl);
    set.insert(Record::from_rdata(name.clone(), ttl, RData::TXT(TXT::new(vec![value.to_string()]))), 0);
    set
}

fn tsig_error(e: &TsigError) -> &'static str {
    match e {
        TsigError::BadSig => "BADSIG: the key's secret or algorithm isn't the server's",
        TsigError::BadKey => "BADKEY: the server has no key of this name and algorithm",
        TsigError::BadTime => "BADTIME: the server's clock and roll's are more than 5 minutes apart",
        TsigError::BadTrunc => "BADTRUNC",
        TsigError::Unknown(_) => "a TSIG error",
    }
}

impl Rfc2136 {
    /// `algorithm`: one of [`ALGORITHMS`]; `secret`: the key's bytes (tsig-keygen prints them in
    /// base64).
    pub fn new(server: SocketAddr, zone: &str, key_name: &str, algorithm: &str, secret: &[u8]) -> anyhow::Result<Self> {
        let algorithm = match algorithm {
            "hmac-sha256" => TsigAlgorithm::HmacSha256,
            "hmac-sha512" => TsigAlgorithm::HmacSha512,
            a => bail!("RFC 2136: the TSIG algorithm is one of {}, not {a:?}", ALGORITHMS.join(", ")),
        };
        ensure!(!secret.is_empty(), "RFC 2136: the TSIG secret is empty");
        let signer = TSigner::new(secret.to_vec(), algorithm, absolute(key_name)?, FUDGE).map_err(|e| anyhow!("RFC 2136: TSIG: {e}"))?;
        Ok(Self { server, zone: absolute(zone)?, signer, pending: Mutex::default(), poll: Duration::from_secs(1), budget: ORDER_BUDGET, spent: Mutex::default(), nameservers: None, conn: Mutex::default() })
    }

    /// How often an added value is looked for until it's served.
    pub fn with_poll(mut self, every: Duration) -> Self {
        self.poll = every;
        self
    }

    /// How long this client's work may take in all ([`ORDER_BUDGET`] unless set).
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Wait for the zone's nameservers too, each found through `resolve` ([`Rfc2136::settle`]).
    pub fn with_nameservers(mut self, resolve: Resolve) -> Self {
        self.nameservers = Some(resolve);
        self
    }

    /// What's left of the budget: adds, reads and waits may spend two thirds of it, removals all.
    fn left(&self, removal: bool) -> Duration {
        let cap = if removal { self.budget } else { self.budget - self.budget / 3 };
        cap.saturating_sub(*self.spent.lock().unwrap())
    }

    fn over_budget(&self, what: &str) -> anyhow::Error {
        anyhow!("RFC 2136: {what}: {} answers too slowly: past roll's {} s for this work", self.server, self.budget.as_secs_f64())
    }

    /// `step` within what's left of the budget and [`TIMEOUT`], its time spent from the budget.
    async fn timed<T>(&self, removal: bool, what: &str, who: impl std::fmt::Display, step: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        let left = self.left(removal);
        if left.is_zero() {
            return Err(self.over_budget(what));
        }
        let start = Instant::now();
        let r = tokio::time::timeout(left.min(TIMEOUT), step).await;
        *self.spent.lock().unwrap() += start.elapsed();
        match r {
            Ok(r) => r,
            Err(_) if left < TIMEOUT => Err(self.over_budget(what)),
            Err(_) => bail!("RFC 2136: {what}: {who} didn't answer within {} s", TIMEOUT.as_secs()),
        }
    }

    /// Wait `poll` before looking again, from the budget (`false`: none left for it).
    async fn wait(&self) -> bool {
        if self.left(false) <= self.poll {
            return false;
        }
        tokio::time::sleep(self.poll).await;
        *self.spent.lock().unwrap() += self.poll;
        true
    }

    /// `name` as a name in the zone, or why it isn't one.
    fn in_zone(&self, name: &str) -> anyhow::Result<Name> {
        let n = absolute(name)?;
        ensure!(self.zone.zone_of(&n), "RFC 2136: {name} isn't in zone {}", self.zone);
        Ok(n)
    }

    /// Add `value` to `name`'s TXT record set (the set's other values stay).
    pub async fn add_txt(&self, name: &str, value: &str) -> anyhow::Result<()> {
        let n = self.in_zone(name)?;
        self.exchange(update_message::append(txt_set(&n, value, TTL), self.zone.clone(), false, false), &format!("add TXT {name}")).await?;
        self.pending.lock().unwrap().push((n, value.to_string()));
        Ok(())
    }

    /// Remove `value` from `name`'s TXT record set, and nothing else (no such value: nothing).
    pub async fn remove_txt(&self, name: &str, value: &str) -> anyhow::Result<()> {
        let n = self.in_zone(name)?;
        self.remove_at(&n, value, &format!("remove TXT {name}")).await
    }

    async fn remove_at(&self, name: &Name, value: &str, what: &str) -> anyhow::Result<()> {
        self.exchange_taking(update_message::delete_by_rdata(txt_set(name, value, 0), self.zone.clone(), false), what, &[ResponseCode::NoError], true).await.map(drop)
    }

    /// `name`'s TXT values as the server answers them.
    pub async fn txt(&self, name: &str) -> anyhow::Result<Vec<String>> {
        let n = self.in_zone(name)?;
        self.txt_at(&n).await
    }

    async fn txt_at(&self, name: &Name) -> anyhow::Result<Vec<String>> {
        // A name with no records left is NXDOMAIN: no values, as an empty answer is.
        let answer = self.query(name, RecordType::TXT, &format!("read TXT {name}"), &[ResponseCode::NoError, ResponseCode::NXDomain]).await?;
        Ok(txt_values(&answer, name))
    }

    /// Wait, within the budget, until the server answers with every value added so far (it's the
    /// zone's primary, so it serves them at once unless the update went somewhere else), then
    /// until each of the zone's nameservers does ([`Rfc2136::with_nameservers`]). A nameserver
    /// that hasn't by then fails the order before the CA looks.
    /// A name added more than once (a name and its wildcard share one) is read once a look for all
    /// of its values. The connections are closed after: the CA looks next, which takes a while.
    pub async fn settle(&self) -> anyhow::Result<()> {
        let r = self.settle_inner().await;
        self.hang_up();
        r
    }

    async fn settle_inner(&self) -> anyhow::Result<()> {
        let mut pending: Vec<(Name, Vec<String>)> = vec![];
        for (name, value) in std::mem::take(&mut *self.pending.lock().unwrap()) {
            match pending.iter_mut().find(|(n, _)| *n == name) {
                Some((_, values)) => values.push(value),
                None => pending.push((name, vec![value])),
            }
        }
        let all = |got: Vec<String>, values: &[String]| values.iter().all(|v| got.contains(v));
        for (name, values) in &pending {
            while !all(self.txt_at(name).await?, values) {
                ensure!(self.wait().await, "RFC 2136: {} doesn't answer TXT {name} with every value added within roll's {} s", self.server, self.budget.as_secs_f64());
            }
        }
        let Some(resolve) = &self.nameservers else { return Ok(()) };
        let ns = self.query(&self.zone, RecordType::NS, "read the zone's NS set", &[ResponseCode::NoError]).await?;
        let mut names: Vec<Name> = ns.answers.iter().filter(|r| r.name == self.zone).filter_map(|r| if let RData::NS(n) = &r.data { Some(n.0.to_lowercase()) } else { None }).collect();
        names.sort();
        names.dedup();
        ensure!(names.len() <= MAX_NAMESERVERS, "RFC 2136: zone {} has {} nameservers, more than roll waits for ({MAX_NAMESERVERS})", self.zone, names.len());
        for host in names {
            let what = format!("find nameserver {host}");
            let mut addrs = self.timed(false, &what, &host, async { resolve(host.to_string()).await.with_context(|| format!("RFC 2136: {what}")) }).await?;
            ensure!(!addrs.is_empty(), "RFC 2136: {what}: it has no address");
            for (name, values) in &pending {
                while !all(self.served_at(&host, &mut addrs, name).await?, values) {
                    ensure!(self.wait().await, "RFC 2136: nameserver {host} doesn't serve TXT {name} with every value added within roll's {} s (is the zone transferred to it?)", self.budget.as_secs_f64());
                }
            }
        }
        Ok(())
    }

    /// `name`'s TXT values as nameserver `host` serves them, unsigned (only ever read for the
    /// value): from its first address that answers, which goes first in `addrs` for the next read.
    async fn served_at(&self, host: &Name, addrs: &mut [SocketAddr], name: &Name) -> anyhow::Result<Vec<String>> {
        let what = format!("read TXT {name} at nameserver {host}");
        let mut last = None;
        for i in 0..addrs.len() {
            let addr = addrs[i];
            let mut m = Message::query();
            m.metadata.recursion_desired = false;
            m.add_query(Query::query(name.clone(), RecordType::TXT));
            let bytes = m.to_vec().map_err(|e| anyhow!("RFC 2136: {what}: {e}"))?;
            match self.timed(false, &what, addr, async { self.send(addr, &bytes).await.map_err(|e| anyhow!("RFC 2136: {what}: {addr}: {e}")) }).await {
                Ok(answer) => {
                    addrs[..=i].rotate_right(1);
                    let parsed = Message::from_vec(&answer).map_err(|e| anyhow!("RFC 2136: {what}: {addr}'s answer doesn't parse: {e}"))?;
                    ensure!(parsed.metadata.id == m.metadata.id && parsed.metadata.message_type == MessageType::Response, "RFC 2136: {what}: {addr} answered another message");
                    let code = parsed.metadata.response_code;
                    ensure!(matches!(code, ResponseCode::NoError | ResponseCode::NXDomain), "RFC 2136: {what}: {addr} answered {code}");
                    return Ok(txt_values(&parsed, name));
                }
                // Out of budget is the order's end; an address that doesn't answer, the next one.
                Err(e) if self.left(false).is_zero() => return Err(e),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("RFC 2136: {what}: it has no address")))
    }

    /// Whether the key may write `records` (`_acme-challenge` names) in the zone: the server
    /// answers the zone's SOA as its authority, and [`PROBE`] added at each name is removed again
    /// (only an update shows an update is allowed: BIND's and Knot's policies are per name). A
    /// probe an earlier check left is the same value, so adding it is nothing and this removes it.
    /// A name given twice (a name and its wildcard share one) is probed once.
    pub async fn check(&self, records: &[String]) -> anyhow::Result<()> {
        let soa = self.query(&self.zone, RecordType::SOA, "read the zone's SOA", &[ResponseCode::NoError]).await?;
        let has_soa = soa.answers.iter().any(|r| r.name == self.zone && matches!(r.data, RData::SOA(_)));
        ensure!(soa.metadata.authoritative && has_soa, "RFC 2136: {} isn't the authority for zone {}", self.server, self.zone);
        let mut probed: Vec<Name> = Vec::with_capacity(records.len());
        for name in records {
            let n = self.in_zone(name)?;
            if probed.contains(&n) {
                continue;
            }
            probed.push(n.clone());
            // Refused: nothing was added. Otherwise the server may have taken it whatever roll heard.
            let added = self.exchange(update_message::append(txt_set(&n, PROBE, TTL), self.zone.clone(), false, false), &format!("add a probe TXT {name}")).await.map(drop);
            if let Err(e) = &added
                && e.is::<Refused>()
            {
                return added;
            }
            let removed = self.remove_at(&n, PROBE, &format!("remove the probe TXT {name}")).await;
            if let Err(e) = added.and(removed) {
                return Err(e.context(format!("a probe value {PROBE:?} may be left at {name} until the next check removes it")));
            }
        }
        Ok(())
    }

    async fn query(&self, name: &Name, kind: RecordType, what: &str, taken: &[ResponseCode]) -> anyhow::Result<Message> {
        let mut m = Message::query();
        m.metadata.recursion_desired = false;
        m.add_query(Query::query(name.clone(), kind));
        self.exchange_taking(m, what, taken, false).await
    }

    /// Sign `msg`, send it, and the answer once its TSIG verifies (an error answer as an error).
    async fn exchange(&self, msg: Message, what: &str) -> anyhow::Result<Message> {
        self.exchange_taking(msg, what, &[ResponseCode::NoError], false).await
    }

    /// [`Rfc2136::exchange`], taking the answers whose code is one of `taken`; a `removal` may
    /// spend the part of the budget kept for it.
    async fn exchange_taking(&self, mut msg: Message, what: &str, taken: &[ResponseCode], removal: bool) -> anyhow::Result<Message> {
        let server = self.server;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).context("the clock")?.as_secs();
        let mut verifier = msg.finalize(&self.signer, now).map_err(|e| anyhow!("RFC 2136: {what}: signing: {e}"))?.ok_or_else(|| anyhow!("RFC 2136: {what}: signing gave no verifier"))?;
        let bytes = msg.to_vec().map_err(|e| anyhow!("RFC 2136: {what}: {e}"))?;
        ensure!(bytes.len() <= MAX_MESSAGE, "RFC 2136: {what}: the message is over {MAX_MESSAGE} bytes");
        let answer = self.timed(removal, what, server, async { self.send(server, &bytes).await.map_err(|e| anyhow!("RFC 2136: {what}: {server}: {e}")) }).await?;
        let parsed = Message::from_vec(&answer).map_err(|e| anyhow!("RFC 2136: {what}: {server}'s answer doesn't parse: {e}"))?;
        ensure!(parsed.metadata.id == msg.metadata.id && parsed.metadata.message_type == MessageType::Response, "RFC 2136: {what}: {server} answered another message");
        let code = parsed.metadata.response_code;
        if !taken.contains(&code) {
            let tsig = parsed.signature.as_ref().and_then(|s| s.data.error.as_ref()).map(|e| format!(", {}", tsig_error(e))).unwrap_or_default();
            return Err(Refused(format!("RFC 2136: {what}: {server} answered {code}{tsig}")).into());
        }
        verifier.verify(&answer).map_err(|e| anyhow!("RFC 2136: {what}: {server}'s answer isn't signed with the key: {e}"))?;
        Ok(parsed)
    }
}

/// An answer refusing a message: the server didn't apply it.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// `name`'s TXT values in `answer`.
fn txt_values(answer: &Message, name: &Name) -> Vec<String> {
    answer
        .answers
        .iter()
        .filter(|r| r.name == *name)
        .filter_map(|r| match &r.data {
            RData::TXT(t) => Some(String::from_utf8_lossy(&t.txt_data.iter().flat_map(|s| s.iter().copied()).collect::<Vec<u8>>()).into_owned()),
            _ => None,
        })
        .collect()
}

/// Why an exchange on a connection failed: `Unanswered`, before any of an answer came (a kept
/// connection the server closed while it was idle fails so).
enum Failed {
    Unanswered(std::io::Error),
    Other(anyhow::Error),
}

impl From<Failed> for anyhow::Error {
    fn from(f: Failed) -> Self {
        match f {
            Failed::Unanswered(e) => e.into(),
            Failed::Other(e) => e,
        }
    }
}

impl Rfc2136 {
    /// One exchange with `addr` over TCP, on the connection the last exchange with it left open, or
    /// a new one. A kept connection that fails before any of the answer comes is one the server
    /// closed (RFC 7766 §6.2.3 lets it, idle), so the message goes once more on a new connection:
    /// reading, or adding or removing one value, twice is the same as once. A connection is kept
    /// only once it answered whole; a failed or cancelled exchange closes it, so a late answer is
    /// never read as the next one's.
    async fn send(&self, addr: SocketAddr, bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut framed = Vec::with_capacity(bytes.len() + 2);
        framed.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        framed.extend_from_slice(bytes);
        let kept = self.conn.lock().unwrap().take().filter(|(a, _)| *a == addr).map(|(_, tcp)| tcp);
        let (mut tcp, answer) = match kept {
            Some(mut tcp) => match on(&mut tcp, &framed).await {
                Err(Failed::Unanswered(_)) => {
                    let mut tcp = TcpStream::connect(addr).await?;
                    let answer = on(&mut tcp, &framed).await;
                    (tcp, answer)
                }
                answer => (tcp, answer),
            },
            None => {
                let mut tcp = TcpStream::connect(addr).await?;
                let answer = on(&mut tcp, &framed).await;
                (tcp, answer)
            }
        };
        let answer = answer?;
        // Kept only with nothing more to read: bytes no message asked for are never taken as the
        // next one's answer, and a connection the server closed is not kept.
        let mut more = [0u8; 1];
        if matches!(tcp.try_read(&mut more), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock) {
            *self.conn.lock().unwrap() = Some((addr, tcp));
        }
        Ok(answer)
    }

    /// Close the kept connection.
    fn hang_up(&self) {
        drop(self.conn.lock().unwrap().take());
    }
}

/// One message and its answer on `tcp` (RFC 1035 §4.2.2: each after its two-byte length).
async fn on(tcp: &mut TcpStream, framed: &[u8]) -> Result<Vec<u8>, Failed> {
    tcp.write_all(framed).await.map_err(Failed::Unanswered)?;
    let mut len = [0u8; 2];
    tcp.read_exact(&mut len).await.map_err(Failed::Unanswered)?;
    let len = u16::from_be_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(Failed::Other(anyhow!("an answer over {MAX_MESSAGE} bytes")));
    }
    let mut out = Vec::new();
    (&mut *tcp).take(len as u64).read_to_end(&mut out).await.map_err(|e| Failed::Other(e.into()))?;
    if out.len() != len {
        return Err(Failed::Other(anyhow!("the answer ended after {} of its {len} bytes", out.len())));
    }
    Ok(out)
}

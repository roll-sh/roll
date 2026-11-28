//! RFC 2136 dynamic updates signed with TSIG (RFC 8945), for ACME dns-01 records on self-hosted
//! DNS (BIND, Knot, PowerDNS, Windows DNS): a TXT value added at a name in one zone, waited on
//! until the server answers with it, and removed by its value again (other values of the name stay,
//! another ACME client's included: an RFC 2136 delete names the one value).
//!
//! - Every message is signed with the key, and every answer is believed only once its TSIG verifies
//!   (its MAC over the request's, and its time within the fudge). A refusal of the key comes
//!   unsigned (RFC 8945 §5.3.2), so an unsigned answer is only ever taken as an error.
//! - One TCP connection per exchange, within [`TIMEOUT`]. An answer over [`MAX_MESSAGE`] bytes is
//!   refused, and what is read is read as it arrives: the length the server sends only bounds it.
//! - The caller resolves the server: this crate dials the address it's given (rolld's resolve
//!   public addresses only). Errors name the server, the step and the server's answer, never the
//!   key's secret.

use anyhow::{Context as _, anyhow, bail, ensure};
use hickory_proto::op::{Message, MessageType, Query, ResponseCode, update_message};
use hickory_proto::rr::rdata::TXT;
use hickory_proto::rr::rdata::tsig::{TsigAlgorithm, TsigError};
use hickory_proto::rr::{Name, RData, Record, RecordSet, RecordType, TSigner};
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The largest message sent or answer read: a TXT name's values or a zone's SOA fit in far less.
pub const MAX_MESSAGE: usize = 16 * 1024;
/// How long one exchange (connect, send, answer) may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The TSIG algorithms taken (RFC 8945's recommended one, and SHA-512).
pub const ALGORITHMS: &[&str] = &["hmac-sha256", "hmac-sha512"];
const TTL: u32 = 60;
/// How far apart the two clocks may be (RFC 8945 recommends 300 s).
const FUDGE: u16 = 300;

/// A zone on one server, updated with one TSIG key.
pub struct Rfc2136 {
    server: SocketAddr,
    zone: Name,
    signer: TSigner,
    /// Values added and not yet seen served ([`Rfc2136::settle`]).
    pending: Mutex<Vec<(Name, String)>>,
    poll: Duration,
    within: Duration,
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
        Ok(Self { server, zone: absolute(zone)?, signer, pending: Mutex::default(), poll: Duration::from_secs(1), within: Duration::from_secs(60) })
    }

    /// How often an added value is looked for, and how long it may take to be served.
    pub fn with_poll(mut self, every: Duration, within: Duration) -> Self {
        (self.poll, self.within) = (every, within);
        self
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
        self.exchange(update_message::delete_by_rdata(txt_set(&n, value, 0), self.zone.clone(), false), &format!("remove TXT {name}")).await.map(drop)
    }

    /// `name`'s TXT values as the server answers them.
    pub async fn txt(&self, name: &str) -> anyhow::Result<Vec<String>> {
        let n = self.in_zone(name)?;
        self.txt_at(&n).await
    }

    async fn txt_at(&self, name: &Name) -> anyhow::Result<Vec<String>> {
        // A name with no records left is NXDOMAIN: no values, as an empty answer is.
        let answer = self.query(name, RecordType::TXT, &format!("read TXT {name}"), &[ResponseCode::NoError, ResponseCode::NXDomain]).await?;
        Ok(answer
            .answers
            .iter()
            .filter(|r| r.name == *name)
            .filter_map(|r| match &r.data {
                RData::TXT(t) => Some(String::from_utf8_lossy(&t.txt_data.iter().flat_map(|s| s.iter().copied()).collect::<Vec<u8>>()).into_owned()),
                _ => None,
            })
            .collect())
    }

    /// Wait until the server answers with every value added so far, within the bound
    /// ([`Rfc2136::with_poll`]): it's the zone's primary, so it serves them at once unless the
    /// update went somewhere else.
    pub async fn settle(&self) -> anyhow::Result<()> {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap());
        let deadline = Instant::now() + self.within;
        for (name, value) in pending {
            while !self.txt_at(&name).await?.contains(&value) {
                ensure!(Instant::now() + self.poll <= deadline, "RFC 2136: {} doesn't answer TXT {name} with the added value within {} s", self.server, self.within.as_secs());
                tokio::time::sleep(self.poll).await;
            }
        }
        Ok(())
    }

    /// Whether the key may write `records` (`_acme-challenge` names) in the zone: the server
    /// answers the zone's SOA as its authority, and a probe value added at each name is removed
    /// again (only an update shows an update is allowed: BIND's and Knot's policies are per name).
    pub async fn check(&self, records: &[String]) -> anyhow::Result<()> {
        let soa = self.query(&self.zone, RecordType::SOA, "read the zone's SOA", &[ResponseCode::NoError]).await?;
        let has_soa = soa.answers.iter().any(|r| r.name == self.zone && matches!(r.data, RData::SOA(_)));
        ensure!(soa.metadata.authoritative && has_soa, "RFC 2136: {} isn't the authority for zone {}", self.server, self.zone);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        for (i, name) in records.iter().enumerate() {
            let probe = format!("roll-check-{nanos:x}-{i}");
            let n = self.in_zone(name)?;
            self.exchange(update_message::append(txt_set(&n, &probe, TTL), self.zone.clone(), false, false), &format!("add a probe TXT {name}")).await?;
            self.remove_txt(name, &probe).await?;
        }
        Ok(())
    }

    async fn query(&self, name: &Name, kind: RecordType, what: &str, taken: &[ResponseCode]) -> anyhow::Result<Message> {
        let mut m = Message::query();
        m.metadata.recursion_desired = false;
        m.add_query(Query::query(name.clone(), kind));
        self.exchange_taking(m, what, taken).await
    }

    /// Sign `msg`, send it, and the answer once its TSIG verifies (an error answer as an error).
    async fn exchange(&self, msg: Message, what: &str) -> anyhow::Result<Message> {
        self.exchange_taking(msg, what, &[ResponseCode::NoError]).await
    }

    /// [`Rfc2136::exchange`], taking the answers whose code is one of `taken`.
    async fn exchange_taking(&self, mut msg: Message, what: &str, taken: &[ResponseCode]) -> anyhow::Result<Message> {
        let server = self.server;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).context("the clock")?.as_secs();
        let mut verifier = msg.finalize(&self.signer, now).map_err(|e| anyhow!("RFC 2136: {what}: signing: {e}"))?.ok_or_else(|| anyhow!("RFC 2136: {what}: signing gave no verifier"))?;
        let bytes = msg.to_vec().map_err(|e| anyhow!("RFC 2136: {what}: {e}"))?;
        ensure!(bytes.len() <= MAX_MESSAGE, "RFC 2136: {what}: the message is over {MAX_MESSAGE} bytes");
        let answer = tokio::time::timeout(TIMEOUT, send(server, &bytes)).await.map_err(|_| anyhow!("RFC 2136: {what}: {server} didn't answer within {} s", TIMEOUT.as_secs()))?.map_err(|e| anyhow!("RFC 2136: {what}: {server}: {e}"))?;
        let parsed = Message::from_vec(&answer).map_err(|e| anyhow!("RFC 2136: {what}: {server}'s answer doesn't parse: {e}"))?;
        ensure!(parsed.metadata.id == msg.metadata.id && parsed.metadata.message_type == MessageType::Response, "RFC 2136: {what}: {server} answered another message");
        let code = parsed.metadata.response_code;
        if !taken.contains(&code) {
            let tsig = parsed.signature.as_ref().and_then(|s| s.data.error.as_ref()).map(|e| format!(", {}", tsig_error(e))).unwrap_or_default();
            bail!("RFC 2136: {what}: {server} answered {code}{tsig}");
        }
        verifier.verify(&answer).map_err(|e| anyhow!("RFC 2136: {what}: {server}'s answer isn't signed with the key: {e}"))?;
        Ok(parsed)
    }
}

/// One exchange over TCP (RFC 1035 §4.2.2: each message after its two-byte length).
async fn send(server: SocketAddr, bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut tcp = tokio::net::TcpStream::connect(server).await?;
    let mut framed = Vec::with_capacity(bytes.len() + 2);
    framed.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    framed.extend_from_slice(bytes);
    tcp.write_all(&framed).await?;
    let mut len = [0u8; 2];
    tcp.read_exact(&mut len).await?;
    let len = u16::from_be_bytes(len) as usize;
    ensure!(len <= MAX_MESSAGE, "an answer over {MAX_MESSAGE} bytes");
    let mut out = Vec::new();
    (&mut tcp).take(len as u64).read_to_end(&mut out).await?;
    ensure!(out.len() == len, "the answer ended after {} of its {len} bytes", out.len());
    Ok(out)
}

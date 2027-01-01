//! From a fresh socket to a logged-in client: greeting, TLS, which database, the password. All of
//! it without the database.

use crate::brake::Key;
use crate::engine::{Engine, SqlError};
use crate::io::{Broken, Io, Wire};
use crate::logins::{Login, network};
use crate::node::{Account, Node};
use crate::resume::{Resume, Rest};
use crate::told::tell;
use bytes::{Bytes, BytesMut};
use mysql_proto::auth::{self, Nonce};
use mysql_proto::handshake::{Answer, Greeting};
use mysql_proto::{Error, Writer, cap, handshake};
use futures::FutureExt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::SemaphorePermit;
use tokio::time::Instant;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ProtocolVersion;
use tokio_util::sync::CancellationToken;

/// A login doesn't wait longer than this to hear who pays for the database.
const PAYER_WITHIN: Duration = Duration::from_secs(1);
/// The most a login may say: names, a password, the client's attributes (64 KB of them, of which few are kept).
const MAX_LOGIN: usize = 80 << 10;
/// And its second answer, which is to a nonce: it has 32 bytes.
const MAX_ANSWER: usize = 1 << 10;
/// So long whoever is refused may take to read why, and to go.
const LAST_WORDS: Duration = Duration::from_secs(1);
/// utf8mb4_0900_ai_ci, as MySQL 8.4 greets.
pub(crate) const CHARSET: u8 = 255;

/// The database and the user a client means. The user may name the database (`app.my-…`), which
/// is the only way without a server name; else the server name does (`my-….mysql.example.com`,
/// `domain` being what follows its first label).
pub fn identify(user: &str, sni: Option<&str>, domain: Option<&str>) -> Option<(String, String)> {
    if let Some((name, db)) = user.rsplit_once('.')
        && is_id(db)
    {
        return Some((db.to_string(), name.to_string()));
    }
    let sni = sni?.to_ascii_lowercase();
    let label = match domain {
        Some(d) => sni.strip_suffix(d)?.strip_suffix('.')?,
        None => sni.split('.').next()?,
    };
    (!label.is_empty() && !label.contains('.')).then(|| (label.to_string(), user.to_string()))
}

/// Whether it looks like a database's id. (A user's name may have a dot in it too.)
pub(crate) fn is_id(s: &str) -> bool {
    s.strip_prefix("my-").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// What isn't there just now is there soon. At a login the state is that of a server that can't be reached: Connector/J, told
/// of several, goes on to the next one then, and gives up at any other. Not for a session that wakes: its connection stays,
/// and a pool throws away one that had such a state.
pub(crate) fn try_again(what: &str, login: bool) -> SqlError {
    SqlError::new(1105, if login { "08S01" } else { "HY000" }, format!("The database{what} just now: try again"))
}

pub(crate) fn denied(user: &str, peer: SocketAddr, password: bool) -> SqlError {
    SqlError::new(1045, "28000", format!("Access denied for user '{user}'@'{}' (using password: {})", peer.ip(), if password { "YES" } else { "NO" }))
}

fn broken(e: Broken) -> Option<SqlError> {
    match e {
        Broken::Gone => None,
        Broken::Protocol(e) => Some(protocol(e)),
        // Not before a login, and its own connection's fault after one.
        Broken::Full(_) => None,
    }
}

pub(crate) fn protocol(e: Error) -> SqlError {
    let (code, state) = e.code();
    SqlError::new(code, state, e.to_string())
}

/// Why a login ends: with something to tell the client, or nobody there.
type Refusal = Option<SqlError>;

impl<E: Engine> Node<E> {
    /// Log a client in on a socket it just opened (the PROXY header, if any, already read).
    /// `None`: it couldn't, and was told why. Give what comes back to [`Node::serve`], here or on
    /// the database's owner.
    pub async fn accept(self: &Arc<Self>, io: Io, peer: SocketAddr, tls: Option<&TlsAcceptor>) -> Option<(Io, Resume)> {
        // An IPv4 client is one, whichever socket it came to.
        let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
        let until = tokio::time::Instant::now() + self.cfg.handshake_timeout;
        let too_many = || SqlError::new(1040, "08004", "Too many connections");
        let too_long = || SqlError::new(1159, "08S01", "Got timeout reading communication packets");
        // From here until this returns: whatever is done for somebody whom nobody knows is done in a place.
        let place = match tokio::time::timeout_at(until, self.logins.enter(peer.ip())).await {
            Ok(Some(place)) => place,
            none => {
                last_words(io, None, &if none.is_ok() { too_many() } else { too_long() }).now_or_never();
                return None;
            }
        };
        let mut io = Some(io);
        let mut greeted = None;
        // Its own allocation: a login takes far more room than the connection does later.
        let login = Box::pin(self.login_now(&mut io, &mut greeted, peer, tls, &place, until));
        let refusal = tokio::select! {
            biased;
            _ = place.out.cancelled() => Some(too_many()),
            done = tokio::time::timeout_at(until, login) => match done {
                Ok(Ok(done)) => return Some(done),
                Ok(Err(refusal)) => refusal,
                Err(_) => Some(too_long()),
            },
        };
        if let (Some(e), Some(io)) = (refusal, io) {
            let mut said = Box::pin(last_words(io, greeted, &e));
            // (Whose place somebody else needs hears it if it takes that at once.)
            if (&mut said).now_or_never().is_none() {
                tokio::select! {
                    biased;
                    _ = place.out.cancelled() => {}
                    _ = tokio::time::timeout(LAST_WORDS, said) => {}
                }
            }
        }
        None
    }

    /// `io` is taken only to put another in its place or to give it back, so that there is one to
    /// refuse the client on; `seq` is the number of the next packet to it, once it is greeted.
    #[allow(clippy::too_many_arguments)]
    async fn login_now(self: &Arc<Self>, io: &mut Option<Io>, seq: &mut Option<u8>, peer: SocketAddr, tls: Option<&TlsAcceptor>, place: &Login<'_>, until: Instant) -> Result<(Io, Resume), Refusal> {
        let nonce = auth::nonce();
        // Not a counter: a connection keeps its id wherever its database goes.
        let id = u32::from_le_bytes(roll_crypto::random_array()) >> 1 | 1;
        let offered = cap::SERVER | if tls.is_some() { cap::SSL } else { 0 };
        let mut greeting = Writer::default();
        greeting.packet(|o| Greeting { version: &self.cfg.version, connection_id: id, nonce: &nonce, capabilities: offered, charset: CHARSET }.encode(o));
        // (Out of `io` meanwhile: no error can follow half a greeting.)
        let mut greets = io.take().ok_or(None)?;
        greets.write_all(&greeting.out).await.map_err(|_| None)?;
        greets.flush().await.map_err(|_| None)?;
        let first = io.insert(greets);
        *seq = Some(1);
        let mut answer = first_packet(first, 1, place).await?;
        *seq = Some(2);
        let mut sni = None;
        let mut secured = None;
        if Answer::decode(&answer.0, offered) == Ok(Answer::Tls) {
            let (Some(tls), Some(plain)) = (tls, io.take()) else { return Err(None) };
            let stream = tls.accept(plain).await.map_err(|e| {
                tracing::debug!(%peer, error = %e, "mysql: TLS failed");
                None
            })?;
            sni = stream.get_ref().1.server_name().map(str::to_string);
            let session = stream.get_ref().1;
            let version = session.protocol_version().map_or("", |v| if v == ProtocolVersion::TLSv1_2 { "TLSv1.2" } else { "TLSv1.3" });
            let cipher = session.negotiated_cipher_suite().map(|s| openssl_name(s.suite().as_str().unwrap_or_default()));
            secured = Some((version.to_string(), cipher.unwrap_or_default()));
            let first = io.insert(Box::new(stream));
            answer = first_packet(first, 2, place).await?;
            *seq = Some(3);
        }
        let said = Answer::decode(&answer.0, offered);
        // (What it was read from goes, before anything else is waited for.)
        drop(answer);
        let login = match said {
            Ok(Answer::Login(login)) => login,
            Ok(Answer::TooOld) => return Err(Some(SqlError::new(1251, "08004", "Client does not support authentication protocol requested by server; consider upgrading MySQL client"))),
            Ok(Answer::Tls) | Err(_) => return Err(Some(SqlError::new(1043, "08S01", "Bad handshake"))),
        };
        if self.cfg.require_tls && secured.is_none() {
            return Err(Some(SqlError::new(3159, "HY000", "Connections using insecure transport are prohibited while --require_secure_transport=ON.")));
        }
        let default = || Some((self.cfg.default_database.clone()?, login.user.clone()));
        let Some((db, user)) = identify(&login.user, sni.as_deref(), self.cfg.domain.as_deref()).or_else(default) else {
            let mut e = denied(&login.user, peer, !login.auth.is_empty());
            e.message.push_str(": which database? Connect to its own host name over TLS, or give the user as <user>.<database id>");
            return Err(Some(e));
        };
        let handshake::Login { capabilities, charset, auth: had, database, plugin, attributes, zstd_level, .. } = login;
        let mut wire = Wire::new(io.take().ok_or(None)?, CancellationToken::new());
        wire.input.get_mut().packets.seq = seq.unwrap_or(0);
        wire.output.packets.seq = seq.unwrap_or(0);
        let checked = self.check(&mut wire, peer, secured.is_some(), &db, &user, false, Some((&plugin, &had, &nonce)), until).await;
        *seq = Some(wire.output.packets.seq);
        let unsent = std::mem::take(&mut wire.output.packets.out);
        let (mut stream, unread) = wire.into_io();
        let account = match checked {
            Ok(account) => account,
            Err(refusal) => {
                *io = Some(stream);
                return Err(refusal);
            }
        };
        stream.write_all(&unsent).await.map_err(|_| None)?;
        stream.flush().await.map_err(|_| None)?;
        Ok((
            stream,
            Resume {
                id,
                db,
                who: account.who,
                user,
                peer,
                tls: secured,
                stamp: auth::stamp(&account.verifier),
                host: account.host,
                account: account.id,
                most: account.most,
                max_connections: account.max_connections,
                capabilities,
                zstd_level,
                session: Rest::New { charset, schema: database, attributes },
                command: Bytes::new(),
                seq: seq.unwrap_or(0),
                frames: 0,
                plain: unread.plain,
                raw: BytesMut::new(),
            },
        ))
    }

    /// Check a client's password against the catalog. `had` is what it sent with its login: the
    /// plugin it answered as, its answer, and the nonce that was for. What the client must see
    /// before the OK is left unsent in `wire`. A `customer` had logged in here before.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn check(&self, wire: &mut Wire, peer: SocketAddr, tls: bool, db: &str, user: &str, customer: bool, had: Option<(&str, &[u8], &Nonce)>, until: Instant) -> Result<Account, Refusal> {
        // After too many wrong ones this waits, before anybody is asked about the user.
        let tries = Key::new(peer.ip(), db, user);
        let mut turn = self.brake.enter(&tries, until).await.map_err(Some)?;
        let look = async || {
            let q = (db.to_string(), user.to_string());
            let known = match customer {
                true => self.customers.ask(q, None).await,
                false => self.strangers.ask(q, Some(network(peer.ip()))).await,
            };
            let known = known.map_err(|e| {
                tracing::warn!(db, error = %e, "mysql: the catalog couldn't be read");
                Some(try_again("'s users couldn't be read", true))
            })?;
            Ok::<_, Refusal>(known.account(peer.ip(), tls))
        };
        let mut account = look().await?;
        let no = |password| Some(denied(user, peer, password));
        let new;
        let (nonce, answer) = match had {
            Some((auth::CACHING_SHA2, answer, nonce)) => (nonce, Bytes::copy_from_slice(answer)),
            _ => {
                new = auth::nonce();
                let answer = wire.ask(|o| auth::switch(o, auth::CACHING_SHA2, &new), MAX_ANSWER).await.map_err(broken)?;
                (&new, answer)
            }
        };
        if answer.is_empty() || answer[..] == [0] {
            return Err(no(false));
        }
        // One of its tries for the comparison, which only a wrong password costs. (Who had to wait for one looks again: that took seconds.)
        let turn = match turn.take().or_else(|| self.brake.take(&tries)) {
            Some(turn) => turn,
            None => {
                let turn = self.brake.wait(&tries, until).await.map_err(Some)?;
                account = look().await?;
                turn
            }
        };
        // Nobody learns whether the database or the user exists: both look like a wrong password, and take as long.
        let verifier = account.as_ref().map_or([0; 32], |a| a.verifier);
        let right = auth::check(&verifier, nonce, &answer);
        let before = account.as_ref().and_then(|a| Some((a.id, a.before?)));
        let old = auth::check(&before.map_or([0; 32], |(_, b)| b.verifier), nonce, &answer);
        let Some(mut account) = account.filter(|_| right) else {
            if let Some((id, before)) = before.filter(|_| old) {
                // An old worker's, as a rule. It was no guess.
                crate::told::an_old_password();
                let (catalog, db) = (self.catalog.clone(), db.to_string());
                tokio::spawn(async move { catalog.tried_old(&db, id, &before).await });
            } else {
                self.guessed.look(db, turn.wrong());
            }
            return Err(no(true));
        };
        turn.right();
        // (Many log in again at once when a node stops. Without an answer they come in all the same, and their first wake asks.)
        account.who = match tokio::time::timeout(PAYER_WITHIN, self.payers.ask(db.to_string(), None)).await {
            Ok(Ok(who)) => (*who).clone(),
            _ => None,
        };
        wire.output.packets.packet(|o| o.extend_from_slice(auth::FAST_OK));
        Ok(account)
    }
}

/// A cipher suite as OpenSSL calls it, and with it every tool that shows `Ssl_cipher`: rustls has the
/// RFCs' names.
fn openssl_name(suite: &str) -> String {
    if let Some(rest) = suite.strip_prefix("TLS13_") {
        return format!("TLS_{rest}");
    }
    let name = suite.trim_start_matches("TLS_").replace("_WITH_", "_").replace("AES_", "AES").replace('_', "-");
    name.strip_suffix("-POLY1305-SHA256").map_or(name.clone(), |n| format!("{n}-POLY1305"))
}

/// Tells a client why it can't come in, and lets it read that before the socket closes.
async fn last_words(io: Io, seq: Option<u8>, e: &SqlError) {
    let mut w = Writer { out: Vec::new(), seq: seq.unwrap_or(0) };
    tell(&mut w, e, seq.is_some());
    let mut wire = Wire::new(io, CancellationToken::new());
    wire.output.packets = w;
    wire.farewell().await;
}

/// One packet of a login, and not a byte more: what follows may be a TLS handshake. With its room, if it's a long one.
async fn first_packet<'l>(io: &mut Io, seq: u8, place: &Login<'l>) -> Result<(Vec<u8>, Option<SemaphorePermit<'l>>), Refusal> {
    let mut header = [0; 4];
    io.read_exact(&mut header).await.map_err(|_| None)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
    if header[3] != seq {
        return Err(Some(protocol(Error::OutOfOrder)));
    }
    if len > MAX_LOGIN {
        return Err(Some(protocol(Error::TooLarge)));
    }
    let room = place.room(len).ok_or_else(|| Some(SqlError::new(1040, "08004", "Too many connections")))?;
    let mut payload = Vec::new();
    io.take(len as u64).read_to_end(&mut payload).await.map_err(|_| None)?;
    if payload.len() < len { Err(None) } else { Ok((payload, room)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ciphers_have_openssls_names() {
        for (rfc, name) in [
            ("TLS13_AES_256_GCM_SHA384", "TLS_AES_256_GCM_SHA384"),
            ("TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256", "ECDHE-RSA-AES128-GCM-SHA256"),
            ("TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256", "ECDHE-ECDSA-CHACHA20-POLY1305"),
        ] {
            assert_eq!(openssl_name(rfc), name);
        }
    }

    #[test]
    fn the_user_or_the_server_name_says_which_database() {
        let id = |user: &str, sni: Option<&str>, domain: Option<&str>| identify(user, sni, domain).map(|(db, user)| format!("{db}/{user}"));
        let domain = Some("mysql.eu.roll.sh");
        assert_eq!(id("app", Some("MY-1.mysql.eu.roll.sh"), domain).as_deref(), Some("my-1/app"));
        assert_eq!(id("app.my-2", None, domain).as_deref(), Some("my-2/app"));
        assert_eq!(id("app.my-2", Some("my-1.mysql.eu.roll.sh"), domain).as_deref(), Some("my-2/app"));
        assert_eq!(id("app", Some("a.my-1.mysql.eu.roll.sh"), domain), None);
        assert_eq!(id("app", Some("mysql.eu.roll.sh"), domain), None);
        assert_eq!(id("app", Some("my-1.elsewhere"), domain), None);
        assert_eq!(id("app", Some("my-1.localhost"), None).as_deref(), Some("my-1/app"));
        assert_eq!((id("app", None, None), id("app.", None, None)), (None, None));
        // A name with a dot is one when what follows is no id.
        assert_eq!(id("first.last", Some("my-1.mysql.eu.roll.sh"), domain).as_deref(), Some("my-1/first.last"));
        assert_eq!(id("first.last.my-2", None, domain).as_deref(), Some("my-2/first.last"));
        assert_eq!(id("first.my-Last", None, domain), None);
    }
}

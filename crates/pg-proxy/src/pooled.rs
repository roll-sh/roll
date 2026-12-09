//! A pooled client's session (docs/postgres/pooled-url.md): its login, checked by the proxy, and
//! its messages relayed to whatever backend of its pool it holds for the transaction at hand.

use crate::pool::{Backend, BackendState, Grant, PoolKey, Pooler, Shared, Slot, Take};
use crate::protocol::{Inbox, error_response, message, parameter_status, query, ready, write_all};
use crate::relay::{CARRIED, Close, Flow, Relay};
use crate::scram::{self, Outcome, Server, Verifier};
use crate::{Proxy, RouteError, Router};
use bytes::{BufMut, BytesMut};
use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tracing::{debug, info};

/// Postgres' `authentication_timeout`.
const AUTH_TIMEOUT: Duration = Duration::from_secs(60);
/// `PG_MAX_SASL_MESSAGE_LENGTH`.
const MAX_SASL: usize = 1024;
/// The longest message the proxy reads whole from a backend while it logs in or resets.
const MAX_SETUP_MESSAGE: usize = 64 * 1024;
/// How long a reset may take before the backend is closed instead.
const RESET_TIMEOUT: Duration = Duration::from_secs(10);
/// The newest protocol a pooled client speaks: 3.2 (a 32-byte cancel key). Backends speak 3.0.
const LATEST_MINOR: i32 = 2;

/// Why a client didn't get a backend: what it's told, as it ends.
type Refusal = BytesMut;

/// What the client leaves on a backend that `DISCARD ALL` would drop and no later backend has
/// (decision 5): session-level settings but the carried ones, `SET ROLE`, session advisory locks,
/// temporary tables, `WITH HOLD` cursors and SQL-level prepared statements. Run as the client's
/// own role on its own backend, every name (operators too) the catalog's, after a transaction a
/// command tag or the statement text hinted at any of it (`Held::hinted`, `relay::hints`); other
/// transactions' releases are a plain `DISCARD ALL`. What it can't see is reset unannounced
/// (docs/postgres/pooled-url.md, "Built (phase 2)").
const SESSION_STATE: &str = "SELECT pg_catalog.array_to_string(ARRAY(SELECT s.name FROM pg_catalog.pg_settings s WHERE s.source OPERATOR(pg_catalog.=) 'session' \
     AND s.name OPERATOR(pg_catalog.<>) ALL (ARRAY['application_name', 'client_encoding', 'DateStyle', 'IntervalStyle', 'TimeZone', 'standard_conforming_strings']) ORDER BY 1), ', '), \
     (SELECT pg_catalog.count(*) FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory' AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()), \
     (SELECT pg_catalog.count(*) FROM pg_catalog.pg_class c WHERE c.relnamespace OPERATOR(pg_catalog.=) pg_catalog.pg_my_temp_schema()), \
     (SELECT pg_catalog.count(*) FROM pg_catalog.pg_cursors c WHERE c.is_holdable), \
     (SELECT pg_catalog.count(*) FROM pg_catalog.pg_prepared_statements p WHERE p.from_sql), \
     (current_user OPERATOR(pg_catalog.<>) session_user)::int";

/// A `DataRow`'s values, as text (a NULL is empty).
fn data_row(body: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 2;
    while let Some(len) = body.get(at..at + 4).map(|l| i32::from_be_bytes(l.try_into().unwrap())) {
        at += 4;
        let n = usize::try_from(len).unwrap_or(0);
        out.push(String::from_utf8_lossy(body.get(at..at + n).unwrap_or_default()).into_owned());
        at += n;
    }
    out
}

/// What [`SESSION_STATE`] found, as the client is told it: `None` when there's nothing.
fn lost_state(row: &[String]) -> Option<Refusal> {
    let count = |i: usize| row.get(i).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let mut lost = Vec::new();
    if let Some(names) = row.first().filter(|n| !n.is_empty()) {
        lost.push(format!("SET {names}"));
    }
    for (i, what) in [(5, "SET ROLE"), (1, "session advisory locks"), (2, "temporary tables"), (3, "WITH HOLD cursors"), (4, "SQL prepared statements (PREPARE)")] {
        if count(i) > 0 {
            lost.push(what.to_string());
        }
    }
    (!lost.is_empty()).then(|| {
        error_response(
            "0A000",
            &format!(
                "the pooled URL keeps no session state past a transaction, and this connection left some: {}. Inside a transaction use SET LOCAL and \
                 transaction-level locks; for settings, ALTER ROLE … SET; or connect with the direct URL (DATABASE_URL)",
                lost.join(", ")
            ),
        )
    })
}

fn busy(limits: &crate::pool::Limits) -> Refusal {
    error_response("53300", &format!("the pooled URL's connections were all busy for {}s", limits.wait.as_secs()))
}

/// What opening a backend came to.
#[allow(clippy::large_enum_variant)] // each moves once, per backend handed out
enum Opened {
    Backend(Backend),
    /// The compute has no connection left (`53300`): waited for like a full pool.
    Full,
    Refused(Refusal),
}

fn route_error(endpoint: &str, e: RouteError) -> Refusal {
    match e {
        RouteError::NotFound(m) => error_response("3D000", &m),
        RouteError::Unavailable(m) => {
            debug!(endpoint, "a pooled backend's compute is unavailable");
            error_response("57P03", &m)
        }
    }
}

/// The startup parameters a pooled client may send, besides `user`, `database` and the
/// [`CARRIED`] settings.
fn startup_refusal(name: &str) -> String {
    format!(
        "the pooled URL doesn't take the startup parameter \"{name}\": a backend is shared by connections with other settings. Set it for the role (ALTER ROLE … SET), \
         or connect with the direct URL (DATABASE_URL)"
    )
}

/// A pooled client's place (from the start of its login), given back when it goes.
struct Member<'a> {
    pooler: &'a Pooler,
    id: u64,
    cancel: (i32, Vec<u8>),
}

impl Drop for Member<'_> {
    fn drop(&mut self) {
        self.pooler.leave(self.id, &self.cancel);
    }
}

/// A backend's sockets and identity, while the relay holds its state.
struct Io {
    r: tokio::net::tcp::OwnedReadHalf,
    w: tokio::net::tcp::OwnedWriteHalf,
    addr: std::net::SocketAddr,
    pid: i32,
    secret: Vec<u8>,
    slot: Slot,
}

impl Io {
    fn split(b: Backend) -> (Io, BackendState) {
        let Backend { r, w, state, addr, pid, secret, slot, .. } = b;
        (Io { r, w, addr, pid, secret, slot }, state)
    }

    fn join(self, state: BackendState) -> Backend {
        let Io { r, w, addr, pid, secret, slot } = self;
        Backend { r, w, state, addr, pid, secret, idle_since: Instant::now(), slot }
    }
}

#[allow(clippy::large_enum_variant)] // each moves once, per backend handed out
enum Event {
    ClientRead(usize),
    ClientWrote(usize),
    BackendRead(usize),
    BackendWrote(usize),
    Acquired(Result<Backend, Refusal>),
    Verdict(Option<Refusal>),
    Idle,
    Retry,
    Killed,
}

impl<R: Router> Proxy<R> {
    /// Serve a client of `endpoint`'s pooled URL, from its startup packet on.
    pub(crate) async fn serve_pooled<S>(&self, pooler: Arc<Pooler>, mut client: S, endpoint: String, version: i32, params: Vec<(String, String)>, peer: Option<std::net::SocketAddr>) -> anyhow::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let mut user = None;
        let mut database = None;
        let mut asked = BTreeMap::new();
        let mut declined = Vec::new();
        for (k, v) in &params {
            let refused = match k.as_str() {
                "user" => {
                    user = Some(v.clone());
                    None
                }
                "database" => {
                    database = Some(v.clone());
                    None
                }
                "replication" if matches!(v.to_ascii_lowercase().as_str(), "false" | "off" | "0" | "no" | "f" | "n") => None,
                "replication" => Some("replication connections aren't pooled: use the direct URL (DATABASE_URL)".to_string()),
                "options" if v.trim().is_empty() => None,
                "options" => Some(startup_refusal("options")),
                // Every value from 1 up prints floats the same, shortest-exact (JDBC sends 2 or 3).
                "extra_float_digits" if v.trim().parse::<i32>().is_ok_and(|d| d >= 1) => None,
                k if k.starts_with("_pq_.") => {
                    declined.push(k.to_string());
                    None
                }
                k => match CARRIED.iter().find(|c| c.eq_ignore_ascii_case(k)) {
                    Some(c) => {
                        asked.insert(c.to_string(), v.clone());
                        None
                    }
                    None => Some(startup_refusal(k)),
                },
            };
            if let Some(why) = refused {
                write_all(&mut client, &error_response("0A000", &why)).await?;
                return Ok(());
            }
        }
        let Some(user) = user.filter(|u| !u.is_empty()) else {
            write_all(&mut client, &error_response("28000", "no PostgreSQL user name specified in startup packet")).await?;
            return Ok(());
        };
        let key = PoolKey { database: database.filter(|d| !d.is_empty()).unwrap_or_else(|| user.clone()), role: user.clone() };

        let mut out = BytesMut::new();
        let minor = version & 0xffff;
        if minor > LATEST_MINOR || !declined.is_empty() {
            let mut body = BytesMut::new();
            body.put_i32((3 << 16) | minor.min(LATEST_MINOR));
            body.put_i32(declined.len() as i32);
            for name in &declined {
                body.put_slice(name.as_bytes());
                body.put_u8(0);
            }
            out.extend_from_slice(&message(b'v', &body));
        }
        if !pooler.room(&endpoint) {
            out.extend_from_slice(&error_response("53300", "too many connections to the pooled URL"));
            write_all(&mut client, &out).await?;
            return Ok(());
        }

        // When the login began, as a direct session's `backend_start`: before the verifier is read,
        // so ending the sessions that logged in before a rotation reaches one whose exchange
        // straddles it (it was checked against the old verifier).
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        // Visible to `end_clients` from now on: a rotation's ending of the old sessions reaches the
        // login wherever it is, its exchange included.
        let (id, shared) = pooler.begin(&endpoint, &user, at);
        // The client's own cancel key: random, 32 bytes in protocol 3.2.
        let mut cancel_secret = vec![0u8; if minor >= 2 { 32 } else { 4 }];
        let mut pid_bytes = [0u8; 4];
        getrandom::fill(&mut cancel_secret).expect("os randomness");
        getrandom::fill(&mut pid_bytes).expect("os randomness");
        let cancel = (i32::from_be_bytes(pid_bytes) & i32::MAX, cancel_secret);
        let _member = Member { pooler: &pooler, id, cancel: cancel.clone() };
        let ended = || error_response("57P01", "terminating connection due to administrator command");
        // One read of the role's verifier, as the compute has it now.
        let secret = match self.router.role_secret(&endpoint, &user).await {
            Ok(s) => s,
            Err(e) => {
                out.extend_from_slice(&route_error(&endpoint, e));
                write_all(&mut client, &out).await?;
                return Ok(());
            }
        };
        let privileged = secret.as_ref().is_some_and(|s| s.privileged);
        let verifier = secret.as_ref().filter(|s| s.can_login && !s.expired).and_then(|s| s.password.as_deref()).and_then(Verifier::parse);
        if verifier.is_none() && secret.as_ref().and_then(|s| s.password.as_deref()).is_some_and(|p| p.starts_with("md5")) {
            info!(endpoint, role = user, "an MD5 password can't sign in on the pooled URL: the role needs a SCRAM-SHA-256 one");
        }
        let verifier = verifier.unwrap_or_else(|| Verifier::mock(&pooler.mock_secret, &user));
        out.extend_from_slice(&auth(10, b"SCRAM-SHA-256\0\0"));
        write_all(&mut client, &out).await?;
        let exchanged = tokio::select! {
            r = tokio::time::timeout(AUTH_TIMEOUT, exchange(&mut client, &verifier)) => Some(r),
            _ = shared.kill.notified() => None,
        };
        let Some(exchanged) = exchanged else {
            let _ = write_all(&mut client, &ended()).await;
            return Ok(());
        };
        let login = match exchanged {
            Ok(Ok(Ok(login))) => login,
            Ok(Ok(Err(refusal))) => {
                let refusal = refusal.unwrap_or_else(|| error_response("28P01", &format!("password authentication failed for user \"{user}\"")));
                pooler.refused_login(&endpoint, &user, peer, &crate::protocol::error_fields(&refusal[5..]).0);
                let _ = write_all(&mut client, &refusal).await;
                return Ok(());
            }
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => return Ok(()),
        };
        let (login_key, server_final) = login;
        if privileged {
            let msg = "the pooled URL never signs in a superuser or a replication role: use the direct URL (DATABASE_URL)";
            pooler.refused_login(&endpoint, &user, peer, "28000");
            write_all(&mut client, &error_response("28000", msg)).await?;
            return Ok(());
        }

        if !pooler.join(id, &key, login_key, cancel.clone()) {
            write_all(&mut client, &error_response("53300", "too many connections to the pooled URL")).await?;
            return Ok(());
        }

        let mut relay = Relay::new(pooler.limits.statements, crate::pool::Ledger::new(pooler.budget(&endpoint), pooler.limits.connection_bytes, &key.role));
        // What it's told at login: the pool's, unless it asked for settings a backend must read.
        let cached = pooler.params(&endpoint, &key).filter(|p| asked.iter().all(|(k, v)| p.get(k) == Some(v)));
        let params = match cached {
            Some(p) => p,
            None => match self.login_params(&pooler, &endpoint, &key, &shared, &mut relay, asked).await {
                Ok(p) => p,
                Err(refusal) => {
                    let _ = write_all(&mut client, &[&auth(12, server_final.as_bytes())[..], &refusal[..]].concat()).await;
                    return Ok(());
                }
            },
        };
        let mut hello = auth(12, server_final.as_bytes());
        hello.extend_from_slice(&auth(0, b""));
        for (k, v) in &params {
            hello.extend_from_slice(&parameter_status(k, v));
        }
        let mut k = BytesMut::new();
        k.put_i32(cancel.0);
        k.put_slice(&cancel.1);
        hello.extend_from_slice(&message(b'K', &k));
        hello.extend_from_slice(&ready(b'I'));
        write_all(&mut client, &hello).await?;
        relay.settings = params.iter().filter(|(k, _)| CARRIED.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        relay.seen = params;

        self.relay_pooled(&pooler, client, &endpoint, &key, &shared, relay).await
    }

    /// A backend's report of the client's settings, set on it first: what the client is told at
    /// login (`ParameterStatus`). A value the backend refuses is the client's login error.
    async fn login_params(&self, pooler: &Arc<Pooler>, endpoint: &str, key: &PoolKey, shared: &Shared, relay: &mut Relay, asked: BTreeMap<String, String>) -> Result<BTreeMap<String, String>, Refusal> {
        let b = self.acquire(pooler, endpoint, key).await?;
        relay.settings = asked;
        let (mut io, st) = Io::split(b);
        relay.attach(st);
        relay.cout.clear();
        let set = async {
            while relay.setting_up() {
                let h = relay.held.as_mut().unwrap();
                if !h.bout.is_empty() {
                    io.w.write_all(&h.bout).await.map_err(|_| error_response("08006", "the database closed the connection"))?;
                    h.bout.clear();
                }
                h.st.inbox.reserve(16 * 1024);
                if io.r.read_buf(&mut h.st.inbox).await.unwrap_or(0) == 0 {
                    return Err(error_response("08006", "the database closed the connection"));
                }
                relay.backend().map_err(|Close(m)| m.unwrap_or_else(|| error_response("08006", "the database closed the connection")))?;
            }
            Ok(())
        };
        let done = set.await;
        let st = relay.detach().expect("attached");
        let params = st.params.clone();
        // The setup's own SETs, reported as the backend took them, are what the client keeps.
        let _ = self.release(pooler, shared, io.join(st), done.is_ok(), false);
        done.map(|_| params)
    }

    /// A backend of the client's pool: an idle one, a new one, or the next one handed back,
    /// waiting at most the limit (a compute's start included).
    async fn acquire(&self, pooler: &Arc<Pooler>, endpoint: &str, key: &PoolKey) -> Result<Backend, Refusal> {
        let deadline = Instant::now() + pooler.limits.wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let slot = match pooler.take(endpoint, key) {
                Take::Backend(b) => return Ok(b),
                Take::Open(slot) => slot,
                Take::Wait(mut rx) => {
                    if left.is_zero() {
                        return Err(busy(&pooler.limits));
                    }
                    // In line until the deadline: the place is kept (FIFO per pool); a backend or a
                    // slot is handed over as one comes back or frees.
                    let grant = match tokio::time::timeout(left, &mut rx).await {
                        Ok(Ok(g)) => Some(g),
                        Ok(Err(_)) => None,
                        Err(_) => {
                            rx.close();
                            rx.try_recv().ok()
                        }
                    };
                    match grant {
                        Some(Grant::Backend(b)) => return Ok(b),
                        Some(Grant::Slot(s)) => s,
                        None if Instant::now() >= deadline => return Err(busy(&pooler.limits)),
                        None => continue,
                    }
                }
            };
            match self.open_backend(pooler, slot, endpoint, key).await {
                Opened::Backend(b) => return Ok(b),
                Opened::Refused(r) => return Err(r),
                // Direct connections took the rest: tried again once a second, or sooner as one
                // of the pool's comes back.
                Opened::Full => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(busy(&pooler.limits));
                    }
                    tokio::time::sleep(left.min(Duration::from_secs(1))).await;
                }
            }
        }
    }

    /// Log a new backend in to the endpoint's compute (woken if it sleeps) with the pool's key.
    async fn open_backend(&self, pooler: &Arc<Pooler>, mut slot: Slot, endpoint: &str, key: &PoolKey) -> Opened {
        let Some(login) = pooler.key(endpoint, key) else {
            return Opened::Refused(error_response("08006", "the pool has no login to open a connection with"));
        };
        // A suspend can land between the wake and the connect: once more through the wake.
        let mut tried = false;
        let (stream, addr) = loop {
            let addr = match self.router.wake(endpoint).await {
                Ok(a) => a,
                Err(e) => return Opened::Refused(route_error(endpoint, e)),
            };
            pooler.saw_addr(endpoint, addr);
            match TcpStream::connect(addr).await {
                Ok(s) => break (s, addr),
                Err(_) if !tried => tried = true,
                Err(_) => return Opened::Refused(error_response("57P03", &format!("endpoint {endpoint} is not reachable"))),
            }
        };
        let _ = stream.set_nodelay(true);
        let (mut r, mut w) = stream.into_split();
        let params = [
            ("user".to_string(), key.role.clone()),
            ("database".to_string(), key.database.clone()),
            ("idle_in_transaction_session_timeout".to_string(), format!("{}ms", pooler.limits.idle_in_transaction.as_millis())),
        ];
        let logged_in = async {
            write_all(&mut w, &crate::protocol::encode_startup(196608, &params)).await?;
            let mut inbox = Inbox::default();
            let mut scram: Option<scram::Client> = None;
            let mut reported = BTreeMap::new();
            let mut cancel = None;
            loop {
                let (tag, body) = inbox.next(&mut r, MAX_SETUP_MESSAGE).await?;
                match tag {
                    b'R' => {
                        let code = body.get(..4).map_or(-1, |c| i32::from_be_bytes(c.try_into().unwrap()));
                        let data = body.get(4..).unwrap_or_default();
                        match code {
                            0 => {}
                            10 if data.split(|&b| b == 0).any(|m| m == b"SCRAM-SHA-256") => {
                                let (c, first) = scram::Client::start();
                                let mut p = BytesMut::new();
                                p.put_slice(b"SCRAM-SHA-256\0");
                                p.put_i32(first.len() as i32);
                                p.put_slice(first.as_bytes());
                                write_all(&mut w, &message(b'p', &p)).await?;
                                scram = Some(c);
                            }
                            11 => {
                                let c = scram.as_mut().ok_or_else(|| invalid("SCRAM out of order"))?;
                                let last = c.proof(data, &login).map_err(|m| invalid(m.0))?;
                                write_all(&mut w, &message(b'p', last.as_bytes())).await?;
                            }
                            12 if scram.as_ref().is_some_and(|c| c.verify(data)) => {}
                            _ => return Err(invalid("the compute asked for an authentication the pool can't give")),
                        }
                    }
                    b'S' => {
                        let (k, v) = crate::protocol::parameter(&body);
                        reported.insert(k, v);
                    }
                    b'K' if body.len() >= 8 => cancel = Some((i32::from_be_bytes(body[..4].try_into().unwrap()), body[4..].to_vec())),
                    b'E' => return Ok(Err(crate::protocol::error_fields(&body))),
                    b'Z' => return Ok(Ok((reported, cancel, inbox.buf))),
                    _ => {}
                }
            }
        };
        let (reported, cancel, rest) = match tokio::time::timeout(pooler.limits.wait, logged_in).await {
            Ok(Ok(Ok(done))) => done,
            Ok(Ok(Err((code, _)))) if code == "53300" => return Opened::Full,
            Ok(Ok(Err((code, text)))) => return Opened::Refused(error_response(&code, &text)),
            Ok(Err(e)) => {
                debug!(endpoint, error = %e, "a pooled backend's login failed");
                return Opened::Refused(error_response("08006", &format!("endpoint {endpoint}'s database refused the pool's login: {e}")));
            }
            Err(_) => return Opened::Refused(error_response("57P03", &format!("endpoint {endpoint} took too long to answer"))),
        };
        let (pid, secret) = cancel.unwrap_or_default();
        slot.set_pid(pid);
        pooler.set_params(endpoint, key, &reported);
        Opened::Backend(Backend {
            r,
            w,
            state: BackendState { inbox: rest, params: reported, ..Default::default() },
            addr,
            pid,
            secret,
            idle_since: Instant::now(),
            slot,
        })
    }

    /// A backend the client is done with: checked for session state the client would lose, reset
    /// and back to its pool, the client not waiting; closed instead when it was sent a cancel (one
    /// could still land on its next client) or isn't `ok`. The verdict on its session state comes
    /// back: `Some` is what the client is told as it's ended (decision 5, "refused").
    fn release(&self, pooler: &Arc<Pooler>, shared: &Shared, b: Backend, ok: bool, hinted: bool) -> Option<oneshot::Receiver<Option<Refusal>>> {
        let cancelled = {
            let mut c = shared.current.lock().unwrap();
            c.target = None;
            std::mem::take(&mut c.cancelled)
        };
        if !ok {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        if cancelled {
            // Closed, never pooled, and not asked: the cancel could land on the check itself. A
            // transaction that could have left state is told it can't be known.
            drop(b);
            let unknown = hinted.then(|| {
                error_response(
                    "0A000",
                    "a cancel ended this connection's last transaction, so the pooled URL can't tell whether it left session state, which it keeps none of \
                     past a transaction: inside a transaction use SET LOCAL and transaction-level locks, or connect with the direct URL (DATABASE_URL)",
                )
            });
            let _ = tx.send(unknown);
            return hinted.then_some(rx);
        }
        let pooler = pooler.clone();
        tokio::spawn(async move {
            let mut b = b;
            let reset = async {
                // The check, then the reset, each answered before the next is sent: two queries
                // in one write come back in two small writes, which a proxy in between (Docker's)
                // can hold back for a delayed ACK (40 ms).
                let mut inbox = Inbox { buf: std::mem::take(&mut b.state.inbox) };
                let (mut row, mut ok) = (None, true);
                let check = hinted.then_some(SESSION_STATE);
                for sql in check.into_iter().chain(["DISCARD ALL"]) {
                    b.w.write_all(&query(sql)).await?;
                    loop {
                        let (tag, body) = inbox.next(&mut b.r, MAX_SETUP_MESSAGE).await?;
                        match tag {
                            b'S' => {
                                let (k, v) = crate::protocol::parameter(&body);
                                b.state.params.insert(k, v);
                            }
                            b'D' if row.is_none() => row = Some(data_row(&body)),
                            b'E' => ok = false,
                            b'Z' => {
                                ok &= &body[..] == b"I";
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                b.state.inbox = inbox.buf;
                Ok::<_, io::Error>((ok, row))
            };
            let (ok, row) = match tokio::time::timeout(RESET_TIMEOUT, reset).await {
                Ok(Ok(done)) => done,
                _ => (false, None),
            };
            let _ = tx.send(row.as_deref().and_then(lost_state));
            if ok {
                b.state.stmts.clear();
                // An idle backend keeps nothing of what its last client read (what was read past
                // is hidden from `capacity()`, still allocated).
                b.state.inbox = BytesMut::from(&b.state.inbox[..]);
                pooler.put_back(b);
            }
        });
        // An unhinted transaction's release has no verdict to wait for.
        hinted.then_some(rx)
    }

    /// The client's messages, relayed to a backend of its pool a transaction at a time.
    async fn relay_pooled<S>(&self, pooler: &Arc<Pooler>, client: S, endpoint: &str, key: &PoolKey, shared: &Shared, mut relay: Relay) -> anyhow::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let (mut cr, mut cw) = tokio::io::split(client);
        let mut io: Option<Io> = None;
        type Acquiring<'a> = Pin<Box<dyn Future<Output = Result<Backend, Refusal>> + Send + 'a>>;
        let mut acquiring: Option<Acquiring<'_>> = None;
        // The last release's verdict on session state: the next backend waits for it.
        let mut verdict: Option<oneshot::Receiver<Option<Refusal>>> = None;
        // State a release found lost: the client's next message is answered with it.
        let mut doomed: Option<Refusal> = None;
        // When bytes last moved either way.
        let mut quiet = tokio::time::Instant::now();
        let idle_limit = pooler.limits.idle_in_transaction;
        // The client went (Terminate, or its side closed), rather than the proxy ending it.
        let mut client_left = false;
        let last: Option<BytesMut> = loop {
            if doomed.is_some() && !relay.cin.is_empty() {
                break doomed;
            }
            let flow = match relay.client() {
                Ok(f) => f,
                Err(Close(m)) => {
                    client_left = m.is_none();
                    break m;
                }
            };
            if let Err(Close(m)) = relay.backend() {
                break m;
            }
            if relay.releasable() {
                let hinted = relay.held.as_ref().is_some_and(|h| h.hinted);
                let st = relay.detach().expect("held");
                verdict = self.release(pooler, shared, io.take().expect("held").join(st), true, hinted);
                continue;
            }
            if flow == Flow::NeedBackend && relay.held.is_none() && acquiring.is_none() && verdict.is_none() && doomed.is_none() {
                acquiring = Some(Box::pin(self.acquire(pooler, endpoint, key)));
            }
            // Both invariants, decided by the relay (`Relay::plan`): what to read, whether the idle
            // limit runs (invariant B), whether to look again shortly (room that may free).
            let plan = relay.plan();
            // The proxy waited for room, and reads the client again: the wait wasn't the client's.
            if plan.restart {
                quiet = tokio::time::Instant::now();
            }
            let (read_client, read_backend, waits_on_client, awaiting_room) = (plan.client, plan.backend, plan.timer, plan.retry);
            let event = tokio::select! {
                r = client_io(&mut cr, &mut cw, &mut relay.cin, &relay.cout, read_client) => match r {
                    Ok(e) => e,
                    Err(_) => break None,
                },
                r = backend_io(io.as_mut(), relay.held.as_mut(), read_backend) => match r {
                    Ok(e) => e,
                    Err(_) => Event::BackendRead(0),
                },
                r = opt(&mut acquiring) => Event::Acquired(r),
                r = opt(&mut verdict) => Event::Verdict(r.ok().flatten()),
                _ = tokio::time::sleep_until(quiet + idle_limit), if waits_on_client => Event::Idle,
                // A message waiting for room to be read whole: asked again shortly.
                _ = tokio::time::sleep(Duration::from_millis(50)), if awaiting_room => Event::Retry,
                _ = shared.kill.notified() => Event::Killed,
            };
            // Bytes moving either way start the idle clock again (review 7: Postgres taking what's
            // for it is Postgres working), but a message admitted whole only every 32 KiB of it.
            let moved = match event {
                Event::ClientRead(n) => relay.client_read(n),
                Event::ClientWrote(n) | Event::BackendRead(n) | Event::BackendWrote(n) => relay.moved(n),
                _ => false,
            };
            if moved {
                quiet = tokio::time::Instant::now();
            }
            match event {
                Event::ClientRead(0) => {
                    client_left = true;
                    break None;
                }
                Event::ClientRead(_) => {}
                Event::ClientWrote(n) => relay.client_wrote(n),
                // The backend went away: the client is told what it said last, as directly.
                Event::BackendRead(0) => {
                    io = None;
                    relay.held = None;
                    break None;
                }
                Event::BackendRead(_) => {}
                Event::BackendWrote(n) => relay.backend_wrote(n),
                Event::Acquired(Ok(b)) => {
                    acquiring = None;
                    let (new, st) = Io::split(b);
                    *shared.current.lock().unwrap() = crate::pool::Current { target: Some((new.addr, new.pid, new.secret.clone())), cancelled: false };
                    io = Some(new);
                    relay.attach(st);
                }
                Event::Acquired(Err(refusal)) => break Some(refusal),
                Event::Killed => break Some(error_response("57P01", "terminating connection due to administrator command")),
                Event::Verdict(v) => {
                    verdict = None;
                    doomed = v;
                }
                // A statement read whole arriving under the floor (the pg-engine coordinator's
                // condition: an error naming the rate, then the close).
                Event::Idle if quiet.elapsed() >= idle_limit && relay.admitting() > 0 => {
                    let text = format!(
                        "a statement of {} bytes arrived at less than 32 KiB in {}s: the pooled URL reads one that large at 32 KiB a minute or more, and ends the connection",
                        relay.admitting(),
                        idle_limit.as_secs()
                    );
                    break Some(error_response("08P01", &text));
                }
                Event::Idle if quiet.elapsed() >= idle_limit && relay.held.is_none() => {
                    let text = format!(
                        "a message of {} bytes stopped arriving, or arrived at less than a quarter of it in {}s: the pooled URL ends the connection",
                        relay.need,
                        idle_limit.as_secs()
                    );
                    break Some(error_response("08P01", &text));
                }
                Event::Idle if quiet.elapsed() >= idle_limit => {
                    let text = format!("terminating connection due to idle-in-transaction timeout (the pooled URL's, {}s)", idle_limit.as_secs());
                    break Some(error_response("25P03", &text));
                }
                Event::Idle | Event::Retry => {}
            }
        };
        drop(acquiring);
        // A backend still held goes back only if nothing is left half done on it.
        if let Some(mut i) = io.take() {
            match relay.releasable() {
                true => {
                    let st = relay.detach().expect("held");
                    let _ = self.release(pooler, shared, i.join(st), true, false);
                }
                false => {
                    shared.current.lock().unwrap().target = None;
                    // What a client that went sent before it did (a COMMIT, then Terminate) reaches
                    // Postgres, then a Terminate of the proxy's own, as directly; the proxy waits for
                    // Postgres to close, so the socket's close discards nothing unsent. Not when the
                    // proxy ended the client: what an administrator stopped isn't run.
                    if client_left && let Some(h) = relay.held.as_ref() {
                        let mut last = h.bout.clone();
                        last.extend_from_slice(&message(b'X', &[]));
                        let _ = tokio::time::timeout(Duration::from_secs(5), async {
                            i.w.write_all(&last).await?;
                            i.w.shutdown().await?;
                            let mut sink = [0u8; 4096];
                            while i.r.read(&mut sink).await? > 0 {}
                            Ok::<_, io::Error>(())
                        })
                        .await;
                    }
                }
            }
        }
        let mut tail = std::mem::take(&mut relay.cout);
        if let Some(m) = last {
            tail.extend_from_slice(&m);
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            let _ = cw.write_all(&tail).await;
            let _ = cw.shutdown().await;
        })
        .await;
        Ok(())
    }
}

/// Read from the client (when there's room) or write to it (when there's something to say).
/// Read at most `room` more (0: no read): never more than the buffer may hold, whatever spare
/// capacity it has.
async fn client_io<S: AsyncRead + AsyncWrite>(r: &mut ReadHalf<S>, w: &mut WriteHalf<S>, cin: &mut BytesMut, cout: &BytesMut, room: usize) -> io::Result<Event> {
    tokio::select! {
        n = async { cin.reserve(room.min(crate::relay::READ_CHUNK)); (&mut *r).take(room.min(crate::relay::READ_CHUNK) as u64).read_buf(cin).await }, if room > 0 => n.map(Event::ClientRead),
        n = w.write(cout), if !cout.is_empty() => n.map(Event::ClientWrote),
        else => std::future::pending().await,
    }
}

/// The same with the backend the client holds, if it holds one.
async fn backend_io(io: Option<&mut Io>, held: Option<&mut crate::relay::Held>, room: usize) -> io::Result<Event> {
    let (Some(io), Some(h)) = (io, held) else { return std::future::pending().await };
    let inbox = &mut h.st.inbox;
    let bout = &h.bout;
    tokio::select! {
        n = async { inbox.reserve(room.min(crate::relay::READ_CHUNK)); (&mut io.r).take(room.min(crate::relay::READ_CHUNK) as u64).read_buf(inbox).await }, if room > 0 => n.map(Event::BackendRead),
        n = io.w.write(bout), if !bout.is_empty() => n.map(Event::BackendWrote),
        else => std::future::pending().await,
    }
}

async fn opt<F: Future + Unpin>(f: &mut Option<F>) -> F::Output {
    match f {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

/// `Authentication…` with `code` and `data`.
fn auth(code: i32, data: &[u8]) -> BytesMut {
    let mut body = BytesMut::with_capacity(4 + data.len());
    body.put_i32(code);
    body.put_slice(data);
    message(b'R', &body)
}

fn invalid(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

/// The SCRAM exchange with a client, after the server asked for it: the key and the server's last
/// message, or what refuses it (`None`: a wrong password).
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(client: &mut S, v: &Verifier) -> io::Result<Result<(scram::Key, String), Option<Refusal>>> {
    let mut inbox = Inbox::default();
    let malformed = |what: &str| Ok(Err(Some(error_response("08P01", &format!("malformed SCRAM message ({what})")))));
    let (tag, body) = inbox.next(client, MAX_SASL).await?;
    if tag != b'p' {
        return malformed("expected a SASL response");
    }
    let Some(mech_end) = body.iter().position(|&b| b == 0) else { return malformed("no mechanism") };
    if &body[..mech_end] != b"SCRAM-SHA-256" {
        return Ok(Err(Some(error_response("08P01", "client selected an invalid SASL authentication mechanism"))));
    }
    let rest = &body[mech_end + 1..];
    let Some(len) = rest.get(..4).map(|l| i32::from_be_bytes(l.try_into().unwrap())) else { return malformed("no length") };
    let Some(first) = usize::try_from(len).ok().and_then(|l| rest.get(4..4 + l)).filter(|f| f.len() + 4 == rest.len()) else {
        return malformed("bad length");
    };
    let server = match Server::start(first, v) {
        Ok(s) => s,
        Err(m) => return malformed(m.0),
    };
    write_all(client, &auth(11, server.server_first().as_bytes())).await?;
    let (tag, body) = inbox.next(client, MAX_SASL).await?;
    if tag != b'p' {
        return malformed("expected a SASL response");
    }
    match server.finish(&body, v) {
        Ok(Outcome::Valid { key, server_final }) => Ok(Ok((key, server_final))),
        Ok(Outcome::Wrong) => Ok(Err(None)),
        Err(m) => malformed(m.0),
    }
}

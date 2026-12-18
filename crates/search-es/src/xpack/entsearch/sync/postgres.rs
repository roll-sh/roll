//! The `postgresql` connector: every table of a schema with a primary key, read in key order in
//! one read-only snapshot per table, a bounded page at a time.
//!
//! The host is the tenant's choice: it is resolved through the node's egress check
//! ([`crate::egress`]: no private address unless the node allows private hosts, never one the
//! node denies), and the connection goes to an address that was checked. A row's `_id` is `{database}_{schema}_{table}_{key values joined by _}`; its
//! columns are fields `{schema}_{table}_{column}`, next to `database`, `schema`, `table` and
//! `_timestamp`. With an `incremental_column`, incremental syncs read only rows at or after the
//! cursor the last sync left (that column's maximum in its snapshot, per table).
//!
//! Memory is bounded per page whatever the table or the server holds:
//! - A page is a keyset query (`WHERE (key) > (last key) ORDER BY key LIMIT n`) whose rows the
//!   server cuts at [`PAGE_BYTES`] with a running sum of their sizes; a row over
//!   [`DOC_BYTES_MAX`] comes back as NULL (skipped and counted), so an honest page is at most
//!   `PAGE_BYTES + DOC_BYTES_MAX` of rows' text, and a page past that (or past its row count)
//!   fails the sync.
//! - The query builds each document's source as JSON text (columns renamed, roll's fields
//!   added) and its `_id`; a page's rows are streamed and each document's text goes into the
//!   `_bulk` body as it is ([`super::Page`]), never parsed into a tree. A page in memory is its
//!   body's bytes, charged to the cluster's request breaker until it's indexed.
//! - Every byte the connection reads counts against the sync's `max_bytes_per_second` (counted
//!   on the socket: catalog queries, rows the sync rules exclude and the server's messages
//!   included), reported before each page is indexed and at the end.
//! - Values go into the page query as bound parameters (`$n::text::type`), never spliced, so
//!   quoting doesn't depend on the session's settings.
//! - The connection counts the bytes it reads ([`Counted`]): a query whose answer passes its
//!   window ([`PAGE_WINDOW`]) fails the sync, so a server ignoring the cut can't grow a page.
//! - Every message's 5-byte header is read on the plaintext side ([`Framed`], under TLS through
//!   [`FramedTls`]) before the client library sees it: a length over [`PAGE_WINDOW`] fails the
//!   connection, since the library reserves a message's whole length from its header, and so
//!   does a row (or row description) of more than [`COLUMNS_MAX`] columns, since the library
//!   keeps a position per column of every row.
//! - The server's notices are dropped as they arrive (their bytes count in the window): none is
//!   kept, and none of a server's text reaches the node's logs. Before the connection is ready
//!   the client library keeps them, so [`Frames`] caps them there as it caps parameter statuses.
//! - A schema's table list is at most [`TABLES_MAX`] names, and a job records the first
//!   [`SKIPPED_SHOWN`] tables it skipped plus their count.
//! - Every statement has a client-side timeout a little over the session's `statement_timeout`
//!   and races the job's cancel, and the socket has TCP keepalives: a silent server or a dead
//!   network ends the sync instead of holding its slot.

use super::config::Values;
use super::{DOC_BYTES_MAX, PAGE_BYTES, PAGE_DOCS, Sink, Stop};
use crate::egress::Egress;
use crate::json::Value;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// What one statement may take on the server, and how long a transaction may sit idle (a sync
/// that stalls can't hold a snapshot open).
/// Only the catalog's names resolve unqualified (an owner's `public.to_json` never stands in for
/// Postgres' own), and the session's transactions are read-only.
const SESSION: &str = "-c statement_timeout=300000 -c idle_in_transaction_session_timeout=600000 -c standard_conforming_strings=on -c search_path=pg_catalog,pg_temp -c default_transaction_read_only=on";
/// The client's own limit on a statement: the server's plus some slack.
const QUERY_TIMEOUT: Duration = Duration::from_secs(330);
/// The most a page's answer may take on the wire (rows, their keys again, framing, TLS).
pub const PAGE_WINDOW: u64 = 2 * (PAGE_BYTES + DOC_BYTES_MAX) as u64 + (4 << 20);
/// The most a catalog query's answer may take (its rows are collected: a few hundred thousand
/// table names).
const CATALOG_WINDOW: u64 = 8 << 20;
/// The most columns a row may have: roll's queries answer a document, its id and its primary
/// key's columns (an index has at most 32 in Postgres).
const COLUMNS_MAX: u16 = 64;
/// The most tables a schema may list (name the ones to sync in `tables` past it).
const TABLES_MAX: usize = 10_000;
/// How many skipped tables a job names (`metadata.skipped_tables`; the count is
/// `metadata.skipped_table_count`).
const SKIPPED_SHOWN: usize = 100;

/// `"name"`, quotes doubled.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The host's first address the node's egress rules let a connector reach.
async fn resolve(host: &str, port: u16, egress: &Egress) -> Result<SocketAddr, String> {
    let addrs = egress.resolve(host, port).await.map_err(super::refused)?;
    addrs.first().copied().ok_or_else(|| format!("[{host}] doesn't resolve"))
}

fn tls_config(ca: Option<&str>) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    if let Some(pem) = ca {
        for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            roots.add(c.map_err(|_| "[ssl_ca] isn't PEM certificates".to_string())?).map_err(|e| format!("[ssl_ca]: {e}"))?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(roll_tls::provider(rustls::crypto::ring::default_provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// The server's own message, or the client's error with its cause (an I/O error, a refused
/// frame); never the connection's settings.
fn db_error(e: tokio_postgres::Error) -> String {
    let text = if let Some(d) = e.as_db_error() {
        d.message().to_string()
    } else {
        match std::error::Error::source(&e) {
            Some(cause) => format!("{e}: {cause}"),
            None => e.to_string(),
        }
    };
    // Not cut here: the sync scrubs every secret from it first, then cuts it (`super::capped`).
    text
}

/// How many bytes the connection may still read before the current query fails.
#[derive(Clone, Default)]
struct Window {
    read: Arc<AtomicU64>,
    limit: Arc<AtomicU64>,
    /// Why the connection's task ended, when it failed (a refused frame, an I/O error): a query
    /// only sees the connection close.
    failure: Arc<parking_lot::Mutex<Option<String>>>,
    /// The server's notices, dropped as they arrived ([`drive`]).
    notices: Arc<AtomicU64>,
    /// Every byte the connection read, and how many of them the sync was told of ([`Window::report`]).
    total: Arc<AtomicU64>,
    reported: Arc<AtomicU64>,
}

impl Window {
    /// Starts a new window of `bytes` (before each query).
    fn open(&self, bytes: u64) {
        self.read.store(0, Ordering::SeqCst);
        self.limit.store(bytes, Ordering::SeqCst);
    }

    /// Tells the sync of the bytes read since the last report (its byte rate).
    fn report(&self, sink: &mut Sink<'_>) {
        let total = self.total.load(Ordering::SeqCst);
        let before = self.reported.swap(total, Ordering::SeqCst);
        sink.read(total.saturating_sub(before));
    }
}

/// A TCP stream that fails a read past its [`Window`].
struct Counted {
    inner: tokio::net::TcpStream,
    window: Window,
}

impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = r {
            let n = (buf.filled().len() - before) as u64;
            self.window.total.fetch_add(n, Ordering::SeqCst);
            let read = self.window.read.fetch_add(n, Ordering::SeqCst) + n;
            if read > self.window.limit.load(Ordering::SeqCst) {
                // A failed read hands back nothing (AsyncRead's contract).
                buf.set_filled(before);
                return Poll::Ready(Err(std::io::Error::other("the server sent more than one page may hold")));
            }
        }
        r
    }
}

impl AsyncWrite for Counted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Runs a connection's I/O until it ends, recording why it failed. Its messages are taken one by
/// one rather than by awaiting the connection, which logs each notice the server sends: a
/// notice is counted and dropped.
async fn drive<S, T>(mut conn: tokio_postgres::Connection<S, T>, window: Window)
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match std::future::poll_fn(|cx| conn.poll_message(cx)).await {
            Some(Ok(tokio_postgres::AsyncMessage::Notice(_))) => {
                window.notices.fetch_add(1, Ordering::SeqCst);
            }
            // Notifications: roll listens on no channel.
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                *window.failure.lock() = Some(db_error(e));
                return;
            }
            None => return,
        }
    }
}

/// Postgres's framing of server messages: a type byte, then a 4-byte big-endian length that
/// counts itself.
#[derive(Default)]
struct Frames {
    header: [u8; 5],
    have: usize,
    /// Body bytes of the current message still to come.
    remaining: u64,
    /// Messages the client library keeps, and their bytes: every `ParameterStatus` (`S`), for
    /// the connection's life, and every notice (`N`) before the connection is ready (`Z`), so a
    /// server could grow either without end.
    params: u64,
    param_bytes: u64,
    ready: bool,
    /// The column count of the current row (`D`) or row description (`T`), as its first two body
    /// bytes arrive.
    columns: Option<(usize, [u8; 2])>,
}

/// The most `ParameterStatus` messages and early notices, and bytes of them, one connection
/// takes (a server sends about fifteen statuses at startup and one per `SET` of a reported
/// setting).
const PARAMS_MAX: u64 = 256;
const PARAM_BYTES_MAX: u64 = 64 << 10;

impl Frames {
    fn feed(&mut self, mut bytes: &[u8]) -> std::io::Result<()> {
        while !bytes.is_empty() {
            if self.remaining > 0 {
                if let Some((have, count)) = &mut self.columns {
                    count[*have] = bytes[0];
                    *have += 1;
                    self.remaining -= 1;
                    bytes = &bytes[1..];
                    if *have == 2 {
                        let n = u16::from_be_bytes(*count);
                        self.columns = None;
                        if n > COLUMNS_MAX {
                            return Err(std::io::Error::other(format!("the server sent a row of {n} columns: roll's queries answer at most {COLUMNS_MAX}")));
                        }
                    }
                    continue;
                }
                let n = (self.remaining.min(bytes.len() as u64)) as usize;
                self.remaining -= n as u64;
                bytes = &bytes[n..];
                continue;
            }
            let n = (5 - self.have).min(bytes.len());
            self.header[self.have..self.have + n].copy_from_slice(&bytes[..n]);
            self.have += n;
            bytes = &bytes[n..];
            if self.have == 5 {
                self.have = 0;
                let len = u32::from_be_bytes([self.header[1], self.header[2], self.header[3], self.header[4]]) as u64;
                if !(4..=PAGE_WINDOW).contains(&len) {
                    return Err(std::io::Error::other(format!("the server sent a message of {len} bytes: over what one page may hold")));
                }
                self.remaining = len - 4;
                if matches!(self.header[0], b'D' | b'T') && self.remaining >= 2 {
                    self.columns = Some((0, [0; 2]));
                }
                match self.header[0] {
                    b'Z' => self.ready = true,
                    b'S' | b'N' if self.header[0] == b'S' || !self.ready => {
                        self.params += 1;
                        self.param_bytes += len;
                        if self.params > PARAMS_MAX || self.param_bytes > PARAM_BYTES_MAX {
                            return Err(std::io::Error::other("the server sent more parameter statuses and notices than a connection keeps"));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// A plaintext stream of server messages whose headers are checked as they arrive ([`Frames`]).
struct Framed<S> {
    inner: S,
    frames: Frames,
}

impl<S> Framed<S> {
    fn new(inner: S) -> Framed<S> {
        Framed { inner, frames: Frames::default() }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Framed<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let r = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = r
            && let Err(e) = this.frames.feed(&buf.filled()[before..])
        {
            buf.set_filled(before);
            return Poll::Ready(Err(e));
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Framed<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<S: TlsStream + Unpin> TlsStream for Framed<S> {
    fn channel_binding(&self) -> tokio_postgres::tls::ChannelBinding {
        self.inner.channel_binding()
    }
}

/// A TLS connector whose sessions are [`Framed`] (the headers are only readable after TLS).
struct FramedTls<T>(T);

impl<S, T> TlsConnect<S> for FramedTls<T>
where
    T: TlsConnect<S>,
    T::Future: Send + 'static,
    T::Stream: Send + 'static,
    T::Error: Send + 'static,
{
    type Stream = Framed<T::Stream>;
    type Error = T::Error;
    type Future = Pin<Box<dyn std::future::Future<Output = Result<Framed<T::Stream>, T::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        let handshake = self.0.connect(stream);
        Box::pin(async move { handshake.await.map(Framed::new) })
    }
}

struct Conn {
    client: tokio_postgres::Client,
    window: Window,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Where a sync connects, and as whom.
pub struct Target {
    /// The host as named (TLS's server name, and what messages say).
    pub host: String,
    /// The address the connection goes to: one a check passed, or one roll itself gave.
    pub addr: SocketAddr,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
    /// Startup options before roll's session settings (roll Postgres' proxy reads its
    /// `endpoint=<id>` there).
    pub options: String,
    /// TLS with these extra roots (PEM), or plaintext (`None`).
    pub tls: Option<Option<String>>,
}

/// The configured connection of a `postgresql` connector, its host through the egress check.
async fn configured(v: &Values, egress: &Egress) -> Result<Target, String> {
    let host = v.need("host")?;
    let port = u16::try_from(v.int("port", 5432)?).map_err(|_| "the connector's [port] is out of range".to_string())?;
    let addr = resolve(&host, port, egress).await?;
    Ok(Target {
        host,
        addr,
        user: v.need("username")?,
        password: v.text("password"),
        database: v.need("database")?,
        options: String::new(),
        tls: v.bool("ssl_enabled", true).then(|| v.text("ssl_ca")),
    })
}

async fn connect(t: &Target) -> Result<Conn, String> {
    let host = t.host.clone();
    let mut cfg = tokio_postgres::Config::new();
    let options = if t.options.is_empty() { SESSION.to_string() } else { format!("{} {SESSION}", t.options) };
    cfg.host(&host).port(t.addr.port()).user(&t.user).dbname(&t.database).application_name("roll search connector").options(&options);
    if let Some(p) = &t.password {
        cfg.password(p);
    }
    let addr = t.addr;
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| format!("connecting to [{host}] timed out"))?
        .map_err(|e| format!("connecting to [{host}] failed: {e}"))?;
    let _ = tcp.set_nodelay(true);
    // A dead network or a vanished server is noticed within about a minute and a half.
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10)).with_retries(6);
    let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&keepalive);
    let window = Window::default();
    window.open(CATALOG_WINDOW);
    let stream = Counted { inner: tcp, window: window.clone() };
    let w = window.clone();
    let handshake = async {
        let connected = if let Some(ca) = &t.tls {
            cfg.ssl_mode(SslMode::Require);
            let mut make = tokio_postgres_rustls::MakeRustlsConnect::new(tls_config(ca.as_deref())?);
            let tls = MakeTlsConnect::<Counted>::make_tls_connect(&mut make, &host).map_err(|e| format!("TLS: {e}"))?;
            cfg.connect_raw(stream, FramedTls(tls)).await.map(|(c, conn)| (c, tokio::spawn(drive(conn, w))))
        } else {
            cfg.ssl_mode(SslMode::Disable);
            cfg.connect_raw(Framed::new(stream), tokio_postgres::NoTls).await.map(|(c, conn)| (c, tokio::spawn(drive(conn, w))))
        };
        connected.map_err(|e| format!("connecting to [{host}] failed: {}", db_error(e)))
    };
    let (client, task) = tokio::time::timeout(CONNECT_TIMEOUT, handshake).await.map_err(|_| format!("connecting to [{host}] timed out"))??;
    Ok(Conn { client, window, task })
}

/// `fut`, a statement, bounded by [`QUERY_TIMEOUT`] and stopped by the job's cancel. A statement
/// that failed because the connection closed says why the connection failed.
async fn wait<T>(sink: &Sink<'_>, window: &Window, what: &str, fut: impl std::future::Future<Output = Result<T, tokio_postgres::Error>>) -> Result<T, Stop> {
    tokio::select! {
        r = tokio::time::timeout(QUERY_TIMEOUT, fut) => match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => {
                let closed = e.is_closed();
                let mut message = db_error(e);
                if closed {
                    // The connection's task records its error as it ends, just after this.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    if let Some(cause) = window.failure.lock().clone() {
                        message = format!("{message}: {cause}");
                    }
                }
                Err(Stop::Failed(format!("{what} failed: {message}")))
            }
            Err(_) => Err(Stop::Failed(format!("{what} timed out: the database didn't answer within {} s", QUERY_TIMEOUT.as_secs()))),
        },
        s = sink.stopped() => Err(s),
    }
}

/// A table to read: its name, what a page reads from (the table, or a linked query as a
/// subquery), its key columns with their types, and the incremental column's type (when it has
/// it).
struct Table {
    name: String,
    from: String,
    key: Vec<(String, String)>,
    incremental: Option<String>,
}

/// How a row becomes a document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Naming {
    /// Elastic's PostgreSQL connector's: fields `{schema}_{table}_{column}` next to `database`,
    /// `schema` and `table`, and `_id` `{database}_{schema}_{table}_{key values joined by _}`.
    Elastic,
    /// A linked roll Postgres source's: the columns as they are, and `_id` the key's values
    /// joined by `_`.
    Plain,
}

async fn tables(conn: &Conn, sink: &Sink<'_>, schema: &str, wanted: &[String], incremental: Option<&str>) -> Result<(Vec<Table>, Vec<String>), Stop> {
    let c = &conn.client;
    conn.window.open(CATALOG_WINDOW);
    let every = wanted.is_empty() || wanted.iter().any(|t| t == "*");
    if wanted.len() > TABLES_MAX {
        return Err(Stop::Failed(format!("[tables] names more than {TABLES_MAX} tables")));
    }
    let what = format!("listing the tables of [{schema}]");
    let list = "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relkind IN ('r', 'p')";
    let rows = if every {
        wait(sink, &conn.window, &what, c.query(&format!("{list} ORDER BY 1 LIMIT {}", TABLES_MAX + 1), &[&schema])).await?
    } else {
        wait(sink, &conn.window, &what, c.query(&format!("{list} AND c.relname = ANY($2) ORDER BY 1"), &[&schema, &wanted])).await?
    };
    let all: Vec<String> = rows.iter().map(|r| r.try_get(0)).collect::<Result<_, _>>().map_err(|e| Stop::Failed(format!("{what} failed: {}", db_error(e))))?;
    drop(rows);
    if all.len() > TABLES_MAX {
        return Err(Stop::Failed(format!("the schema [{schema}] has more than {TABLES_MAX} tables: name the ones to sync in [tables]")));
    }
    let names: Vec<String> = if every {
        all
    } else {
        if let Some(missing) = wanted.iter().find(|t| !all.contains(t)) {
            return Err(Stop::Failed(format!("the table [{schema}.{missing}] doesn't exist")));
        }
        wanted.to_vec()
    };
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for name in names {
        conn.window.open(CATALOG_WINDOW);
        let key: Vec<(String, String)> = wait(
            sink,
            &conn.window,
            &format!("reading the primary key of [{schema}.{name}]"),
            c.query(
                "SELECT a.attname::pg_catalog.text, pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 CROSS JOIN LATERAL pg_catalog.unnest(i.indkey::pg_catalog.int2[]) WITH ORDINALITY AS k(attnum, ord) JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
                 WHERE i.indisprimary AND n.nspname = $1 AND c.relname = $2 ORDER BY k.ord",
                &[&schema, &name],
            ),
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        if key.is_empty() {
            skipped.push(name);
            continue;
        }
        let incremental = match incremental {
            Some(col) => wait(
                sink,
                &conn.window,
                &format!("reading [{schema}.{name}]"),
                c.query_opt(
                    "SELECT pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = $2 AND a.attname = $3 AND a.attnum > 0 AND NOT a.attisdropped",
                    &[&schema, &name, &col],
                ),
            )
            .await?
            .map(|r| r.get::<_, String>(0)),
            None => None,
        };
        let from = format!("{}.{}", ident(schema), ident(&name));
        out.push(Table { name, from, key, incremental });
    }
    Ok((out, skipped))
}

/// Syncs the configured tables; the new cursor (`{"tables": {"schema.table": value}}`).
pub async fn sync(v: &Values, sink: &mut Sink<'_>, full: bool, cursor: &Value, egress: &Egress) -> Result<Value, Stop> {
    let database = v.need("database")?;
    let schema = v.text("schema").unwrap_or_else(|| "public".into());
    let incremental_col = v.text("incremental_column");
    let fetch = (v.int("fetch_size", 50)?.clamp(1, PAGE_DOCS as i64)) as usize;
    let target = tokio::select! {
        t = configured(v, egress) => t?,
        s = sink.stopped() => return Err(s),
    };
    let mut conn = tokio::select! {
        c = connect(&target) => c?,
        s = sink.stopped() => return Err(s),
    };
    let (tables, skipped) = tables(&conn, sink, &schema, &v.list("tables"), incremental_col.as_deref()).await?;
    if !skipped.is_empty() {
        sink.counters.metadata.insert("skipped_table_count".into(), (skipped.len() as i64).into());
        sink.counters.metadata.insert("skipped_tables".into(), Value::Arr(skipped.into_iter().take(SKIPPED_SHOWN).map(Value::from).collect()));
    }
    let mut next = cursor.get("tables").and_then(Value::as_object).cloned().unwrap_or_default();
    let ts = super::now_nanos_string();
    for t in &tables {
        let key = format!("{schema}.{}", t.name);
        let since = if full { None } else { next.get(&key).and_then(Value::as_str).map(str::to_string) };
        let read = Read { database: &database, schema: &schema, table: t, col: incremental_col.as_deref(), since: since.as_deref(), fetch, ts: &ts, naming: Naming::Elastic, progress: None };
        if let Some(max) = read_table(&mut conn, sink, &read).await? {
            next.insert(key, max.into());
        }
    }
    // The commits and anything since the last page.
    conn.window.report(sink);
    Ok(crate::obj! { "tables" => Value::Obj(next) })
}

/// A job's `metadata` count of rows a NULL key kept out (never read).
pub const NULL_KEYS: &str = "null_key_row_count";

/// The most text a linked source's query may be.
pub const QUERY_MAX: usize = 64 << 10;

/// One source a linked connector reads (`roll_postgres`): a table of a schema, or a query, in key
/// order.
pub struct Source {
    pub schema: String,
    /// The table; `None`: [`Source::query`].
    pub table: Option<String>,
    /// A query (one `SELECT` or `WITH`, read as a subquery) instead of a table.
    pub query: Option<String>,
    /// The columns whose values are a row's `_id` and its read order (unique, never NULL); empty:
    /// the table's primary key.
    pub key: Vec<String>,
    /// A timestamp or ever-increasing column: incremental syncs read rows at or after the last
    /// sync's maximum.
    pub incremental: Option<String>,
    pub fetch: usize,
}

/// A query as a subquery: refused unless it is one statement that reads (`SELECT`, `WITH`,
/// `VALUES`, `TABLE`), at most [`QUERY_MAX`] bytes. The server checks the rest: it runs in a
/// read-only transaction as a role that can't write, and a data-changing `WITH` can't be a
/// subquery.
pub fn check_query(q: &str) -> Result<String, String> {
    let q = q.trim().trim_end_matches(';').trim_end();
    if q.is_empty() || q.len() > QUERY_MAX {
        return Err(format!("[query] is 1 to {QUERY_MAX} bytes"));
    }
    if q.contains(';') {
        return Err("[query] is one statement".into());
    }
    let first: String = q.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase();
    if !matches!(first.as_str(), "select" | "with" | "values" | "table") {
        return Err("[query] is a SELECT (or WITH, VALUES, TABLE)".into());
    }
    Ok(q.to_string())
}

/// `fut` within [`QUERY_TIMEOUT`].
async fn timed<T>(fut: impl std::future::Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(QUERY_TIMEOUT, fut).await.map_err(|_| "the database didn't answer in time".to_string())
}

/// Fields a linked source's columns can't be: roll's own (`_timestamp`) and Elasticsearch's
/// metadata fields, which a document's source can't hold.
pub const RESERVED_COLUMNS: &[&str] = &[
    "_timestamp", "_id", "_index", "_source", "_routing", "_ignored", "_seq_no", "_version", "_primary_term", "_tier", "_field_names", "_doc_count", "_data_stream_timestamp", "_feature", "_nested_path", "_meta", "_inference_fields",
];

/// What a linked source reads, checked as its reader before a connector is made: the table or the
/// query is there and readable, its key and incremental columns are among its columns, and no
/// column is named as a field roll or Elasticsearch writes. Reads no row: a table's columns from
/// the catalog, a query's from preparing it (which runs nothing). Bounded and timed out as a
/// sync's catalog queries are.
pub async fn probe(target: &Target, src: &Source) -> Result<(), String> {
    let conn = tokio::time::timeout(CONNECT_TIMEOUT * 2, connect(target)).await.map_err(|_| "connecting to the database timed out".to_string())??;
    conn.window.open(CATALOG_WINDOW);
    let (name, columns): (String, Vec<String>) = match (&src.table, &src.query) {
        (Some(t), _) => {
            let rows = timed(conn.client.query(
                "SELECT a.attname::pg_catalog.text FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname OPERATOR(pg_catalog.=) $1 AND c.relname OPERATOR(pg_catalog.=) $2 AND a.attnum OPERATOR(pg_catalog.>) 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[&src.schema, t],
            ))
            .await?
            .map_err(|e| format!("reading the columns of [{}.{t}] failed: {}", src.schema, db_error(e)))?;
            let cols: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
            if cols.is_empty() {
                return Err(format!("[{}.{t}] doesn't exist, or the database's owner can't read it", src.schema));
            }
            // Readable as the reader (its owner's rights), not just listed.
            let from = format!("{}.{}", ident(&src.schema), ident(t));
            timed(conn.client.prepare(&format!("SELECT 1 FROM {from} t LIMIT 0"))).await?.map_err(|e| format!("[{}.{t}] can't be read: {}", src.schema, db_error(e)))?;
            (format!("{}.{t}", src.schema), cols)
        }
        (None, Some(q)) => {
            let q = check_query(q)?;
            let stmt = timed(conn.client.prepare(&format!("SELECT * FROM ({q}) t LIMIT 0"))).await?.map_err(|e| format!("the query doesn't run: {}", db_error(e)))?;
            ("the query".to_string(), stmt.columns().iter().map(|c| c.name().to_string()).collect())
        }
        (None, None) => return Err("name a [table] or a [query]".into()),
    };
    if let Some(c) = columns.iter().find(|c| RESERVED_COLUMNS.contains(&c.as_str())) {
        return Err(format!("{name} has a column [{c}], a field roll or Elasticsearch writes itself: name it otherwise in a query (SELECT {c} AS source{c}, …)"));
    }
    for k in src.key.iter().chain(src.incremental.iter()) {
        if !columns.contains(k) {
            return Err(format!("{name} has no column [{k}]"));
        }
    }
    Ok(())
}

/// A type's name as a cast takes it: its schema's when it isn't the catalog's.
fn type_name(t: &tokio_postgres::types::Type) -> String {
    match t.schema() {
        "pg_catalog" | "" => ident(t.name()),
        schema => format!("{}.{}", ident(schema), ident(t.name())),
    }
}

/// The columns `names` of what `from` reads, with their types (asked of the server by preparing
/// a read of them, which runs nothing).
async fn column_types(conn: &Conn, sink: &Sink<'_>, from: &str, names: &[String], what: &str) -> Result<Vec<(String, String)>, Stop> {
    conn.window.open(CATALOG_WINDOW);
    let cols = names.iter().map(|n| format!("t.{}", ident(n))).collect::<Vec<_>>().join(", ");
    let stmt = wait(sink, &conn.window, what, conn.client.prepare(&format!("SELECT {cols} FROM {from} t LIMIT 0"))).await?;
    Ok(names.iter().zip(stmt.columns()).map(|(n, c)| (n.clone(), type_name(c.type_()))).collect())
}

/// Syncs one linked source (`roll_postgres`) connected as `target`: its rows in key order, each
/// a document of its columns as they're named, `_id` its key's values joined by `_`. The new
/// cursor (`{"source": value}`: the incremental column's maximum in the last snapshot).
/// `progress` hears the documents indexed so far after each page.
pub async fn sync_linked(target: &Target, src: &Source, sink: &mut Sink<'_>, full: bool, cursor: &Value, progress: &(dyn Fn(u64) + Sync)) -> Result<Value, Stop> {
    let mut conn = tokio::select! {
        c = connect(target) => c?,
        s = sink.stopped() => return Err(s),
    };
    let (name, from) = match (&src.table, &src.query) {
        (Some(t), _) => (format!("{}.{t}", src.schema), format!("{}.{}", ident(&src.schema), ident(t))),
        (None, Some(q)) => ("query".to_string(), format!("({})", check_query(q).map_err(Stop::Failed)?)),
        (None, None) => return Err(Stop::Failed("the link names no table or query".into())),
    };
    let what = format!("reading the columns of [{name}]");
    let key = if !src.key.is_empty() {
        column_types(&conn, sink, &from, &src.key, &what).await?
    } else {
        let table = src.table.as_deref().unwrap_or_default();
        conn.window.open(CATALOG_WINDOW);
        let k: Vec<(String, String)> = wait(
            sink,
            &conn.window,
            &format!("reading the primary key of [{name}]"),
            conn.client.query(
                "SELECT a.attname::pg_catalog.text, pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 CROSS JOIN LATERAL pg_catalog.unnest(i.indkey::pg_catalog.int2[]) WITH ORDINALITY AS k(attnum, ord) JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
                 WHERE i.indisprimary AND n.nspname = $1 AND c.relname = $2 ORDER BY k.ord",
                &[&src.schema, &table],
            ),
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        if k.is_empty() {
            return Err(Stop::Failed(format!("[{name}] has no primary key: name its key column")));
        }
        k
    };
    let incremental = match &src.incremental {
        Some(c) => column_types(&conn, sink, &from, std::slice::from_ref(c), &what).await?.into_iter().next().map(|(_, t)| t),
        None => None,
    };
    let table = Table { name, from, key, incremental };
    let since = if full { None } else { cursor.get("source").and_then(Value::as_str).map(str::to_string) };
    let ts = super::now_nanos_string();
    let fetch = src.fetch.clamp(1, PAGE_DOCS);
    let read = Read { database: &target.database, schema: &src.schema, table: &table, col: src.incremental.as_deref(), since: since.as_deref(), fetch, ts: &ts, naming: Naming::Plain, progress: Some(progress) };
    let max = read_table(&mut conn, sink, &read).await?;
    conn.window.report(sink);
    // Nothing new read: the cursor stays where it was.
    let next = max.or(since).or_else(|| cursor.get("source").and_then(Value::as_str).map(str::to_string));
    Ok(match next {
        Some(m) => crate::obj! { "source" => m },
        None => crate::obj! {},
    })
}

/// What [`read_table`] reads.
struct Read<'a> {
    database: &'a str,
    schema: &'a str,
    table: &'a Table,
    col: Option<&'a str>,
    since: Option<&'a str>,
    fetch: usize,
    ts: &'a str,
    naming: Naming,
    /// Hears the documents indexed so far after each page.
    progress: Option<&'a (dyn Fn(u64) + Sync)>,
}

/// `a OP b` with Postgres' own operator, whatever operators the database's owner made.
fn op(o: &str) -> String {
    format!(" OPERATOR(pg_catalog.{o}) ")
}

/// How far back an incremental sync reads from its cursor on a timestamp: a row whose transaction
/// committed after the last sync's snapshot with an older value (`now()` taken early) is read
/// again rather than missed. At least the session's statement and idle timeouts, the longest a
/// transaction of a sync's own length can stay open.
pub const LOOKBACK: &str = "15 minutes";

/// Whether a type (as [`type_name`] or `format_type` names it) is a point in time, which
/// [`LOOKBACK`] applies to.
fn is_time(ty: &str) -> bool {
    let t = ty.trim_matches('"').to_ascii_lowercase();
    t.starts_with("timestamp") || t == "date"
}

/// A page's query: at most `n` rows after `after` (the last key's values as text), cut by the
/// server once their documents' sizes pass [`PAGE_BYTES`] (always at least one row). It answers
/// each row's document as JSON text (NULL when over [`DOC_BYTES_MAX`]): roll's fields, then the
/// columns (as `{schema}_{table}_{column}` for [`Naming::Elastic`], as named for
/// [`Naming::Plain`]), built by the server so the sync never parses it. Then the document's `_id`
/// and the key values as text. A row with a NULL key is never read (it has no place in key
/// order; [`read_table`] counts them).
///
/// Every function and operator is Postgres' own (`pg_catalog.`, `OPERATOR(pg_catalog.…)`): an
/// owner's `public.to_json(integer)` fits an integer column better than the catalog's, and would
/// run as the reader.
fn page_sql(r: &Read, after: Option<&[String]>, n: usize) -> (String, Vec<String>) {
    let t = r.table;
    let mut params: Vec<String> = Vec::new();
    // A value as the next parameter: text, cast to `ty` by the server.
    let mut bind = |v: &str, ty: &str| {
        params.push(v.to_string());
        if ty == "text" { format!("${}::pg_catalog.text", params.len()) } else { format!("${}::pg_catalog.text::{ty}", params.len()) }
    };
    let ts = bind(r.ts, "text");
    let (cat, gt, ge, lt, minus, cut) = (op("||"), op(">"), op(">="), op("<"), op("-"), op("#>>"));
    // roll's fields before the columns, and what each column's name starts with.
    let (fields, prefix, id_head) = match r.naming {
        Naming::Elastic => {
            let (db, schema, table) = (bind(r.database, "text"), bind(r.schema, "text"), bind(&t.name, "text"));
            let prefix = bind(&format!("{}_{}_", r.schema, t.name), "text");
            let fields = format!(
                "UNION ALL SELECT 0, 1, 'database', pg_catalog.to_json({db}) \
                 UNION ALL SELECT 0, 2, 'schema', pg_catalog.to_json({schema}) \
                 UNION ALL SELECT 0, 3, 'table', pg_catalog.to_json({table}) "
            );
            (fields, format!("{prefix}{cat}"), format!("{db}, {schema}, {table}, "))
        }
        Naming::Plain => (String::new(), String::new(), String::new()),
    };
    let mut conds: Vec<String> = t.key.iter().map(|(k, _)| format!("t.{} IS NOT NULL", ident(k))).collect();
    if let Some(vals) = after {
        let cols = t.key.iter().map(|(k, _)| format!("t.{}", ident(k))).collect::<Vec<_>>().join(", ");
        let vals = t.key.iter().zip(vals).map(|((_, ty), v)| bind(v, ty)).collect::<Vec<_>>().join(", ");
        conds.push(format!("ROW({cols}){gt}ROW({vals})"));
    }
    if let (Some(c), Some(ty), Some(s)) = (r.col, &t.incremental, r.since) {
        let since = bind(s, ty);
        let from = if r.naming == Naming::Plain && is_time(ty) { format!("({since}{minus}'{LOOKBACK}'::pg_catalog.interval)") } else { since };
        conds.push(format!("t.{}{ge}{from}", ident(c)));
    }
    let filter = if conds.is_empty() { String::new() } else { format!(" WHERE {}", conds.join(" AND ")) };
    let order = t.key.iter().map(|(k, _)| format!("t.{}", ident(k))).collect::<Vec<_>>().join(", ");
    let ocols = (0..t.key.len()).map(|i| format!("o{i}")).collect::<Vec<_>>().join(", ");
    let kcols = (0..t.key.len()).map(|i| format!("k{i}")).collect::<Vec<_>>().join(", ");
    let inner_keys = t.key.iter().enumerate().map(|(i, (k, _))| format!("t.{c} AS o{i}, t.{c}::pg_catalog.text AS k{i}", c = ident(k))).collect::<Vec<_>>().join(", ");
    let id = match (r.naming, t.key.len()) {
        // A key of several columns: its values as a JSON array, so ("a_b", "c") and ("a", "b_c")
        // are two documents.
        (Naming::Plain, n) if n > 1 => format!("pg_catalog.json_build_array({})::pg_catalog.text", t.key.iter().map(|(k, _)| format!("t.{}", ident(k))).collect::<Vec<_>>().join(", ")),
        _ => {
            let parts = t.key.iter().map(|(k, _)| format!("(pg_catalog.to_json(t.{}){cut}'{{}}')", ident(k))).collect::<Vec<_>>().join(", ");
            format!("pg_catalog.concat_ws('_', {id_head}{parts})")
        }
    };
    let doc = format!(
        "(SELECT pg_catalog.json_object_agg(f.k, f.v ORDER BY f.o, f.n)::pg_catalog.text FROM (\
           SELECT 0 AS o, 0::pg_catalog.int8 AS n, '_timestamp'::pg_catalog.text AS k, pg_catalog.to_json({ts}) AS v \
           {fields}\
           UNION ALL SELECT 1, e.n, {prefix}e.key, e.value FROM pg_catalog.json_each(pg_catalog.row_to_json(t)) WITH ORDINALITY AS e(key, value, n)\
         ) f)"
    );
    let qualified = &t.from;
    let over = DOC_BYTES_MAX + 1;
    let sql = format!(
        "SELECT CASE WHEN len{gt}{DOC_BYTES_MAX} THEN NULL ELSE j END, id, {kcols} FROM (\
           SELECT j, len, id, {kcols}, {ocols}, pg_catalog.sum(LEAST(len, {over})) OVER (ORDER BY {ocols} ROWS UNBOUNDED PRECEDING){minus}LEAST(len, {over}) AS before FROM (\
             SELECT j, pg_catalog.octet_length(pg_catalog.convert_to(j, 'UTF8')) AS len, id, {kcols}, {ocols} FROM (\
               SELECT {doc} AS j, {id} AS id, {inner_keys} FROM {qualified} t{filter} ORDER BY {order} LIMIT {n}\
             ) a\
           ) b\
         ) c WHERE before{lt}{PAGE_BYTES} ORDER BY {ocols}"
    );
    (sql, params)
}

/// Reads one table in one snapshot: the incremental column's maximum there, when it has one.
async fn read_table(conn: &mut Conn, sink: &mut Sink<'_>, r: &Read<'_>) -> Result<Option<String>, Stop> {
    let t = r.table;
    let label = match r.naming {
        Naming::Elastic => format!("reading [{}.{}]", r.schema, t.name),
        Naming::Plain => format!("reading [{}]", t.name),
    };
    let qualified = t.from.clone();
    let window = conn.window.clone();
    window.open(CATALOG_WINDOW);
    let tx = wait(sink, &window, &label, conn.client.build_transaction().isolation_level(tokio_postgres::IsolationLevel::RepeatableRead).read_only(true).start()).await?;
    let max: Option<String> = match (r.col, &t.incremental) {
        (Some(c), Some(_)) => wait(sink, &window, &label, tx.query_one(&format!("SELECT pg_catalog.max(t.{})::pg_catalog.text FROM {qualified} t", ident(c)), &[])).await?.get(0),
        _ => None,
    };
    // Rows a NULL key keeps out of key order: never read, counted.
    let nulls = t.key.iter().map(|(k, _)| format!("t.{} IS NULL", ident(k))).collect::<Vec<_>>().join(" OR ");
    let skipped: i64 = wait(sink, &window, &label, tx.query_one(&format!("SELECT pg_catalog.count(*) FROM {qualified} t WHERE {nulls}"), &[])).await?.get(0);
    if skipped > 0 {
        let before = sink.counters.metadata.get(NULL_KEYS).and_then(Value::as_i64).unwrap_or(0);
        sink.counters.metadata.insert(NULL_KEYS.into(), (before + skipped).into());
    }
    let mut after: Option<Vec<String>> = None;
    // Pages ask for as many rows as the largest document seen leaves room for.
    let mut largest = DOC_BYTES_MAX;
    loop {
        let n = (PAGE_BYTES / largest.max(1024)).clamp(1, r.fetch);
        window.open(PAGE_WINDOW);
        let failed = |e: tokio_postgres::Error| Stop::Failed(format!("{label} failed: {}", db_error(e)));
        let (sql, params) = page_sql(r, after.as_deref(), n);
        let rows = wait(sink, &window, &label, tx.query_raw(&sql, params.iter())).await?;
        let mut rows = std::pin::pin!(rows);
        let mut page = sink.new_page();
        let (mut got, mut text) = (0usize, 0usize);
        largest = 0;
        while let Some(row) = wait(sink, &window, &label, async { rows.as_mut().next().await.transpose() }).await? {
            got += 1;
            let keys = (0..t.key.len()).map(|i| row.try_get::<_, String>(i + 2)).collect::<Result<Vec<_>, _>>().map_err(failed)?;
            let id = row.try_get::<_, String>(1).map_err(failed)?;
            let doc = row.try_get::<_, Option<String>>(0).map_err(failed)?;
            drop(row);
            after = Some(keys);
            // Too large (the server's measure, then the text as received).
            let Some(doc) = doc.filter(|d| d.len() <= DOC_BYTES_MAX) else {
                sink.skip();
                largest = DOC_BYTES_MAX;
                continue;
            };
            text += doc.len();
            // The server cuts a page at PAGE_BYTES of documents (the last may add one's limit).
            if got > n || text > PAGE_BYTES + DOC_BYTES_MAX {
                return Err(Stop::Failed(format!("{label} failed: the server sent more than one page may hold")));
            }
            largest = largest.max(doc.len());
            sink.push_text(&mut page, &id, &doc)?;
        }
        // Everything read so far is throttled, excluded rows and other statements included.
        window.report(sink);
        if got == 0 {
            break;
        }
        sink.send(page).await?;
        if let Some(p) = r.progress {
            p(sink.counters.indexed);
        }
    }
    window.open(CATALOG_WINDOW);
    wait(sink, &window, &label, tx.commit()).await?;
    Ok(max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server announcing parameter after parameter fails the connection once past the cap
    /// (the client library keeps every one).
    #[test]
    fn parameter_status_messages_are_capped() {
        let mut frames = Frames::default();
        let one = |name: &str| {
            let body = format!("{name}\0on\0");
            let mut m = vec![b'S'];
            m.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
            m.extend_from_slice(body.as_bytes());
            m
        };
        for i in 0..PARAMS_MAX {
            frames.feed(&one(&format!("p{i}"))).unwrap();
        }
        let err = frames.feed(&one("one_too_many")).unwrap_err();
        assert!(err.to_string().contains("parameter statuses"), "{err}");
        // Notices before the connection is ready are kept by the library too; after, they're
        // dropped as they arrive.
        let notice = |kind: u8| {
            let mut m = vec![kind];
            m.extend_from_slice(&9u32.to_be_bytes());
            m.extend_from_slice(b"SWARN");
            m
        };
        let mut frames = Frames::default();
        for _ in 0..PARAMS_MAX {
            frames.feed(&notice(b'N')).unwrap();
        }
        assert!(frames.feed(&notice(b'N')).is_err());
        let mut frames = Frames::default();
        frames.feed(&[b'Z', 0, 0, 0, 5, b'I']).unwrap();
        for _ in 0..=PARAMS_MAX {
            frames.feed(&notice(b'N')).unwrap();
        }
    }

    /// A row (or row description) of more columns than roll's queries answer fails the
    /// connection before the client library keeps a position for each.
    #[test]
    fn rows_of_too_many_columns_are_refused() {
        let message = |kind: u8, columns: u16| {
            let mut m = vec![kind];
            m.extend_from_slice(&(4u32 + 2 + 4 * columns as u32).to_be_bytes());
            m.extend_from_slice(&columns.to_be_bytes());
            for _ in 0..columns {
                m.extend_from_slice(&(-1i32).to_be_bytes());
            }
            m
        };
        let mut frames = Frames::default();
        frames.feed(&message(b'D', 3)).unwrap();
        // Split anywhere, the count is still read.
        let big = message(b'T', 2000);
        frames.feed(&big[..6]).unwrap();
        let err = frames.feed(&big[6..]).unwrap_err();
        assert!(err.to_string().contains("2000 columns"), "{err}");
    }

    /// A TLS session in name only: the plaintext stream after a handshake (what [`FramedTls`]
    /// wraps under rustls).
    struct PlainTls;
    struct PlainStream(tokio::net::TcpStream);

    impl AsyncRead for PlainStream {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for PlainStream {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    impl TlsStream for PlainStream {
        fn channel_binding(&self) -> tokio_postgres::tls::ChannelBinding {
            tokio_postgres::tls::ChannelBinding::none()
        }
    }

    impl TlsConnect<tokio::net::TcpStream> for PlainTls {
        type Stream = PlainStream;
        type Error = std::io::Error;
        type Future = std::future::Ready<Result<PlainStream, std::io::Error>>;
        fn connect(self, stream: tokio::net::TcpStream) -> Self::Future {
            std::future::ready(Ok(PlainStream(stream)))
        }
    }

    /// Under TLS the headers are checked on the session's plaintext: a huge one fails the
    /// connection before the client library reserves it.
    #[tokio::test]
    async fn framed_tls_refuses_a_huge_header() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut ssl_request = [0u8; 8];
            s.read_exact(&mut ssl_request).await.unwrap();
            s.write_all(b"S").await.unwrap();
            let len = s.read_i32().await.unwrap();
            let mut startup = vec![0; len as usize - 4];
            s.read_exact(&mut startup).await.unwrap();
            s.write_all(&[b'D', 0xFF, 0xFF, 0xFF, 0xF0]).await.unwrap();
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest).await;
        });
        let mut cfg = tokio_postgres::Config::new();
        cfg.host("127.0.0.1").user("roll").dbname("shop").ssl_mode(SslMode::Require);
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let err = tokio::time::timeout(Duration::from_secs(5), cfg.connect_raw(tcp, FramedTls(PlainTls))).await.expect("refused at once").err().expect("refused");
        assert!(db_error(err).contains("4294967280 bytes"));
    }

    /// A server sending more than a query's window fails the read instead of growing a buffer.
    #[tokio::test]
    async fn counted_stream_fails_past_its_window() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = s.write_all(&vec![7u8; 3 << 20]).await;
        });
        let window = Window::default();
        window.open(1 << 20);
        let mut stream = Counted { inner: tokio::net::TcpStream::connect(addr).await.unwrap(), window: window.clone() };
        let mut got = Vec::new();
        let err = stream.read_to_end(&mut got).await.unwrap_err();
        assert!(err.to_string().contains("more than one page"), "{err}");
        // A new window starts from zero.
        window.open(1 << 20);
        assert_eq!(window.read.load(Ordering::SeqCst), 0);
    }
}

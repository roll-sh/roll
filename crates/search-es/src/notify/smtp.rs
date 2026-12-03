//! Sending a message through the tenant's own SMTP server: roll never relays tenant mail
//! through mail infrastructure of its own (roll accounts' outbox is roll's, for sign-in codes).
//!
//! Whatever an account's settings say, a message goes out only like this:
//! - **Where.** The server's host is the tenant's choice: it's checked by the node's egress rules
//!   (`roll_net::literal_private_host` on the address as written, then every address the name
//!   resolves to, [`Egress::resolve`]), and the connection is made to a checked address, never to
//!   the name again. The port is a submission port ([`PORTS`]) unless the feature's private-address
//!   setting is on (local development and tests only), so an account can't point at another
//!   network's mail exchangers on port 25.
//! - **TLS, always.** Implicit TLS (port 465, or `smtp.ssl.enable`) or STARTTLS, which is then
//!   required: a server that doesn't offer it fails the message, and so does one that sends
//!   anything between its `220` and the handshake. Certificates are checked against the system's
//!   roots (and the operator's [`EXTRA_ROOTS`]), never trusted by host.
//! - **Signed in.** Every account authenticates (`AUTH PLAIN` or `LOGIN`, over TLS only), so roll
//!   only ever submits to a server where the tenant has an account; one without credentials isn't
//!   sent from.
//! - **Bounded.** Every reply line, reply and the whole session are bounded ([`LINE_MAX`],
//!   [`REPLY_LINES_MAX`], the account's timeout).
//!
//! Errors carry the server's own replies (it never echoes a password) and never a credential.

use crate::egress::{Egress, Refused};
use crate::secret_refs::Revealed;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};

/// The ports an account may submit to while private addresses are off: 465 (implicit TLS),
/// 587 (STARTTLS) and 2525 (a common alternative to 587).
pub const PORTS: [u16; 3] = [465, 587, 2525];
/// Node setting: PEM certificates trusted beside the system's roots for SMTP servers (an
/// operator's private CA; tests).
pub const EXTRA_ROOTS: &str = "roll.notifications.smtp_ca";
/// The longest reply line read.
const LINE_MAX: usize = 4096;
/// The most lines of one reply read.
const REPLY_LINES_MAX: usize = 64;
/// What one connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The name this client gives in `EHLO`.
const EHLO: &str = "roll-search";

/// How a session gets its TLS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    /// TLS from the first byte (port 465).
    Implicit,
    /// `STARTTLS` after the greeting, required.
    StartTls,
}

/// An SMTP account as a message is sent through it.
pub struct Account {
    pub host: String,
    pub port: u16,
    pub tls: Tls,
    pub user: String,
    pub password: Revealed,
    /// The whole session's limit.
    pub timeout: Duration,
}

/// Why a message wasn't sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Refused before connecting: the address, the port, the account's settings.
    Refused(String),
    /// The connection or TLS failed, or the session timed out.
    Connect(String),
    /// The server refused this recipient (its reply).
    Recipient(String, String),
    /// The server answered a step with an error (the step, its reply).
    Reply(&'static str, String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(m) | Error::Connect(m) => f.write_str(m),
            Error::Recipient(r, reply) => write!(f, "the server refused recipient [{r}]: {reply}"),
            Error::Reply(step, reply) => write!(f, "the server refused {step}: {reply}"),
        }
    }
}

/// The certificates SMTP servers are checked against: the system's, and the operator's
/// [`EXTRA_ROOTS`].
pub fn roots(extra_pem: Option<&str>) -> Result<rustls::RootCertStore, String> {
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    if let Some(pem) = extra_pem {
        for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            roots.add(c.map_err(|_| format!("[{EXTRA_ROOTS}] isn't PEM certificates"))?).map_err(|e| format!("[{EXTRA_ROOTS}]: {e}"))?;
        }
    }
    Ok(roots)
}

/// Sends `data` (a whole RFC 5322 message, any line endings) from `from` to `to` (addresses).
pub async fn send(egress: &Egress, roots: rustls::RootCertStore, account: &Account, from: &str, to: &[String], data: &str) -> Result<(), Error> {
    let url = reqwest::Url::parse(&format!("smtp://{}:{}/", host_for_url(&account.host), account.port)).map_err(|_| Error::Refused(format!("[{}] isn't a host", account.host)))?;
    if !egress.allow_private() {
        if roll_net::literal_private_host(&url) {
            return Err(Error::Refused(format!("host [{}] is a private address", account.host)));
        }
        if !PORTS.contains(&account.port) {
            return Err(Error::Refused(format!("port [{}] isn't a mail submission port: roll sends mail to port 465 (TLS), 587 or 2525 (STARTTLS)", account.port)));
        }
    }
    let addrs = egress.resolve(&account.host, account.port).await.map_err(|e| match e {
        Refused::Private(h) => Error::Refused(format!("host [{h}] is a private address")),
        other => Error::Refused(format!("host [{}]: {other}", account.host)),
    })?;
    let config = rustls::ClientConfig::builder_with_provider(roll_tls::provider(rustls::crypto::ring::default_provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Connect(format!("TLS: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from(account.host.trim_start_matches('[').trim_end_matches(']').to_string()).map_err(|_| Error::Refused(format!("[{}] isn't a host", account.host)))?;
    tokio::time::timeout(account.timeout, async {
        let tcp = connect(&addrs, &account.host, account.port).await?;
        match account.tls {
            Tls::Implicit => {
                let tls = connector.connect(name, tcp).await.map_err(|e| Error::Connect(format!("TLS with {}:{} failed: {e}", account.host, account.port)))?;
                let mut c = Conn(BufReader::new(tls));
                c.expect("the greeting", &[220]).await?;
                let ehlo = c.command("EHLO", &format!("EHLO {EHLO}"), &[250]).await?;
                submit(&mut c, &ehlo, account, from, to, data).await
            }
            Tls::StartTls => {
                let mut c = Conn(BufReader::new(tcp));
                c.expect("the greeting", &[220]).await?;
                let ehlo = c.command("EHLO", &format!("EHLO {EHLO}"), &[250]).await?;
                if !ehlo.iter().any(|l| l.eq_ignore_ascii_case("STARTTLS")) {
                    let _ = c.quit().await;
                    return Err(Error::Refused(format!("the SMTP server {}:{} doesn't offer STARTTLS: roll sends mail only over TLS", account.host, account.port)));
                }
                c.command("STARTTLS", "STARTTLS", &[220]).await?;
                // Anything the server sent after its `220` would be read as if it came over TLS.
                if !c.0.buffer().is_empty() {
                    return Err(Error::Connect("the SMTP server sent data before the TLS handshake".into()));
                }
                let tls = connector.connect(name, c.0.into_inner()).await.map_err(|e| Error::Connect(format!("TLS with {}:{} failed: {e}", account.host, account.port)))?;
                let mut c = Conn(BufReader::new(tls));
                let ehlo = c.command("EHLO", &format!("EHLO {EHLO}"), &[250]).await?;
                submit(&mut c, &ehlo, account, from, to, data).await
            }
        }
    })
    .await
    .map_err(|_| Error::Connect(format!("the SMTP session with {}:{} timed out", account.host, account.port)))?
}

/// A host as a URL holds it (an IPv6 address in brackets).
fn host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() }
}

async fn connect(addrs: &[std::net::SocketAddr], host: &str, port: u16) -> Result<tokio::net::TcpStream, Error> {
    let mut last = String::from("no address");
    for a in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => last = e.to_string(),
            Err(_) => last = "connect timed out".into(),
        }
    }
    Err(Error::Connect(format!("Connect to {host}:{port} failed: {last}")))
}

/// Signs in and hands the message over, on a session that has TLS.
async fn submit<S: AsyncRead + AsyncWrite + Unpin>(c: &mut Conn<S>, ehlo: &[String], account: &Account, from: &str, to: &[String], data: &str) -> Result<(), Error> {
    let mechanisms: Vec<String> = ehlo
        .iter()
        .filter_map(|l| {
            let u = l.to_ascii_uppercase();
            u.strip_prefix("AUTH ").or_else(|| u.strip_prefix("AUTH=")).map(str::to_string)
        })
        .flat_map(|m| m.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect();
    let pass = account.password.expose();
    if mechanisms.iter().any(|m| m == "PLAIN") {
        let token = Revealed::new(STANDARD.encode(format!("\0{}\0{pass}", account.user)));
        c.command("authentication", &format!("AUTH PLAIN {}", token.expose()), &[235]).await?;
    } else if mechanisms.iter().any(|m| m == "LOGIN") {
        c.command("authentication", "AUTH LOGIN", &[334]).await?;
        c.command("authentication", &STANDARD.encode(&account.user), &[334]).await?;
        let token = Revealed::new(STANDARD.encode(pass));
        c.command("authentication", token.expose(), &[235]).await?;
    } else {
        let _ = c.quit().await;
        return Err(Error::Refused("the SMTP server offers neither AUTH PLAIN nor AUTH LOGIN".into()));
    }
    c.command("the sender", &format!("MAIL FROM:<{from}>"), &[250]).await?;
    for r in to {
        match c.command("the recipient", &format!("RCPT TO:<{r}>"), &[250, 251]).await {
            Ok(_) => {}
            Err(Error::Reply(_, reply)) => {
                let _ = c.command("RSET", "RSET", &[250]).await;
                let _ = c.quit().await;
                return Err(Error::Recipient(r.clone(), reply));
            }
            Err(e) => return Err(e),
        }
    }
    c.command("DATA", "DATA", &[354]).await?;
    c.write(&stuffed(data)).await?;
    c.expect("the message", &[250]).await?;
    let _ = c.quit().await;
    Ok(())
}

/// `data` with CRLF line endings, lines starting with `.` doubled (RFC 5321 4.5.2), and the
/// ending `.` line.
fn stuffed(data: &str) -> String {
    let mut out = String::with_capacity(data.len() + 64);
    for line in data.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

struct Conn<S>(BufReader<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> Conn<S> {
    async fn write(&mut self, s: &str) -> Result<(), Error> {
        let w = self.0.get_mut();
        w.write_all(s.as_bytes()).await.map_err(|e| Error::Connect(format!("the SMTP connection failed: {e}")))?;
        w.flush().await.map_err(|e| Error::Connect(format!("the SMTP connection failed: {e}")))
    }

    /// One line, at most [`LINE_MAX`] bytes, without its line ending.
    async fn line(&mut self) -> Result<String, Error> {
        let mut buf = Vec::new();
        loop {
            let chunk = self.0.fill_buf().await.map_err(|e| Error::Connect(format!("the SMTP connection failed: {e}")))?;
            if chunk.is_empty() {
                return Err(Error::Connect("the SMTP server closed the connection".into()));
            }
            let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            if buf.len() + take > LINE_MAX {
                return Err(Error::Connect(format!("the SMTP server sent a line over {LINE_MAX} bytes")));
            }
            buf.extend_from_slice(&chunk[..take]);
            self.0.consume(take);
            if done {
                let s = String::from_utf8_lossy(&buf);
                return Ok(s.trim_end_matches(['\r', '\n']).to_string());
            }
        }
    }

    /// A reply: its code and text lines (the code's 4 characters off each).
    async fn reply(&mut self) -> Result<(u16, Vec<String>), Error> {
        let mut lines = Vec::new();
        loop {
            let l = self.line().await?;
            let code = l.get(..3).and_then(|c| c.parse::<u16>().ok()).ok_or_else(|| Error::Connect(format!("the SMTP server's reply isn't SMTP: [{}]", l.chars().take(80).collect::<String>())))?;
            let more = l.as_bytes().get(3) == Some(&b'-');
            lines.push(l.get(4..).unwrap_or_default().to_string());
            if lines.len() > REPLY_LINES_MAX {
                return Err(Error::Connect(format!("the SMTP server's reply ran over {REPLY_LINES_MAX} lines")));
            }
            if !more {
                return Ok((code, lines));
            }
        }
    }

    async fn expect(&mut self, step: &'static str, ok: &[u16]) -> Result<Vec<String>, Error> {
        let (code, lines) = self.reply().await?;
        if ok.contains(&code) { Ok(lines) } else { Err(Error::Reply(step, format!("{code} {}", lines.join(" ")))) }
    }

    async fn command(&mut self, step: &'static str, line: &str, ok: &[u16]) -> Result<Vec<String>, Error> {
        self.write(&format!("{line}\r\n")).await?;
        self.expect(step, ok).await
    }

    async fn quit(&mut self) -> Result<(), Error> {
        self.command("QUIT", "QUIT", &[221]).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::stuffed;

    #[test]
    fn dot_stuffing() {
        assert_eq!(stuffed("a\n.b\r\n..c"), "a\r\n..b\r\n...c\r\n.\r\n");
    }
}

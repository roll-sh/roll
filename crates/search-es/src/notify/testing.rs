//! Fake receivers on 127.0.0.1 for the notification tests: an HTTP endpoint (Slack's webhooks,
//! PagerDuty's Events API) and an SMTP server that offers STARTTLS, then AUTH over TLS.

use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_rustls::rustls;

/// One request the HTTP fake took: its request line and body.
#[derive(Debug)]
pub struct Request {
    pub line: String,
    pub body: String,
}

/// An HTTP endpoint answering `200 ok` (`202` and JSON on `/v2/enqueue`; `404` on a path with
/// `fail` or a Slack message to `#fail`; `401` to a PagerDuty event whose dedup key starts with
/// `fail`): its port and what it took.
pub async fn http() -> (u16, UnboundedReceiver<Request>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut r = BufReader::new(sock);
                let mut line = String::new();
                r.read_line(&mut line).await.unwrap();
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).await.unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap();
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
                let len = headers.iter().find(|(k, _)| k == "content-length").map(|(_, v)| v.parse::<usize>().unwrap()).unwrap_or(0);
                let mut body = vec![0u8; len];
                r.read_exact(&mut body).await.unwrap();
                let line = line.trim_end().to_string();
                let body = String::from_utf8(body).unwrap();
                // As the capture's fakes answer (tests/fixtures/xpack/watcher-notify/fakes.py).
                let resp: &[u8] = if line.contains("fail") || body.contains(r##""channel":"#fail""##) {
                    b"HTTP/1.1 404 Not Found\r\ncontent-type: text/html\r\ncontent-length: 15\r\nconnection: close\r\n\r\nno_such_channel"
                } else if line.contains("/v2/enqueue") && body.contains(r#""dedup_key":"fail"#) {
                    b"HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 26\r\nconnection: close\r\n\r\n{\"status\":\"unauthorized\"}\n"
                } else if line.contains("/v2/enqueue") {
                    b"HTTP/1.1 202 Accepted\r\ncontent-type: application/json\r\ncontent-length: 21\r\nconnection: close\r\n\r\n{\"status\":\"success\"}\n"
                } else {
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
                };
                let _ = tx.send(Request { line, body });
                let _ = r.get_mut().write_all(resp).await;
            });
        }
    });
    (port, rx)
}

/// One SMTP session the fake took.
#[derive(Debug, Default)]
pub struct Session {
    /// Whether the message came over TLS.
    pub tls: bool,
    /// `AUTH PLAIN`'s credentials, decoded (`\0user\0password`).
    pub auth: Option<String>,
    pub from: String,
    pub rcpts: Vec<String>,
    pub data: String,
}

/// The SMTP fake: its port, the PEM of the CA its certificate (for `127.0.0.1`) is signed by,
/// and its sessions. A recipient with `reject` in it is refused.
pub struct Smtp {
    pub port: u16,
    pub ca: String,
    pub rx: UnboundedReceiver<Session>,
}

pub async fn smtp() -> Smtp {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(rcgen::CertificateParams::new(Vec::<String>::new()).unwrap(), &ca_key);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap().signed_by(&key, &issuer).unwrap();
    let server = rustls::ServerConfig::builder_with_provider(roll_tls::provider(rustls::crypto::ring::default_provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap())
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (tx, acceptor) = (tx.clone(), acceptor.clone());
            tokio::spawn(async move {
                let mut s = Session::default();
                let mut plain = BufReader::new(sock);
                let _ = plain.get_mut().write_all(b"220 fake ESMTP\r\n").await;
                if dialog(&mut plain, false, &mut s, &tx).await {
                    let Ok(tls) = acceptor.accept(plain.into_inner()).await else { return };
                    s.tls = true;
                    dialog(&mut BufReader::new(tls), true, &mut s, &tx).await;
                }
            });
        }
    });
    Smtp { port, ca: ca_cert.pem(), rx }
}

/// Runs the dialog until `QUIT` (sending the session) or `STARTTLS` (`true`: upgrade).
async fn dialog<S: AsyncRead + AsyncWrite + Unpin>(r: &mut BufReader<S>, tls: bool, s: &mut Session, tx: &UnboundedSender<Session>) -> bool {
    use base64::Engine;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return false;
        }
        let l = line.trim_end().to_string();
        let u = l.to_ascii_uppercase();
        let reply: String = if u.starts_with("EHLO") {
            if tls { "250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME".into() } else { "250-fake\r\n250-STARTTLS\r\n250 8BITMIME".into() }
        } else if u == "STARTTLS" {
            let _ = r.get_mut().write_all(b"220 go ahead\r\n").await;
            return true;
        } else if let Some(t) = l.strip_prefix("AUTH PLAIN ") {
            s.auth = Some(String::from_utf8(base64::engine::general_purpose::STANDARD.decode(t).unwrap()).unwrap());
            "235 ok".into()
        } else if let Some(f) = l.strip_prefix("MAIL FROM:") {
            s.from = f.trim_matches(['<', '>']).to_string();
            "250 ok".into()
        } else if let Some(t) = l.strip_prefix("RCPT TO:") {
            let t = t.trim_matches(['<', '>']).to_string();
            if t.contains("reject") {
                "550 no such user".into()
            } else {
                s.rcpts.push(t);
                "250 ok".into()
            }
        } else if u == "DATA" {
            let _ = r.get_mut().write_all(b"354 go\r\n").await;
            loop {
                let mut d = String::new();
                r.read_line(&mut d).await.unwrap();
                if d == ".\r\n" {
                    break;
                }
                s.data.push_str(&d);
            }
            "250 queued".into()
        } else if u == "QUIT" {
            // Recorded before the reply, so a client that has its `221` finds the session.
            let _ = tx.send(std::mem::take(s));
            let _ = r.get_mut().write_all(b"221 bye\r\n").await;
            return false;
        } else {
            "250 ok".into()
        };
        let _ = r.get_mut().write_all(format!("{reply}\r\n").as_bytes()).await;
    }
}

/// `text` as a base64 body part holds it (the fake's data keeps the encoded parts).
pub fn b64(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

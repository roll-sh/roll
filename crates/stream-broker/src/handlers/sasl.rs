//! SaslHandshake and SaslAuthenticate (PLAIN, SCRAM-SHA-256/512). A successful exchange binds
//! the connection to the credential's stream; SASL v0 (raw tokens after the handshake) is
//! supported for old clients.

use super::{Handled, Reply, now, s};
use crate::auth::{self, Mechanism, Step};
use crate::broker::Broker;
use crate::names::NotAsked;
use crate::server::Session;
use crate::store::Credential;
use bytes::Bytes;
use kafka_protocol::ResponseError;
use kafka_protocol::messages::{SaslAuthenticateRequest, SaslAuthenticateResponse, SaslHandshakeRequest, SaslHandshakeResponse};
use std::sync::Arc;

/// So many exchanges a connection may begin until it has signed in. (Clients begin one, or another when they don't get the mechanism
/// they asked for.)
const HANDSHAKES: u8 = 3;

pub fn handshake(session: &mut Session, version: i16, req: SaslHandshakeRequest) -> Handled {
    if session.handshakes >= HANDSHAKES {
        return Handled { reply: Reply::Close, throttle_ms: 0 };
    }
    session.handshakes += 1;
    let mechanisms = auth::MECHANISMS.iter().map(|m| s(*m)).collect();
    let mut resp = SaslHandshakeResponse::default().with_mechanisms(mechanisms);
    match Mechanism::parse(&req.mechanism) {
        Some(m) => {
            session.mechanism = Some(m);
            session.sasl = Some(auth::Session::new(m));
            session.raw_sasl = version == 0;
        }
        None => resp.error_code = ResponseError::UnsupportedSaslMechanism.code(),
    }
    now(resp)
}

enum Outcome {
    Continue(Vec<u8>),
    Done(Vec<u8>),
    Fail(String),
    /// The catalog can't be asked, or too many are signing in. Kafka's clients give up for good on a refused login (the Java
    /// client throws `SaslAuthenticationException`), and connect again when the connection just ends.
    Away,
}

async fn look_up(b: &Broker, name: &str, from: std::net::IpAddr) -> Result<Option<Credential>, Outcome> {
    b.credential_from(name, from).await.map_err(|e| {
        if let NotAsked::Failed(e) = e {
            tracing::warn!(error = %format!("{e:#}"), "looking up an API key failed");
        }
        Outcome::Away
    })
}

async fn step(b: &Broker, session: &mut Session, token: &[u8]) -> Outcome {
    let from = session.peer.ip();
    let Some(sasl) = session.sasl.as_mut() else { return Outcome::Fail("SaslHandshake required first".into()) };
    let found = match sasl.names(token) {
        Some(name) => match look_up(b, &name, from).await {
            Ok(found) => found,
            Err(away) => return away,
        },
        None => None,
    };
    match sasl.step(token, |name| found.clone().filter(|c| c.username == name), &b.plain).await {
        Step::Continue(c) => Outcome::Continue(c),
        Step::Done { username, response } => {
            // (Again: SCRAM takes a while, and the key may be gone.)
            let cred = match look_up(b, &username, from).await {
                Ok(Some(cred)) => cred,
                Ok(None) => return Outcome::Fail("Authentication failed: invalid credentials".into()),
                Err(away) => return away,
            };
            let Some(stream) = b.stream(&cred.stream_id) else {
                // The fleet reads a stream it hasn't seen from the catalog too: refused only when the
                // catalog says it's gone.
                return match b.store.stream(&cred.stream_id) {
                    Ok(None) => Outcome::Fail("Authentication failed: the stream no longer exists".into()),
                    _ => Outcome::Away,
                };
            };
            if session.pinned && session.stream.as_ref().is_some_and(|s| s.id != stream.id) {
                // A re-authentication can't move a connection to another stream (whose owner may
                // be another node).
                return Outcome::Fail("Authentication failed: this key belongs to another stream than the connection's".into());
            }
            session.stream = Some(stream);
            session.principal = Some(username);
            session.sasl = None;
            session.raw_sasl = false;
            session.handshakes = 0;
            Outcome::Done(response)
        }
        Step::Busy => Outcome::Away,
        Step::Fail(msg) => {
            tracing::debug!(peer = %session.peer, %msg, "SASL authentication failed");
            session.sasl = None;
            Outcome::Fail(msg)
        }
    }
}

pub async fn authenticate(b: &Arc<Broker>, session: &mut Session, req: SaslAuthenticateRequest) -> Handled {
    let mut resp = SaslAuthenticateResponse::default();
    match step(b, session, &req.auth_bytes).await {
        Outcome::Continue(c) => resp.auth_bytes = Bytes::from(c),
        Outcome::Done(r) => resp.auth_bytes = Bytes::from(r),
        Outcome::Fail(msg) => {
            resp.error_code = ResponseError::SaslAuthenticationFailed.code();
            resp.error_message = Some(s(msg));
            // As Kafka: the error, and then the connection closes.
            session.stream = None;
            return Handled { reply: Reply::Last(resp.into()), throttle_ms: 0 };
        }
        Outcome::Away => {
            session.stream = None;
            return Handled { reply: Reply::Close, throttle_ms: 0 };
        }
    }
    now(resp)
}

/// A raw (SASL v0) token: the reply to frame back, or `None` to close the connection.
pub async fn raw_token(b: &Broker, session: &mut Session, frame: &[u8]) -> Option<Bytes> {
    match step(b, session, frame).await {
        Outcome::Continue(c) | Outcome::Done(c) => Some(Bytes::from(c)),
        Outcome::Fail(_) | Outcome::Away => None,
    }
}

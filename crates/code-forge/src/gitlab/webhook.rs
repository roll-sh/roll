//! GitLab's webhook deliveries (docs.gitlab.com/user/project/integrations/webhooks/).
//!
//! A project hook roll registers carries the connection's secret twice: as the secret token
//! GitLab sends back in `X-Gitlab-Token`, and (GitLab 19.0 and later) as a signing token,
//! derived from the secret, that signs each delivery Standard-Webhooks style in
//! `webhook-signature`. Every delivery must carry the token; a signature, when there is one,
//! must verify too. Older GitLab ignores the signing token and sends the token alone.

use super::model::{IssueHook, MergeRequestHook, NoteHook, PushHook};
use crate::error::ForgeError;
use crate::event::{Event, Headers};
use crate::forge::Secret;
use crate::Result;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::{Digest, Sha256};

/// Check a delivery's `X-Gitlab-Token` against the connection's secret, in constant time.
pub fn verify_token(headers: &Headers, secret: &str) -> Result<()> {
    if secret.is_empty() {
        return Err(invalid("no webhook secret to check against"));
    }
    let token = headers.get("X-Gitlab-Token").ok_or_else(|| invalid("no X-Gitlab-Token"))?;
    if same(token.as_bytes(), secret.as_bytes()) { Ok(()) } else { Err(invalid("X-Gitlab-Token doesn't match")) }
}

/// Check a delivery against the connection's secret, in constant time.
pub fn verify(headers: &Headers, body: &[u8], secret: &str) -> Result<()> {
    verify_token(headers, secret)?;
    let Some(signatures) = headers.get("webhook-signature") else {
        return Ok(());
    };
    let (Some(id), Some(timestamp)) = (headers.get("webhook-id"), headers.get("webhook-timestamp")) else {
        return Err(invalid("webhook-signature without webhook-id and webhook-timestamp"));
    };
    let key = signing_key(secret);
    // The body is hashed once, however many signatures there are.
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("hmac takes any key length");
    for part in [id.as_bytes(), b".", timestamp.as_bytes(), b".", body] {
        mac.update(part);
    }
    let signed = signatures.split(' ').filter_map(|s| s.strip_prefix("v1,")).filter_map(|s| STANDARD.decode(s).ok()).any(|sig| mac.clone().verify_slice(&sig).is_ok());
    if signed { Ok(()) } else { Err(invalid("webhook-signature doesn't verify")) }
}

/// Read a verified delivery. What roll doesn't act on is [`Event::Ignored`] with GitLab's name
/// for it: tag pushes, pipelines, wiki pages, comments on commits, work items other than issues.
pub fn parse(headers: &Headers, body: &[u8]) -> Result<Event> {
    #[derive(serde::Deserialize)]
    struct Kind {
        #[serde(default)]
        object_kind: Option<String>,
        #[serde(default)]
        event_type: Option<String>,
    }
    let kind: Kind = decode(body)?;
    let Some(object_kind) = kind.object_kind else {
        let name = headers.get("X-Gitlab-Event").unwrap_or("delivery without object_kind");
        return Ok(Event::Ignored(name.to_owned()));
    };
    Ok(match object_kind.as_str() {
        "push" => Event::Push(decode::<PushHook>(body)?.draft()),
        "merge_request" => {
            let hook: MergeRequestHook = decode(body)?;
            match hook.review() {
                Some(review) => Event::Review(review),
                None => Event::Change(hook.draft()),
            }
        }
        // Confidential issues stay on GitLab: roll's hook doesn't ask for them, and one made
        // confidential later stops here.
        "issue" => {
            let hook: IssueHook = decode(body)?;
            if hook.object_attributes.confidential {
                Event::Ignored("confidential issue".into())
            } else {
                Event::Issue(hook.draft())
            }
        }
        "note" if kind.event_type.as_deref() == Some("confidential_note") => Event::Ignored("confidential_note".into()),
        "note" => match decode::<NoteHook>(body)?.draft() {
            Ok(comment) => Event::Comment(comment),
            Err(what) => Event::Ignored(what),
        },
        other => Event::Ignored(other.to_owned()),
    })
}

/// Every event a delivery carries: GitLab sends one per delivery (a push of several branches
/// is several deliveries).
/// The headers [`parse_all`], [`delivery_id`] and [`repository_id`] read: all a recorded
/// delivery keeps (never `X-Gitlab-Token`, the secret itself).
pub const PARSE_HEADERS: &[&str] = &["X-Gitlab-Event", "webhook-id", "Idempotency-Key", "X-Gitlab-Event-UUID"];

pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>> {
    Ok(vec![parse(headers, body)?])
}

/// A delivery's id, the same on every retry of it, for de-duplication: `webhook-id` (GitLab
/// 19.0 and later), else `Idempotency-Key` (17.4), else `X-Gitlab-Event-UUID`, which older
/// GitLab sends once per event (roll has one hook per project, so one delivery per event).
pub fn delivery_id(headers: &Headers, _body: &[u8]) -> Option<String> {
    ["webhook-id", "Idempotency-Key", "X-Gitlab-Event-UUID"].into_iter().find_map(|h| headers.get(h)).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// The project a delivery is about: its numeric id, as [`crate::RemoteRepo::id`] has it.
pub fn repository_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    [&v["project"]["id"], &v["project_id"]].into_iter().find_map(serde_json::Value::as_u64).map(|id| id.to_string())
}

/// The signing token roll registers for `secret`: GitLab's `whsec_<base64 of 32 bytes>`.
/// Derived, so the secret stays the only thing roll stores; GitLab never returns it.
pub fn signing_token(secret: &Secret) -> Secret {
    Secret::new(format!("whsec_{}", STANDARD.encode(signing_key(secret.expose()))))
}

fn signing_key(secret: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac takes any key length");
    mac.update(b"roll gitlab webhook signing token");
    mac.finalize().into_bytes().into()
}

/// Equal in constant time, whatever the lengths: digests of both are compared.
fn same(a: &[u8], b: &[u8]) -> bool {
    let (a, b) = (Sha256::digest(a), Sha256::digest(b));
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| invalid(&format!("GitLab payload: {e}")))
}

fn invalid(what: &str) -> ForgeError {
    ForgeError::Invalid(what.to_owned())
}

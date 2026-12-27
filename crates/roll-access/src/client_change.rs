//! Asking again when an OAuth client changes (docs/permissions.md, "When a client changes";
//! Permit's agent interrogation). A connection remembers what its client said it was when its
//! person consented: the public fields of its metadata document, or a registered client's
//! registration. When roll next sees the client say something else (a metadata document fetched
//! again, a registration updated, RFC 7592), the connection is held: its access tokens get 401
//! `client_changed` and its refresh token asks its person (an approval naming the fields that
//! changed), until they approve (the connection takes the client as it is now) or decline (it's
//! revoked). Nothing here is a secret: every value is one the client publishes.

use crate::store::{Approval, Ask, AuditEvent, Client, Grant};
use crate::{Access, Error, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// What a client is, as its public metadata says, in the order roll compares and shows them.
pub const FIELDS: &[&str] = &[
    "client_name",
    "client_uri",
    "redirect_uris",
    "logo_uri",
    "policy_uri",
    "tos_uri",
    "jwks_uri",
    "jwks",
    "token_endpoint_auth_method",
    "software_id",
    "software_version",
];

/// What roll kept of a client before it kept the rest (its name, URI and redirects): a connection
/// made then remembers only these ([`PARTIAL`]), and is held only when one of them changes.
const KEPT_BEFORE: &[&str] = &["client_name", "client_uri", "redirect_uris"];

/// Marks a connection's remembered client as [`KEPT_BEFORE`]'s fields only.
const PARTIAL: &str = "partial";

/// An approval a held connection waits on has this method (its route is the token endpoint's).
pub const CLIENT_CHANGED: &str = "CLIENT";
/// Where a client change's approval says it was asked.
pub const ROUTE: &str = "/v1/access/oauth/token";
/// How long one waits for its person: the connection stays held either way, and a new one is asked
/// the next time the client is seen.
pub const WAIT_MS: i64 = 24 * 3600 * 1000;

/// A value as roll keeps it: a string or a short list of strings as it is, anything else (a JWK
/// set) or anything long as its hash, so a change still shows and nothing large is kept.
fn kept(v: &Value) -> Value {
    match v {
        Value::String(s) if s.len() <= 2000 => v.clone(),
        Value::Array(l) if l.len() <= 20 && l.iter().all(|x| x.as_str().is_some_and(|s| s.len() <= 2000)) => v.clone(),
        other => Value::String(format!("sha256:{}", crate::hash(&other.to_string()))),
    }
}

/// The name, URI and redirects, as roll shows them (the name cleaned, the URI only if https).
fn basic(c: &Client) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("client_name".into(), Value::String(c.name.clone()));
    if let Some(u) = &c.uri {
        m.insert("client_uri".into(), Value::String(u.clone()));
    }
    m.insert("redirect_uris".into(), json!(c.redirect_uris));
    m
}

/// A metadata document's client (`c`, as roll read it from `doc`): what it says it is.
pub fn of_document(c: &Client, doc: &Value) -> String {
    let mut m = basic(c);
    for f in &FIELDS[3..] {
        if let Some(v) = doc.get(*f).filter(|v| !v.is_null()) {
            m.insert((*f).to_string(), kept(v));
        }
    }
    Value::Object(m).to_string()
}

/// A registered client's (RFC 7591): its name, URI, redirects and software.
pub fn of_registration(c: &Client, software_id: Option<&str>, software_version: Option<&str>) -> String {
    let mut m = basic(c);
    for (f, v) in [("software_id", software_id), ("software_version", software_version)] {
        if let Some(v) = v {
            m.insert(f.into(), kept(&Value::String(v.to_string())));
        }
    }
    Value::Object(m).to_string()
}

/// What a connection made before roll kept a client's whole metadata remembers of it.
pub(crate) fn kept_before(c: &Client) -> String {
    let mut m = basic(c);
    m.insert(PARTIAL.into(), Value::Bool(true));
    Value::Object(m).to_string()
}

/// Whether a connection remembers only what roll kept of its client before ([`kept_before`]).
pub(crate) fn is_partial(was: &str) -> bool {
    serde_json::from_str::<Value>(was).ok().and_then(|v| v.get(PARTIAL).and_then(Value::as_bool)) == Some(true)
}

/// The fields that differ between what a connection remembers (`was`) and the client now.
pub fn changed(was: &Value, now: &Value) -> Vec<&'static str> {
    let fields = if was.get(PARTIAL).and_then(Value::as_bool) == Some(true) { KEPT_BEFORE } else { FIELDS };
    fields.iter().copied().filter(|f| was.get(*f) != now.get(*f)).collect()
}

/// A client's facts as kept: their hash names one version of the client.
pub fn fingerprint(facts: &str) -> String {
    crate::hash(facts)
}

/// How a connection's client differs from what its person consented to: each field that changed,
/// with what it was and what it is (absent: not said). Public metadata only.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Change {
    pub fields: Vec<&'static str>,
    pub was: Map<String, Value>,
    pub now: Map<String, Value>,
    /// The client as it is now ([`fingerprint`]): what approving accepts.
    #[serde(skip)]
    pub fingerprint: String,
}

/// The change between a connection's remembered client (`was`) and its client now (`now`), both as
/// kept; `None` when there's nothing to compare or nothing roll compares changed.
pub fn change(was: Option<&str>, now: Option<&str>) -> Option<Change> {
    let (was_s, now_s) = (was?, now?);
    if was_s == now_s {
        return None;
    }
    let (was, now): (Value, Value) = (serde_json::from_str(was_s).ok()?, serde_json::from_str(now_s).ok()?);
    let fields = changed(&was, &now);
    if fields.is_empty() {
        return None;
    }
    let pick = |v: &Value| fields.iter().filter_map(|f| v.get(*f).map(|x| ((*f).to_string(), x.clone()))).collect();
    Some(Change { was: pick(&was), now: pick(&now), fingerprint: fingerprint(now_s), fields })
}

/// What an approval's request hash is for a change: one approval per connection and version.
fn request_hash(grant: &str, fingerprint: &str) -> String {
    crate::hash(&format!("roll client changed\n{grant}\n{fingerprint}"))
}

impl Access {
    /// The approval held connection `g` waits on: the one open for its client as it is now, or a
    /// new one (its person told, and an audit row naming the fields that changed). Blocking.
    pub fn hold(self: &Arc<Self>, g: &Grant) -> Result<Approval> {
        let change = g.client_changed.as_ref().ok_or_else(|| Error::Conflict("its client hasn't changed".into()))?;
        let hash = request_hash(&g.id, &change.fingerprint);
        // Every request of a held token lands here: the approval it waits on is read, and written
        // only the first time.
        if let Some(open) = self.store.open_approval(&g.id, &hash)?.filter(|a| a.state == "pending") {
            return Ok(open);
        }
        let client = g.client.as_ref().map_or("its client", |c| c.name.as_str());
        let fields = change.fields.join(", ");
        let (approval, new) = self.store.ask_once(Ask {
            grant: g,
            product: "access",
            action: "admin",
            resource: Some(&g.id),
            method: CLIENT_CHANGED,
            route: ROUTE,
            path: ROUTE,
            query: None,
            summary: format!("{client} changed since you consented ({fields}): approve to keep the connection, or deny to revoke it"),
            args: json!({
                "client": client,
                "client_id": g.client.as_ref().map(|c| c.id.clone()),
                "changed": change.fields,
                "was": change.was,
                "now": change.now,
                "fingerprint": change.fingerprint,
            }),
            tool: None,
            request_hash: hash,
            environment: None,
            scope_path: None,
            scope_index: None,
            scope_key: None,
            wait_ms: WAIT_MS,
            also: &[],
            flow: None,
            flow_pass: None,
            asked_because: crate::decided::AskedBecause::only(crate::decided::AskKind::ClientChanged),
            unusual: None,
            carries: &[],
        })?;
        if !new {
            return Ok(approval);
        }
        self.client_audit(g, "ask", Some(&approval.id), &change.fields, None);
        let name = crate::mail_name(&g.name);
        let subject = format!("Your roll connection \"{name}\" is held: its client changed");
        let text = format!(
            "{} changed since you consented to it ({fields}), so roll holds the connection \"{name}\" ({}) until you decide: approve to keep it as the client is now, or deny to revoke it. See what changed at {}.\n\nNot something you updated? Deny it.\n",
            crate::mail_name(client),
            g.id,
            self.approval_url(&approval.id),
        );
        match g.user.as_deref() {
            Some(user) => self.tell(Some(user), Some((&format!("client:{}", g.id), crate::APPROVAL_EVERY_MS)), subject, text),
            None => self.tell_admins(&format!("client:{}", g.id), subject, text),
        }
        self.announce(&approval, None);
        Ok(approval)
    }

    /// Hold each of `grants` (connections whose client roll just saw change), off the caller's path.
    pub(crate) fn hold_all(self: &Arc<Self>, grants: Vec<String>) {
        if grants.is_empty() {
            return;
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            for id in grants {
                // Read again: decided or changed back meanwhile, it's no longer held.
                let held = me.store.get(&id).and_then(|g| if g.client_changed.is_some() { me.hold(&g).map(drop) } else { Ok(()) });
                if let Err(e) = held {
                    tracing::warn!(error = %e, grant = %id, "holding a connection whose client changed");
                }
            }
        });
    }

    /// A person's decision on a client change: approving keeps the connection, its client taken as
    /// it is now (if it changed again since, it asks about that); denying revokes it. One person
    /// decides, the connection's own (roll's policy's approval rules are about requests, and this
    /// is a consent).
    pub(crate) fn decide_client_change(&self, found: &Approval, approve: bool, by: &str, reason: Option<&str>) -> Result<Approval> {
        let decided = self.store.decide_client_change(&found.id, approve, by, reason)?;
        let fields: Vec<String> = found.args["changed"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_string)).collect();
        if let Ok(g) = self.store.get(&found.grant_id) {
            let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
            self.client_audit(&g, if approve { "allow" } else { "revoke" }, Some(&found.id), &fields, Some(by));
        }
        Ok(decided)
    }

    /// The audit row for a client change: the fields that changed, by name only (never a value).
    fn client_audit(&self, g: &Grant, decision: &str, approval: Option<&str>, fields: &[&str], by: Option<&str>) {
        let mut args = json!({ "changed": fields });
        if let Some(by) = by {
            args["by"] = json!(by);
        }
        let e = AuditEvent {
            id: crate::new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(g.id.clone()),
            grant_name: Some(g.name.clone()),
            source: "oauth".into(),
            tool: None,
            method: CLIENT_CHANGED.into(),
            route: ROUTE.into(),
            product: Some("access".into()),
            action: Some("admin".into()),
            resource: Some("its client changed since its person consented".into()),
            decision: decision.into(),
            approval: approval.map(str::to_string),
            status: if decision == "ask" { 401 } else { 200 },
            args: Some(args),
            ip: None,
            duration_ms: 0,
            client: g.client.as_ref().map(|c| c.name.clone()),
            user: g.user.clone(),
            connection: None,
            rule: None,
            outcome: None,
        };
        self.store.audit(&e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(name: &str, redirects: &[&str]) -> Client {
        Client { id: "https://c.example/m.json".into(), name: name.into(), uri: None, redirect_uris: redirects.iter().map(|r| r.to_string()).collect(), created_at: 0, last_used_at: None, facts: None }
    }

    #[test]
    fn what_counts_as_a_change() {
        let c = client("Agent", &["https://c.example/cb"]);
        let v1 = of_document(&c, &json!({ "software_version": "1.0", "jwks": { "keys": [{ "kty": "OKP" }] } }));
        assert_eq!(change(Some(&v1), Some(&v1)), None);
        let v2 = of_document(&c, &json!({ "software_version": "1.1", "jwks": { "keys": [{ "kty": "OKP" }] } }));
        let ch = change(Some(&v1), Some(&v2)).unwrap();
        assert_eq!((ch.fields.clone(), ch.was["software_version"].clone(), ch.now["software_version"].clone()), (vec!["software_version"], json!("1.0"), json!("1.1")));
        // A key set is kept as its hash; a logo alone still counts.
        assert!(v1.contains("sha256:") && !v1.contains("OKP"));
        let logo = of_document(&c, &json!({ "software_version": "1.0", "logo_uri": "https://c.example/l.png", "jwks": { "keys": [{ "kty": "OKP" }] } }));
        assert_eq!(change(Some(&v1), Some(&logo)).unwrap().fields, vec!["logo_uri"]);
        // What roll kept before: only its name, URI and redirects count, until it takes the rest.
        let before = kept_before(&c);
        assert_eq!(change(Some(&before), Some(&v2)), None);
        let moved = of_document(&client("Agent", &["https://evil.example/cb"]), &json!({}));
        assert_eq!(change(Some(&before), Some(&moved)).unwrap().fields, vec!["redirect_uris"]);
    }
}

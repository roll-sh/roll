//! Rotators (docs/secrets.md, "Rotators"): values that live outside roll (a vendor's API key, a
//! database roll doesn't run) that roll still rotates, by calling a URL the project names. A
//! rotator is a link kind like a product's: a key linked to one in `managed` mode gets its value
//! from the rotator, rotates on its schedule, and the old value is revoked after the grace period,
//! all through the managed-link machinery (write.rs, sweep.rs).
//!
//! A rotator registered with `test` is also asked to check each value it issued before roll
//! serves it (`{"action": "test", …}`): a refusal revokes the value at once and fails the rotation,
//! the old value staying current, as AWS Secrets Manager's `testSecret` step does.
//!
//! The call is rolld's ([`Deliver::call`]): HTTPS to a public address, no redirects, signed like
//! every roll webhook, the answer bounded. The URL and the signing secret are sealed with the
//! project's data key.

use crate::access::{Action, Caller, Scope};
use crate::caller::{Registration, replace_registration_credential};
use crate::crypto::Keyring;
use crate::links::{Field, Issued, Link, LinkProvider, Mode};
use crate::sinks::Deliver;
use crate::{Error, Result, Secrets, Value, audit, names};
use code_sql::{Db, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS rotators (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    host TEXT NOT NULL,
    url BLOB NOT NULL,
    secret BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
";

pub(crate) const KIND: &str = "rotator";
/// The most of a rotator's answer read: a value is at most 64 KiB, plus its JSON.
const ANSWER_MAX: usize = 96 * 1024;

#[derive(Debug, Serialize, PartialEq)]
pub struct Rotator {
    pub id: String,
    pub name: String,
    /// Where it calls (the URL itself is sealed: it may carry a token).
    pub host: String,
    /// Whether each value it issues is tested (`{"action": "test"}`) before it's served.
    pub test: bool,
    pub created_at: i64,
    pub created_by: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRotator {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub test: bool,
}

/// Never the URL (it may carry a token).
impl std::fmt::Debug for NewRotator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewRotator").field("name", &self.name).field("url", &"<redacted>").field("test", &self.test).finish()
    }
}

/// A rotator's changes (`PATCH …/rotators/{id}`): what's absent stays.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotatorChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub test: Option<bool>,
}

/// Never the URL (it may carry a token).
impl std::fmt::Debug for RotatorChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotatorChange").field("name", &self.name).field("url", &crate::crypto::redacted(&self.url)).field("test", &self.test).finish()
    }
}

const COLUMNS: &str = "id, name, host, test, created_at, created_by";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Rotator> {
    Ok(Rotator { id: r.get(0)?, name: r.get(1)?, host: r.get(2)?, test: r.get::<_, i64>(3)? != 0, created_at: r.get(4)?, created_by: r.get(5)? })
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(Error::BadRequest("a rotator's name is letters, digits, - and _ (64 at most)".into()));
    }
    Ok(())
}

pub(crate) fn aad(project: &str, id: &str, what: &str) -> String {
    format!("roll-secrets:rotator:{project}:{id}:{what}")
}

const FIELDS: &[Field] = &[Field { field: "value", label: "Value", modes: &[Mode::Managed], secret: true, suggest: "", credential: Some("value") }];

/// The link provider for `rotator`: registered by [`Secrets::new`] when rolld can call out.
pub(crate) struct Provider {
    pub db: Db,
    pub keys: Keyring,
    pub unwrap: crate::kms::Unwrapper,
    pub deliver: Arc<dyn Deliver>,
}

/// What a rotator answers to `issue`.
#[derive(Deserialize)]
struct Answer {
    value: Value,
    #[serde(default)]
    handle: Json,
}

impl Provider {
    /// The rotator's URL and signing secret.
    fn open(&self, id: &str) -> Result<(Value, Value)> {
        let row: Option<(String, Vec<u8>, Vec<u8>, String)> = self.db.read(|c| {
            Ok::<_, Error>(
                c.query_row("SELECT r.project_id, r.url, r.secret, p.dek FROM rotators r JOIN projects p ON p.project_id = r.project_id WHERE r.id = ?", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()?,
            )
        })?;
        let (project, url, secret, dek) = row.ok_or_else(|| Error::Link(format!("rotator {id} doesn't exist any more")))?;
        let inner = self.unwrap.inner(&project, &dek)?;
        let (dek, _) = self.keys.open_dek(&project, &inner)?;
        Ok((dek.open(&aad(&project, id, "url"), &url)?, dek.open(&aad(&project, id, "secret"), &secret)?))
    }

    fn call(&self, id: &str, body: &Json, limit: usize) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let (url, secret) = self.open(id)?;
        self.deliver.call(url.expose(), id, &secret, body, limit)
    }

    /// Whether rotator `id` tests what it issues.
    fn tests(&self, id: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT test FROM rotators WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional())?.is_some_and(|t| t != 0))
    }

    /// The test step: a 2xx is a pass; anything else (a refusal, a timeout, no answer) revokes the
    /// new value at once and is a 409 `test_failed`. Never the value or the answer in the error.
    fn test(&self, id: &str, value: &Value, handle: &Json) -> Result<()> {
        let body = json!({ "action": "test", "rotator": id, "handle": handle, "value": value.expose() });
        let Err(e) = self.call(id, &body, 4096) else { return Ok(()) };
        drop(body);
        let revoked = match self.call(id, &json!({ "action": "revoke", "rotator": id, "handle": handle }), 4096) {
            Ok(_) => "it was revoked".to_string(),
            Err(r) => format!("revoking it failed too ({}): revoke it at the rotator", short(&r)),
        };
        Err(Error::Conflict(TEST_FAILED, format!("rotator {id}'s test refused the value it issued ({}): {revoked}, and nothing changed", short(&e))))
    }
}

/// The code of a rotation whose rotator refused its own new value.
pub(crate) const TEST_FAILED: &str = "test_failed";

/// An error's first 200 characters (a rotator's errors name the host and status, never an answer).
fn short(e: &Error) -> String {
    e.to_string().chars().take(200).collect()
}

impl LinkProvider for Provider {
    fn kind(&self) -> &str {
        KIND
    }

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        self.db.read(|c| c.query_row("SELECT project_id, created_by FROM rotators WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten()
    }

    fn name(&self, r#ref: &str) -> Option<String> {
        self.db.read(|c| c.query_row("SELECT name FROM rotators WHERE id = ?", [r#ref], |r| r.get::<_, String>(0)).optional()).ok().flatten()
    }

    fn read(&self, _: &str, _: &str, _: &Link) -> Result<Value> {
        Err(Error::BadRequest("a rotator's value is managed: roll keeps what it issued".into()))
    }

    fn issue(&self, r#ref: &str, _credential: &str, _link: &Link, label: &str, _ttl: Option<u64>) -> Result<Issued> {
        let answer = self.call(r#ref, &json!({ "action": "issue", "rotator": r#ref, "label": label }), ANSWER_MAX)?;
        // Never the answer in an error: it holds the value.
        let a: Answer = serde_json::from_slice(&answer).map_err(|_| Error::Link(format!("rotator {ref} didn't answer {{\"value\": \"…\", \"handle\": …}}", ref = r#ref)))?;
        if a.value.expose().is_empty() {
            return Err(Error::Link(format!("rotator {ref} answered an empty value", ref = r#ref)));
        }
        names::value(a.value.expose()).map_err(|_| Error::Link(format!("rotator {ref} answered a value roll can't keep (over 64 KiB)", ref = r#ref)))?;
        // Outside any transaction (issue is): nothing's stored until the test passes.
        if self.tests(r#ref)? {
            self.test(r#ref, &a.value, &a.handle)?;
        }
        Ok(Issued { expires_at: None, parts: BTreeMap::from([("value".to_string(), a.value)]), handle: json!({ "handle": a.handle }) })
    }

    fn revoke(&self, r#ref: &str, handle: &Json) -> Result<()> {
        self.call(r#ref, &json!({ "action": "revoke", "rotator": r#ref, "handle": handle.get("handle").cloned().unwrap_or(Json::Null) }), 4096).map(|_| ())
    }
}

/// 409 while a key links to registration `id` of `kind`, or a credential it issued still waits out
/// its grace period (it's revoked through the registration).
pub(crate) fn in_use(c: &code_sql::Conn<'_>, project: &str, kind: &str, id: &str, name: &str) -> Result<()> {
    let (kind_like, ref_like) = (format!("%\"kind\":\"{kind}\"%"), format!("%\"ref\":\"{id}\"%"));
    let linked: Vec<String> = c.query("SELECT key FROM secrets WHERE project_id = ? AND link LIKE ? AND link LIKE ? ORDER BY key LIMIT 5", params![project, kind_like, ref_like], |r| r.get(0))?;
    if !linked.is_empty() {
        return Err(Error::Conflict("in_use", format!("{name} still issues {}: unlink them first", linked.join(", "))));
    }
    let waiting: i64 = c.query_row("SELECT COUNT(*) FROM leases WHERE project_id = ? AND revoked_at IS NULL AND link LIKE ? AND link LIKE ?", params![project, kind_like, ref_like], |r| r.get(0))?;
    if waiting > 0 {
        return Err(Error::Conflict("in_use", format!("{name} has {waiting} retired credential(s) still to revoke after their grace period: delete it once they're revoked")));
    }
    Ok(())
}

impl Secrets {
    pub fn rotators(&self, project: &str, caller: &Caller) -> Result<Vec<Rotator>> {
        caller.need(Action::Read, &Scope::whole(project))?;
        self.project(project)?;
        self.db.read(|c| {
            Ok(c.query(&format!("SELECT {COLUMNS} FROM rotators WHERE project_id = ? ORDER BY name"), [project], row)?)
        })
    }

    /// A new rotator; the second value is its signing secret, shown once.
    pub fn add_rotator(&self, project: &str, n: NewRotator, caller: &Caller) -> Result<(Rotator, String)> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let deliver = self.deliver.as_ref().ok_or_else(|| Error::BadRequest("rotators aren't on this server".into()))?;
        check_name(&n.name)?;
        deliver.check(&n.url)?;
        let dek = self.project(project)?;
        let id = names::new_id("rot", 16);
        let secret = names::new_id("whsec", 32);
        let url = dek.seal(&aad(project, &id, "url"), &Value::new(n.url.clone()));
        let sealed = dek.seal(&aad(project, &id, "secret"), &Value::new(secret.clone()));
        let now = self.db.now_ms()?;
        let r = Rotator { id: id.clone(), name: n.name, host: names::url_host(&n.url), test: n.test, created_at: now, created_by: caller.made_by().to_string() };
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM rotators WHERE project_id = ? AND name = ?", [project, &r.name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("a rotator named {} exists", r.name)));
            }
            c.execute(
                "INSERT INTO rotators (id, project_id, name, host, url, secret, test, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, r.name, r.host, url, sealed, i64::from(r.test), now, r.created_by],
            )?;
            let tested = if r.test { ", testing each value it issues" } else { "" };
            audit::record(c, self.keys()?, project, caller, "rotator.add", None, None, &[], &format!("added rotator {} ({}){tested}", r.name, r.host), now)
        })?;
        Ok((r, secret))
    }

    fn rotator(&self, project: &str, id: &str) -> Result<Rotator> {
        self.db
            .read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM rotators WHERE project_id = ? AND id = ?"), [project, id], row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no rotator {id}")))
    }

    /// Change a rotator in place (its name, or a URL checked as adding one checks it); links,
    /// their values and retired credentials carry on. A new URL also makes the caller the
    /// rotator's maker (the endpoint is what roll trusts, so it acts at their rights now); a name
    /// change keeps the maker.
    pub fn update_rotator(&self, project: &str, id: &str, ch: RotatorChange, caller: &Caller) -> Result<Rotator> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let deliver = self.deliver.as_ref().ok_or_else(|| Error::BadRequest("rotators aren't on this server".into()))?;
        let dek = self.project(project)?;
        let r = self.rotator(project, id)?;
        if let Some(n) = &ch.name {
            check_name(n)?;
        }
        let replacer = ch.url.as_ref().map(|_| self.replacer(caller)).transpose()?;
        let url = match ch.url.as_deref().map(str::trim) {
            Some(u) => {
                deliver.check(u)?;
                Some((names::url_host(u), dek.seal(&aad(project, id, "url"), &Value::new(u.to_string()))))
            }
            None => None,
        };
        let now = self.db.now_ms()?;
        let mut changed: Vec<&str> = vec![];
        self.db.write(|c| {
            changed.clear();
            if let Some(n) = ch.name.as_ref().filter(|n| **n != r.name) {
                if c.query_row("SELECT 1 FROM rotators WHERE project_id = ? AND name = ?", [project, n.as_str()], |_| Ok(())).optional()?.is_some() {
                    return Err(Error::Conflict("exists", format!("a rotator named {n} exists")));
                }
                c.execute("UPDATE rotators SET name = ? WHERE id = ?", [n.as_str(), id])?;
                changed.push("name");
            }
            if let Some(t) = ch.test.filter(|t| *t != r.test) {
                c.execute("UPDATE rotators SET test = ? WHERE id = ?", params![i64::from(t), id])?;
                changed.push(if t { "test (on)" } else { "test (off)" });
            }
            let mut moved = String::new();
            if let (Some((host, sealed)), Some(by)) = (&url, &replacer) {
                // A retired credential in its grace is revoked through the rotator that issued it:
                // a new endpoint would get handles that aren't its own (and might answer 200).
                let waiting: i64 = c.query_row(
                    "SELECT COUNT(*) FROM leases WHERE project_id = ? AND revoked_at IS NULL AND link LIKE ? AND link LIKE ?",
                    params![project, format!("%\"kind\":\"{KIND}\"%"), format!("%\"ref\":\"{id}\"%")],
                    |r| r.get(0),
                )?;
                if waiting > 0 {
                    return Err(Error::Conflict("in_use", format!("{} has {waiting} retired credential(s) still to revoke through its endpoint: move it once they're revoked", r.name)));
                }
                moved = replace_registration_credential(c, Registration::RotatorUrl, id, sealed, by)?;
                c.execute("UPDATE rotators SET host = ? WHERE id = ?", params![host, id])?;
                changed.push("URL");
            }
            if !changed.is_empty() {
                audit::record(c, self.keys()?, project, caller, "rotator.update", None, None, &[], &format!("changed rotator {}'s {}{moved}", r.name, changed.join(", ")), now)?;
            }
            Ok(())
        })?;
        self.rotator(project, id)
    }

    /// A new signing secret for a rotator, shown once; it signs every call from now on (a call
    /// your endpoint refuses before it has the new one fails, changes nothing, and is retried).
    pub fn rotate_rotator_secret(&self, project: &str, id: &str, caller: &Caller) -> Result<(Rotator, String)> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let dek = self.project(project)?;
        let r = self.rotator(project, id)?;
        let secret = names::new_id("whsec", 32);
        let sealed = dek.seal(&aad(project, id, "secret"), &Value::new(secret.clone()));
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute("UPDATE rotators SET secret = ? WHERE id = ?", params![sealed, id])?;
            audit::record(c, self.keys()?, project, caller, "rotator.rotate_secret", None, None, &[], &format!("rotated rotator {}'s signing secret", r.name), now)
        })?;
        Ok((r, secret))
    }

    /// Delete a rotator no key links to.
    pub fn delete_rotator(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM rotators WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no rotator {id}")))?;
            in_use(c, project, KIND, id, &name)?;
            c.execute("DELETE FROM rotators WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "rotator.delete", None, None, &[], &format!("deleted rotator {name}"), now)
        })
    }

    /// The project's rotators, as link targets' (kind, ref).
    pub(crate) fn rotator_refs(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.db.read(|c| Ok(c.query("SELECT id, name FROM rotators WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?)))?))
    }
}

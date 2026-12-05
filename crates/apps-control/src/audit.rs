//! What an audit entry says a settings change did (docs/apps/README.md, "Audit trail"): each key
//! a request set, with its value before and after for plain settings, and only its name for
//! anything that can hold a secret (an environment's access, its runtime config, its checks'
//! headers). Variables never come here: their entries name them (`audit.variables`).

use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

/// How long a deferred entry waits for its change to finish before the reaper publishes it as it
/// was first written (its change crashed part way, or its node went).
pub const STALE_PENDING_MS: i64 = 3_600_000;

/// An entry of the audit trail (`audit.<what>`): who changed what, never a value. It commits in
/// the same transaction as the first write of the change it records ([`crate::store::Store::audited`],
/// [`crate::Apps::audited`]): a change that wrote something has its entry, and one that failed
/// before writing anything has none.
#[derive(Clone, Debug)]
pub struct Audit {
    kind: String,
    /// A project's own change (no service: signing, drains, limits, notification targets).
    project: Option<String>,
    service: String,
    env: String,
    data: Value,
}

impl Audit {
    /// A service's change (`env` empty for the service's own settings).
    pub fn service(what: &str, service: &str, env: &str, actor: Option<String>, mut data: Value) -> Audit {
        data["actor"] = json!(actor);
        Audit { kind: format!("audit.{what}"), project: None, service: service.to_string(), env: env.to_string(), data }
    }

    /// A project's own change.
    pub fn project(what: &str, project: &str, actor: Option<String>, mut data: Value) -> Audit {
        data["actor"] = json!(actor);
        data["project"] = json!(project);
        Audit { kind: format!("audit.{what}"), project: Some(project.to_string()), service: String::new(), env: String::new(), data }
    }

    /// One kept in `audit_pending` ([`crate::store::Store::publish_stale_audits`]), as it was kept.
    pub(crate) fn kept(kind: String, project: Option<String>, service: String, env: String, data: Value) -> Audit {
        Audit { kind, project, service, env, data }
    }

    /// `key` set in its data: what the change learns on its way (an id it makes, a host it reads).
    pub fn with(mut self, key: &str, value: impl serde::Serialize) -> Audit {
        self.data[key] = json!(value);
        self
    }

    /// Its row in `events`, inside the change's write.
    pub(crate) fn insert(&self, c: &code_sql::Conn<'_>, now: i64) -> code_sql::Result<()> {
        crate::store::insert_event_of(c, now, &self.kind, self.project.as_deref(), &self.service, &self.env, None, &self.data)
    }

    /// The service whose followers read it again once it's written (none for a project's own).
    pub(crate) fn service_id(&self) -> &str {
        &self.service
    }

    /// The drains' copy (a SIEM's; best effort as drains are): their key and line text.
    pub(crate) fn drain_copy(&self) -> (String, String) {
        let key = match &self.project {
            Some(p) => format!("audit-project:{p}"),
            None => format!("audit:{}/{}", self.service, self.env),
        };
        (key, json!({ "event": self.kind, "data": self.data }).to_string())
    }
}

/// The entries of a change on its way to the store: written with the change's first write, once
/// ([`crate::store::Store::audited`]).
#[derive(Debug)]
pub struct Pending {
    entries: Vec<Audit>,
    written: AtomicBool,
    /// A change of many writes whose entry says what it did only once it's done (an environment's
    /// settings before→after): its first write keeps the entry in `audit_pending` under this id,
    /// and [`crate::Apps::finish_audit`] moves it to `events` whole.
    deferred: Option<String>,
    /// What the change makes (`deployment`): only the store write that makes one takes the
    /// entries ([`crate::store::Store::made`]), its id in their data under this key. A change
    /// that makes none (an ignored hook) has none, whatever else it wrote.
    waits: Option<&'static str>,
    /// The id the write that took them made (set in that write; kept once it commits).
    made: std::sync::Mutex<Option<String>>,
}

impl Pending {
    /// None at all: nothing to write (a change that's part of another's, which has its own).
    pub fn new(entries: Vec<Audit>) -> Pending {
        let none = entries.is_empty();
        Pending { entries, written: AtomicBool::new(none), deferred: None, waits: None, made: Default::default() }
    }

    /// One entry of a change of many writes, finished once it's done.
    pub fn deferred(entry: Audit) -> Pending {
        Pending { entries: vec![entry], written: AtomicBool::new(false), deferred: Some(crate::model::new_id("aud")), waits: None, made: Default::default() }
    }

    /// One entry that commits with the write that makes a `what` (`deployment`), naming it.
    pub fn on_made(entry: Audit, what: &'static str) -> Pending {
        Pending { entries: vec![entry], written: AtomicBool::new(false), deferred: None, waits: Some(what), made: Default::default() }
    }

    pub fn waits(&self) -> Option<&'static str> {
        self.waits
    }

    /// The entries as they were written: with the id of what was made, for one that waited.
    pub fn written_entries(&self) -> Vec<Audit> {
        let made = self.made.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match (self.waits, made) {
            (Some(k), Some(id)) => self.entries.iter().map(|e| e.clone().with(k, &id)).collect(),
            _ => self.entries.clone(),
        }
    }

    pub(crate) fn set_made(&self, id: Option<String>) {
        *self.made.lock().unwrap_or_else(|e| e.into_inner()) = id;
    }

    pub(crate) fn made_id(&self) -> Option<String> {
        self.made.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Inside the write that made what they wait for: each entry, naming it.
    pub(crate) fn insert_made(&self, c: &code_sql::Conn<'_>, now: i64, id: &str) -> code_sql::Result<()> {
        let Some(k) = self.waits else { return Ok(()) };
        for e in &self.entries {
            e.clone().with(k, id).insert(c, now)?;
        }
        self.set_made(Some(id.to_string()));
        Ok(())
    }

    pub fn entries(&self) -> &[Audit] {
        &self.entries
    }

    pub fn deferred_id(&self) -> Option<&str> {
        self.deferred.as_deref()
    }

    /// Whether a write carried them (in the transaction that committed).
    pub fn written(&self) -> bool {
        self.written.load(Ordering::SeqCst)
    }

    pub(crate) fn set_written(&self) {
        self.written.store(true, Ordering::SeqCst);
    }

    /// Inside a write: each entry's row in `events`, or a deferred one's in `audit_pending`.
    pub(crate) fn insert(&self, c: &code_sql::Conn<'_>, now: i64) -> code_sql::Result<()> {
        for e in &self.entries {
            match &self.deferred {
                None => e.insert(c, now)?,
                Some(id) => {
                    c.execute(
                        "INSERT INTO audit_pending (id, at, kind, project, service, env, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
                        code_sql::params![id, now, e.kind, e.project, e.service, e.env, e.data.to_string()],
                    )?;
                }
            }
        }
        Ok(())
    }
}

/// A value longer than this (as JSON) keeps its key only: fifty sidecars aren't a diff to read.
const LONGEST: usize = 1024;

/// The keys a JSON patch sets (`run.min_instances`, `name`): an object one level down names its
/// own keys.
pub(crate) fn keys(patch: &Value) -> Vec<String> {
    match patch.as_object() {
        Some(o) => o
            .iter()
            .flat_map(|(k, v)| match v.as_object() {
                Some(inner) if !inner.is_empty() => inner.keys().map(|i| format!("{k}.{i}")).collect::<Vec<_>>(),
                _ => vec![k.clone()],
            })
            .collect(),
        None => Vec::new(),
    }
}

fn at<'a>(v: &'a Value, key: &str) -> &'a Value {
    key.split('.').fold(v, |v, k| v.get(k).unwrap_or(&Value::Null))
}

/// Whether the view shows `key` at all (a null is shown; a field left out isn't).
fn shows(v: &Value, key: &str) -> bool {
    let (parent, last) = key.rsplit_once('.').map_or((v, key), |(p, l)| (at(v, p), l));
    parent.get(last).is_some()
}

/// `{key, before, after}` for each key `patch` set whose value moved between `before` and
/// `after` (the resource as its GET answers, which shows no secret), `{key}` alone where `plain`
/// says no, where neither side shows the key, or where a value is long. A plain key whose value
/// didn't move isn't one.
pub(crate) fn changes(patch: &Value, before: &Value, after: &Value, plain: impl Fn(&str) -> bool) -> Vec<Value> {
    keys(patch)
        .into_iter()
        .filter_map(|key| {
            let top = key.split('.').next().unwrap_or(&key);
            if !plain(top) {
                return Some(json!({ "key": key }));
            }
            let (b, a) = (at(before, &key), at(after, &key));
            let shown = shows(before, &key) || shows(after, &key);
            if b == a && (shown || !b.is_null()) {
                return None;
            }
            let long = |v: &Value| v.to_string().len() > LONGEST;
            if !shown || long(b) || long(a) {
                return Some(json!({ "key": key }));
            }
            Some(json!({ "key": key, "before": b, "after": a }))
        })
        .collect()
}

/// An environment's settings shown before→after: the rest (its access, runtime config, data,
/// checks and heartbeats with their headers, snippets, response headers, who closed it) by name.
pub(crate) fn plain_env_key(key: &str) -> bool {
    matches!(
        key,
        "branch" | "ephemeral" | "wait_for_ci" | "run" | "follow_tag" | "redeploy_on_secrets" | "feedback" | "maintenance" | "paused" | "held" | "traces" | "vitals" | "report"
            | "preview_host" | "log_retention_days" | "keep_days" | "approvals" | "scheduled" | "hsts" | "csp_reports" | "allow_ips" | "rate_limit" | "firewall" | "redirects"
            | "routes" | "split" | "mirror" | "freeze" | "pause_schedule" | "egress" | "deploy_tags" | "hostname" | "variables_from"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keys_show_both_sides_and_others_only_their_name() {
        let before = json!({ "name": "web", "run": { "min_instances": 1, "cpu": 1 }, "hard_usd": null });
        let after = json!({ "name": "api", "run": { "min_instances": 2, "cpu": 1 }, "hard_usd": null });
        let patch = json!({ "name": "api", "run": { "min_instances": 2, "cpu": 1 }, "access": { "password": "hunter2" }, "hard_usd": null, "hidden": true });
        let out = changes(&patch, &before, &after, |k| k != "access");
        assert_eq!(out, vec![
            json!({ "key": "access.password" }),
            json!({ "key": "hidden" }),
            json!({ "key": "name", "before": "web", "after": "api" }),
            json!({ "key": "run.min_instances", "before": 1, "after": 2 }),
        ]);
        assert!(!out.iter().any(|c| c.to_string().contains("hunter2")));
    }
}

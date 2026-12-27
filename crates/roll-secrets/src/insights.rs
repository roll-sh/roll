//! Insights (docs/secrets.md, "Insights"): when each key of a folder was last changed and last
//! read, so unused and stale credentials stand out. Reads come from the audit log (every read of
//! values is in it), over the last 90 days, and from each key's row, where reads through an
//! import, a shared folder or a base land too (`Secrets::note_read`); nothing is decrypted.

use crate::access::{Action, Caller, Scope};
use crate::envs;
use crate::{Result, Secrets, from_json, names};
use code_sql::params;
use serde::Serialize;
use std::collections::HashMap;

/// How far back reads are looked for, and the most audit rows read for it.
const WINDOW_DAYS: i64 = 90;
const ROWS_MAX: i64 = 50_000;

#[derive(Debug, Serialize)]
pub struct KeyInsight {
    pub key: String,
    pub version: i64,
    pub updated_at: i64,
    pub updated_by: String,
    /// The last read of its value (reveal, export, resolve, sync) in the last 90 days, here or
    /// wherever it was read through (an import, a shared folder, an ephemeral environment's base).
    /// `last_read_by` is `project:<id>` for a reader in another project, and absent for a key
    /// another project shares here, read there.
    pub last_read_at: Option<i64>,
    pub last_read_by: Option<String>,
    pub reads_30d: i64,
    /// Unchanged for longer than the environment's `max_age_days`.
    pub stale: bool,
    /// When its value stops working outside roll, if someone said.
    pub expires_at: Option<i64>,
    /// It expires within `EXPIRING_DAYS`, or already has.
    pub expiring: bool,
    /// In a protected environment: the unprotected environments holding the very same value
    /// where more people and less vetted code can read it. Only for a caller who may reveal it in
    /// both ([`Caller::sees`]).
    pub exposed_in: Vec<String>,
    /// Why its value is easy to guess (a credential's): only for a caller who may reveal it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weak: Option<String>,
    /// Its value was found leaked (leak_alerts.rs), and nobody dismissed that: where, and whether
    /// roll can rotate it. Gone once the value changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leak: Option<crate::leak_alerts::Leak>,
}

/// How far ahead an expiry is flagged and announced.
pub(crate) const EXPIRING_DAYS: i64 = 14;

#[derive(Debug, Serialize)]
pub struct Insights {
    pub path: String,
    pub max_age_days: Option<i64>,
    pub keys: Vec<KeyInsight>,
    /// Since when reads are known (rows older than the window, or than the audit's retention,
    /// aren't counted).
    pub reads_since: i64,
}

impl Secrets {
    pub fn insights(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Insights> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path))?;
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let since = now - WINDOW_DAYS * 86_400_000;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let max_age_days = env.max_age_days;
        // The same value (fingerprints are per project) set in an unprotected environment: only
        // plain values (no link, no reference), and never the empty one.
        let mut exposed: HashMap<String, Vec<String>> = HashMap::new();
        if env.protected {
            let rows: Vec<(String, String, String, String)> = self.db.read(|c| {
                c.query(
                    "SELECT o.key, e.slug, s.path, s.tags FROM secrets o
                     JOIN secrets s ON s.project_id = o.project_id AND s.fp = o.fp AND s.env_id <> o.env_id
                     JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
                     WHERE o.env_id = ? AND o.path = ? AND o.owner = '' AND o.link IS NULL AND COALESCE(o.refs, '[]') = '[]' AND o.fp <> ?
                       AND s.owner = '' AND s.link IS NULL AND COALESCE(s.refs, '[]') = '[]' AND e.protected = 0
                     ORDER BY e.position, e.slug",
                    params![env.id, path, dek.fingerprint("")],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })?;
            for (key, other, at, tags) in rows {
                let list = exposed.entry(key).or_default();
                if !list.contains(&other) && caller.sees(project, &other, &at, &from_json::<Vec<String>>(&tags)) {
                    list.push(other);
                }
            }
        }
        let entries = self.view(project, slug, &path, caller, false, Action::Read)?;
        // Open leaks in this folder nobody dismissed (a dismissal holds for the value that leaked).
        let open: Vec<crate::leak_alerts::Open> = self.db.read(|c| {
            let dismissed = crate::dismissals::of(c, project)?;
            let leaked = crate::health::Issue::Leaked.as_str();
            Ok::<_, crate::Error>(
                crate::leak_alerts::open(c, project)?
                    .into_iter()
                    .filter(|a| a.env_id == env.id && a.path == path)
                    .filter(|a| dismissed.get(&(leaked.clone(), slug.to_string(), a.path.clone(), a.key.clone())).is_none_or(|(mark, _)| *mark != a.mark))
                    .collect(),
            )
        })?;
        let mut leaks: HashMap<String, crate::leak_alerts::Leak> = HashMap::new();
        for mut a in open {
            a.leak.rotatable &= !self.went_elsewhere(project, &a.mark)?;
            leaks.insert(a.key, a.leak);
        }
        // Newest first: the first row naming a key is its last read.
        let rows: Vec<(i64, String, String)> = self.db.read(|c| {
            c.query(
                "SELECT at, actor, keys FROM audit WHERE project_id = ? AND env = ? AND path = ? AND at >= ?
                 AND action IN ('secrets.reveal', 'secrets.export', 'secrets.resolve', 'secrets.revalidate', 'secrets.totp', 'sync.push') ORDER BY id DESC LIMIT ?",
                params![project, slug, path, since, ROWS_MAX],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })?;
        // What its row says (reads through an import, a shared folder or a base): the newer wins.
        let ids: Vec<&str> = entries.iter().map(|e| e.row.id.as_str()).collect();
        let mut noted: HashMap<String, (i64, Option<String>)> = HashMap::new();
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let args: Vec<code_sql::ValueRef<'_>> = chunk.iter().map(|id| code_sql::ValueRef::Text(id)).chain([code_sql::ValueRef::Int(since)]).collect();
            let rows: Vec<(String, i64, Option<String>)> = self.db.read(|c| c.query(&format!("SELECT id, last_read_at, last_read_by FROM secrets WHERE id IN ({marks}) AND last_read_at >= ?"), &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
            noted.extend(rows.into_iter().map(|(id, at, by)| (id, (at, by))));
        }
        let mut last: HashMap<String, (i64, String)> = HashMap::new();
        let mut month: HashMap<String, i64> = HashMap::new();
        for (at, actor, keys) in rows {
            for k in from_json::<Vec<String>>(&keys) {
                if at >= now - 30 * 86_400_000 {
                    *month.entry(k.clone()).or_default() += 1;
                }
                last.entry(k).or_insert_with(|| (at, actor.clone()));
            }
        }
        let keys = entries
            .into_iter()
            .map(|e| {
                let here = last.get(&e.row.key).map(|(at, by)| (*at, Some(by.clone())));
                // Who in another project read its own key isn't this one's to know.
                let there = noted.get(&e.row.id).map(|(at, by)| (*at, by.clone().filter(|_| e.row.project_id == project)));
                let read = match (here, there) {
                    (Some(h), Some(t)) => Some(if t.0 > h.0 { t } else { h }),
                    (h, t) => h.or(t),
                };
                let own = e.source == crate::read::Source::Own;
                // Configuration (`names::PLAIN`) is never exposed or weak.
                let config = names::plain(&e.row.tags);
                KeyInsight {
                    stale: max_age_days.is_some_and(|d| now - e.row.updated_at > d * 86_400_000),
                    expires_at: e.row.expires_at,
                    expiring: e.row.expires_at.is_some_and(|t| t < now + EXPIRING_DAYS * 86_400_000),
                    weak: e.row.weak.clone().filter(|_| !config && caller.allows(Action::Reveal, &Scope::at(project, &e.env, &e.row.path))),
                    exposed_in: if own && !config && caller.sees(project, &e.env, &e.row.path, &e.row.tags) { exposed.get(&e.row.key).cloned().unwrap_or_default() } else { vec![] },
                    leak: if own && e.row.owner.is_empty() { leaks.get(&e.row.key).cloned() } else { None },
                    last_read_at: read.as_ref().map(|r| r.0),
                    last_read_by: read.and_then(|r| r.1),
                    reads_30d: month.get(&e.row.key).copied().unwrap_or(0),
                    key: e.row.key,
                    version: e.row.version,
                    updated_at: e.row.updated_at,
                    updated_by: e.row.updated_by,
                }
            })
            .collect();
        Ok(Insights { path, max_age_days, keys, reads_since: since })
    }
}

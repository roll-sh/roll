//! Notification accounts' secure settings: what Elasticsearch and OpenSearch keep in each node's
//! keystore (`elasticsearch-keystore add`, then `POST _nodes/reload_secure_settings`) and never
//! in the cluster state. A roll node has no keystore a tenant can reach, so a cluster takes them
//! through `PUT _cluster/settings` (persistent only) instead, under the same names:
//! - Watcher: `xpack.notification.slack.account.<name>.secure_url`,
//!   `xpack.notification.pagerduty.account.<name>.secure_service_api_key` and
//!   `xpack.notification.email.account.<name>.smtp.secure_password`;
//! - Notifications (OpenSearch): `opensearch.notifications.core.email.<account>.username` and
//!   `.password`, for the `smtp_account` channel named `<account>`.
//!
//! They aren't kept with the other settings: each is sealed ([`crate::seal`], bound to the
//! cluster and to its own name, so it opens nowhere else and in no other slot) in the family
//! [`FAMILY`], which no API lists. `GET _cluster/settings` and the update's answer print them as
//! [`REDACTED`]; giving that back keeps the stored value, `null` removes it. A branch's copy holds
//! the parent's as [`crate::seal::INHERITED`] ([`crate::seal::seal_leftovers`]): an action using
//! one fails until it's set on the branch. `_nodes/reload_secure_settings` lists their names, as
//! Elasticsearch lists its keystore's.

use crate::cluster::{Cluster, Dialect};
use crate::error::{EsError, EsResult};
use crate::json::Value;
use crate::meta::settings::{SettingValue, Settings};

/// Where the sealed values live (by setting name).
pub const FAMILY: &str = "notification.secure";
/// What a value is sealed as, bound to the cluster and the setting ([`kind`]).
pub(crate) const KIND: &str = "notification secure setting";
pub const REDACTED: &str = crate::xpack::watcher::http::REDACTED;

/// `key`'s seal kind in `cluster`: a value opens only under the name it was set for.
pub(crate) fn kind(cluster: &Cluster, key: &str) -> String {
    format!("{}:{key}", crate::seal::bind(cluster, KIND))
}

/// `key` is `xpack.notification.<ty>.account.<name>.<suffix>` for one account name.
fn account_setting(key: &str, ty: &str, suffix: &str) -> bool {
    key.strip_prefix("xpack.notification.")
        .and_then(|r| r.strip_prefix(ty))
        .and_then(|r| r.strip_prefix(".account."))
        .and_then(|r| r.strip_suffix(suffix))
        .and_then(|r| r.strip_suffix('.'))
        .is_some_and(|name| !name.is_empty() && !name.contains('.'))
}

/// Whether `key` is a secure setting of a notification account in dialect `d`.
pub fn is_secure(d: Dialect, key: &str) -> bool {
    match d {
        Dialect::Elasticsearch => account_setting(key, "slack", "secure_url") || account_setting(key, "pagerduty", "secure_service_api_key") || account_setting(key, "email", "smtp.secure_password"),
        Dialect::OpenSearch => key
            .strip_prefix(OS_EMAIL)
            .and_then(|r| r.rsplit_once('.'))
            .is_some_and(|(name, s)| !name.is_empty() && matches!(s, "username" | "password")),
    }
}

/// OpenSearch's SMTP credentials: `<prefix><account>.username` and `.password`.
pub const OS_EMAIL: &str = "opensearch.notifications.core.email.";

/// A change to the secure settings: set (the value in the clear, sealed before it's stored), kept
/// (given back [`REDACTED`]) or removed. Wildcard resets (`"xpack.notification.*": null`) remove
/// those they match.
pub enum Change {
    Set(String, crate::secret_refs::Revealed),
    /// What [`seal_changes`] made of a [`Change::Set`].
    Sealed(String, String),
    Keep(String),
    Remove(String),
    RemoveMatching(String),
}

/// Takes the secure settings out of an update's `persistent` and `transient` settings (the rest
/// is validated and stored as usual). Refused: one in `transient` (a keystore value outlives a
/// restart), and one that isn't a string.
pub fn take(d: Dialect, persistent: &mut Settings, transient: &mut Settings) -> EsResult<Vec<Change>> {
    if let Some((k, _)) = transient.iter().find(|(k, _)| is_secure(d, k)) {
        return Err(EsError::illegal_argument(format!("transient setting [{k}] is a secure setting: give it in [persistent]")));
    }
    let keys: Vec<String> = persistent.iter().map(|(k, _)| k.clone()).filter(|k| is_secure(d, k)).collect();
    let mut out = Vec::new();
    for k in keys {
        match persistent.remove(&k) {
            Some(SettingValue::Str(v)) if v == REDACTED => out.push(Change::Keep(k)),
            Some(SettingValue::Str(v)) if v.is_empty() => return Err(EsError::illegal_argument(format!("secure setting [{k}] can't be empty"))),
            Some(SettingValue::Str(v)) => out.push(Change::Set(k, crate::secret_refs::Revealed::new(v))),
            Some(SettingValue::Null) => out.push(Change::Remove(k)),
            Some(SettingValue::List(_)) | None => return Err(EsError::illegal_argument(format!("secure setting [{k}] takes a string"))),
        }
    }
    // A persistent reset reaches them; a transient one doesn't (they're never transient).
    for (k, v) in persistent.iter() {
        if k.contains('*') && matches!(v, SettingValue::Null) {
            out.push(Change::RemoveMatching(k.clone()));
        }
    }
    Ok(out)
}

/// Seals what an update sets, outside the state update ([`Change::Set`] becomes [`Change::Sealed`]).
pub fn seal_changes(cluster: &Cluster, changes: Vec<Change>) -> EsResult<Vec<Change>> {
    let mut out = Vec::new();
    for c in changes {
        out.push(match c {
            Change::Set(k, v) => {
                let sealed = crate::seal::seal_given(cluster, &kind(cluster, &k), v.expose())?;
                Change::Sealed(k, sealed)
            }
            other => other,
        });
    }
    Ok(out)
}

/// Applies sealed changes ([`seal_changes`]) inside a state update.
pub fn apply(st: &mut crate::meta::ClusterState, changes: &[Change], now: i64) -> EsResult<()> {
    for c in changes {
        match c {
            Change::Sealed(k, sealed) => {
                crate::xpack::store::put(st, FAMILY, k, Value::from(sealed.clone()), now)?;
            }
            Change::Set(k, _) => return Err(EsError::illegal_state(format!("secure setting [{k}] wasn't sealed"))),
            Change::Keep(k) => {
                if st.metadata.xpack.get(FAMILY, k).is_none() {
                    return Err(EsError::illegal_argument(format!("found a redacted value in secure setting [{k}], which isn't set: give the value")));
                }
            }
            Change::Remove(k) => {
                crate::xpack::store::remove(st, FAMILY, k);
            }
            Change::RemoveMatching(pattern) => {
                let gone: Vec<String> = st.metadata.xpack.iter(FAMILY).map(|(k, _)| k.clone()).filter(|k| crate::xcontent::filter::glob_match(pattern, k)).collect();
                for k in gone {
                    crate::xpack::store::remove(st, FAMILY, &k);
                }
            }
        }
    }
    Ok(())
}

/// The names of the secure settings set.
pub fn names(st: &crate::meta::ClusterState) -> Vec<String> {
    st.metadata.xpack.iter(FAMILY).map(|(k, _)| k.clone()).collect()
}

/// Whether `key` is set.
pub fn is_set(st: &crate::meta::ClusterState, key: &str) -> bool {
    st.metadata.xpack.get(FAMILY, key).is_some()
}

/// `settings` with each secure setting set added as [`REDACTED`] (what answers print).
pub fn shown(st: &crate::meta::ClusterState, settings: &Settings) -> Settings {
    let mut s = settings.clone();
    for k in names(st) {
        s.insert(k, SettingValue::Str(REDACTED.into()));
    }
    s
}

/// `key`'s value in the clear, to send with; `None` when it isn't set. A value this cluster can't
/// open (a branch's copy of its parent's, another key's) is an error naming the setting, never
/// the value.
pub fn open(cluster: &Cluster, key: &str) -> EsResult<Option<crate::secret_refs::Revealed>> {
    let Some(stored) = cluster.state().metadata.xpack.get(FAMILY, key).and_then(Value::as_str).map(str::to_string) else { return Ok(None) };
    match crate::seal::open(cluster, &kind(cluster, key), &stored) {
        Ok(v) => Ok(Some(crate::secret_refs::Revealed::new(v))),
        Err(_) if stored == crate::seal::INHERITED || crate::branch::is_branch(cluster, &cluster.state()) => {
            Err(EsError::illegal_argument(format!("this branch doesn't have the parent's secure setting [{key}]; set it on the branch")))
        }
        Err(_) => Err(EsError::illegal_state(format!("secure setting [{key}] can't be opened here (sealed for another cluster, or under another key); set it again"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_names() {
        let es = Dialect::Elasticsearch;
        assert!(is_secure(es, "xpack.notification.slack.account.ops.secure_url"));
        assert!(is_secure(es, "xpack.notification.pagerduty.account.pd.secure_service_api_key"));
        assert!(is_secure(es, "xpack.notification.email.account.m.smtp.secure_password"));
        assert!(!is_secure(es, "xpack.notification.email.account.m.smtp.host"));
        assert!(!is_secure(es, "xpack.notification.slack.account..secure_url"));
        assert!(!is_secure(es, "xpack.notification.slack.account.a.b.secure_url"));
        assert!(is_secure(Dialect::OpenSearch, "opensearch.notifications.core.email.mailer.password"));
        assert!(!is_secure(Dialect::OpenSearch, "opensearch.notifications.core.email.mailer.host"));
    }
}

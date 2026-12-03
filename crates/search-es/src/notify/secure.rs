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
//!
//! **SMTP credentials follow their server, not their name.** Upstream, a keystore value is set on
//! the node by whoever runs it; here the person who sets one and the person who edits the account
//! it's named for can differ (an OpenSearch `smtp_account` is a notification config, which
//! `notifications_full_access` writes). So an SMTP password (and OpenSearch's username) is sealed
//! bound to the `host:port` its account names when it's set ([`target_for`]), and opens only for
//! that server ([`open`]): an account pointed elsewhere fails until the credentials are set again.
//!
//! A roll secrets reference (`roll://…`) isn't taken here yet: one is refused, never kept as text.

use crate::cluster::{Cluster, Dialect};
use crate::error::{EsError, EsResult};
use crate::json::Value;
use crate::meta::settings::{SettingValue, Settings};

/// Where the sealed values live (by setting name).
pub const FAMILY: &str = "notification.secure";
/// What a value is sealed as, bound to the cluster and the setting ([`kind`]).
pub(crate) const KIND: &str = "notification secure setting";
pub const REDACTED: &str = crate::xpack::watcher::http::REDACTED;

/// `key`'s seal kind in `cluster`: a value opens only under the name it was set for, and an
/// SMTP credential only for the server it was set for (`target`, `host:port`).
pub(crate) fn kind(cluster: &Cluster, key: &str, target: Option<&str>) -> String {
    match target {
        Some(t) => format!("{}:{key}@{t}", crate::seal::bind(cluster, KIND)),
        None => format!("{}:{key}", crate::seal::bind(cluster, KIND)),
    }
}

/// `host:port` as a credential is bound to it: the host in lower case, without a trailing dot.
pub fn target(host: &str, port: u16) -> String {
    format!("{}:{port}", host.trim().trim_end_matches('.').to_ascii_lowercase())
}

/// Whether `key` is an SMTP credential, bound to its server ([`target_for`]).
pub fn server_bound(key: &str) -> bool {
    key.starts_with(OS_EMAIL) || (key.starts_with("xpack.notification.email.account.") && key.ends_with(".smtp.secure_password"))
}

/// The server an SMTP credential `key` is for now: Watcher's account's `smtp.host` and port (as
/// [`email_port`] picks it; `setting` reads the account's settings as they will be), or the
/// OpenSearch `smtp_account` named in it. `None` for a key that isn't [`server_bound`]. An account
/// without a host, or a name no single `smtp_account` has, is an error: the credential would be
/// bound to nothing.
pub fn target_for(st: &crate::meta::ClusterState, key: &str, setting: &dyn Fn(&str) -> Option<String>) -> EsResult<Option<String>> {
    if !server_bound(key) {
        return Ok(None);
    }
    if let Some(name) = key.strip_prefix(OS_EMAIL).and_then(|r| r.rsplit_once('.')).map(|(n, _)| n) {
        return match os_account(st, name) {
            Ok(Some((host, port))) => Ok(Some(target(&host, port))),
            Ok(None) => Err(EsError::illegal_argument(format!("no smtp_account is named [{name}]: create it first, since [{key}] is bound to its host and port"))),
            Err(e) => Err(EsError::illegal_argument(e)),
        };
    }
    let prefix = key.strip_suffix("smtp.secure_password").unwrap_or_default();
    let host = setting(&format!("{prefix}smtp.host")).filter(|h| !h.is_empty()).ok_or_else(|| {
        EsError::illegal_argument(format!("set [{prefix}smtp.host] before or with [{key}]: the password is bound to the server it's for"))
    })?;
    Ok(Some(target(&host, email_port(setting(&format!("{prefix}smtp.port")).as_deref(), setting(&format!("{prefix}smtp.ssl.enable")).as_deref())?)))
}

/// An email account's port: `smtp.port`, else 465 with `smtp.ssl.enable`, else 587.
pub fn email_port(port: Option<&str>, ssl: Option<&str>) -> EsResult<u16> {
    match port {
        Some(p) => p.trim().parse::<u16>().map_err(|_| EsError::illegal_argument(format!("[smtp.port] [{p}] isn't a port"))),
        None if ssl == Some("true") => Ok(465),
        None => Ok(587),
    }
}

/// The host and port of the OpenSearch `smtp_account` named `name`; an error when more than one
/// has it (their credentials are keyed by that name).
pub fn os_account(st: &crate::meta::ClusterState, name: &str) -> Result<Option<(String, u16)>, String> {
    let mut found = st.metadata.xpack.iter(crate::opensearch::notifications::CONFIGS).filter_map(|(_, r)| r.get("config")).filter(|c| {
        c.get("config_type").and_then(Value::as_str) == Some("smtp_account") && c.get("name").and_then(Value::as_str) == Some(name)
    });
    let Some(c) = found.next() else { return Ok(None) };
    if found.next().is_some() {
        return Err(format!("more than one smtp_account is named [{name}]"));
    }
    let host = c.pointer(&["smtp_account", "host"]).map(Value::to_es_string).unwrap_or_default();
    let port = c.pointer(&["smtp_account", "port"]).and_then(Value::as_i64).and_then(|p| u16::try_from(p).ok()).unwrap_or(587);
    Ok(Some((host, port)))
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
            Some(SettingValue::Str(v)) if looks_like_reference(&v) => {
                return Err(EsError::illegal_argument(format!("secure setting [{k}] holds a roll secrets reference, which isn't taken here yet: give the value")));
            }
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

/// Whether a value is written as a roll secrets reference, or nearly (another case, spaces
/// around it): never taken as the value itself. The node's resolver, when it has one, says
/// (roll secrets' own parser); without one, anything starting `roll://` in any case counts.
fn looks_like_reference(v: &str) -> bool {
    v.trim_start().get(..7).is_some_and(|p| p.eq_ignore_ascii_case("roll://"))
}

/// Seals what an update sets, outside the state update ([`Change::Set`] becomes [`Change::Sealed`]),
/// an SMTP credential bound to the server its account names (`target_of`, [`target_for`]). A value
/// the node's resolver reads as a reference, or a near miss of one, is refused.
pub fn seal_changes(cluster: &Cluster, changes: Vec<Change>, target_of: &dyn Fn(&str) -> EsResult<Option<String>>) -> EsResult<Vec<Change>> {
    let mut out = Vec::new();
    for c in changes {
        out.push(match c {
            Change::Set(k, v) => {
                match crate::secret_refs::classify(cluster, v.expose()) {
                    crate::secret_refs::Setting::Value => {}
                    crate::secret_refs::Setting::Reference => {
                        return Err(EsError::illegal_argument(format!("secure setting [{k}] holds a roll secrets reference, which isn't taken here yet: give the value")));
                    }
                    crate::secret_refs::Setting::Malformed(why) => return Err(EsError::illegal_argument(format!("secure setting [{k}]: {why}"))),
                }
                let target = target_of(&k)?;
                let sealed = crate::seal::seal_given(cluster, &kind(cluster, &k, target.as_deref()), v.expose())?;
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

/// `key`'s value in the clear, to send with; `None` when it isn't set. An SMTP credential opens
/// only for the server it was set for (`target`, [`target`]): sent anywhere else it's an error.
/// A value this cluster can't open (a branch's copy of its parent's, another key's) is an error
/// naming the setting, never the value.
pub fn open(cluster: &Cluster, key: &str, target: Option<&str>) -> EsResult<Option<crate::secret_refs::Revealed>> {
    let Some(stored) = cluster.state().metadata.xpack.get(FAMILY, key).and_then(Value::as_str).map(str::to_string) else { return Ok(None) };
    match crate::seal::open(cluster, &kind(cluster, key, target), &stored) {
        Ok(v) => Ok(Some(crate::secret_refs::Revealed::new(v))),
        Err(_) if stored == crate::seal::INHERITED || crate::branch::is_branch(cluster, &cluster.state()) => {
            Err(EsError::illegal_argument(format!("this branch doesn't have the parent's secure setting [{key}]; set it on the branch")))
        }
        Err(_) if target.is_some() => Err(EsError::illegal_argument(format!(
            "secure setting [{key}] was set for another server than [{}], where the account sends now: set it again for this one",
            target.unwrap_or_default()
        ))),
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
        assert!(looks_like_reference(" ROLL://p/e/K") && !looks_like_reference("hunter2"));
    }
}

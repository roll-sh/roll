//! Notifications to places a cluster's tenant chose: Watcher's `slack`, `pagerduty` and `email`
//! actions ([`crate::xpack::watcher::notify`]) and the Notifications plugin's `email` channels
//! ([`crate::opensearch::notifications`]), beside the webhooks both already send.
//!
//! What they share:
//! - **Accounts' secrets** are secure settings ([`secure`]): sealed, never answered.
//! - **Where they go** is the tenant's choice, so every connection goes through the node's egress
//!   rules (`roll_net::literal_private_host` and the resolved addresses, no redirects, no proxy,
//!   bounded reads; [`crate::xpack::watcher::http::send_with`] for HTTP, [`smtp`] for mail).
//! - **Mail** goes only through the tenant's own SMTP server, over TLS, signed in ([`smtp`]);
//!   roll's own mail is never used for it.
//! - **Rate limits** per cluster and kind ([`Limits`]), and a bound on what one message may weigh
//!   once rendered ([`MAX_SLACK_BYTES`], [`MAX_PAGERDUTY_BYTES`], [`MAX_EMAIL_BYTES`],
//!   [`MAX_RECIPIENTS`]).

pub mod html;
pub mod mail;
pub mod secure;
pub mod smtp;
#[cfg(test)]
pub(crate) mod testing;

use crate::error::{EsError, EsResult};
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// The most one Slack message may weigh as sent (its JSON).
pub const MAX_SLACK_BYTES: usize = 64 * 1024;
/// The most one PagerDuty event may weigh as sent (the Events API's own limit is 512 kB).
pub const MAX_PAGERDUTY_BYTES: usize = 512 * 1024;
/// The most one email may weigh as sent (headers, bodies, attachments, encoded).
pub const MAX_EMAIL_BYTES: usize = 2 * 1024 * 1024;
/// The most recipients one message names (an email's `to`, `cc` and `bcc`; a Slack message's
/// `to`; an email channel's recipients and groups).
pub const MAX_RECIPIENTS: usize = 50;
/// The most one Slack action may take to deliver, every recipient together: a slow server never
/// holds a watch's run longer.
pub const SLACK_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);
/// The most one email delivery may take (a Watcher action, or an `email` channel's message to
/// all its recipients).
pub const EMAIL_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);
/// The most one SMTP session may take (an account's `smtp.timeout` is held under it).
pub const SMTP_SESSION_MAX: std::time::Duration = std::time::Duration::from_secs(30);
/// PagerDuty's Events API v2.
pub const PAGERDUTY_EVENTS: &str = "https://events.pagerduty.com/v2/enqueue";
/// Node setting: where PagerDuty events go instead of [`PAGERDUTY_EVENTS`] (tests only; still
/// through the egress rules).
pub const PAGERDUTY_URL_SETTING: &str = "roll.notifications.pagerduty_events_url";

/// What a cluster sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Slack,
    PagerDuty,
    Email,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Slack => "slack",
            Kind::PagerDuty => "pagerduty",
            Kind::Email => "email",
        }
    }

    /// `(burst, per minute)`: Slack's own webhooks take about one message a second, PagerDuty's
    /// Events API 120 a minute per key; mail is held lower (it leaves from roll's addresses).
    fn rate(self) -> (f64, f64) {
        match self {
            Kind::Slack => (30.0, 60.0),
            Kind::PagerDuty => (60.0, 120.0),
            Kind::Email => (20.0, 10.0),
        }
    }
}

/// A cluster's send budgets, one token bucket per [`Kind`], kept in memory on the node running its
/// watches and monitors (the cluster's owner on a fleet).
#[derive(Default)]
pub struct Limits(parking_lot::Mutex<HashMap<Kind, (f64, Instant)>>);

impl Limits {
    /// Takes one message of `kind` from the budget; past it, a 429 saying the limit.
    pub fn take(&self, kind: Kind) -> EsResult<()> {
        let (burst, per_min) = kind.rate();
        let now = Instant::now();
        let mut m = self.0.lock();
        let (tokens, at) = m.entry(kind).or_insert((burst, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * per_min / 60.0).min(burst);
        *at = now;
        if *tokens < 1.0 {
            return Err(EsError::new(
                429,
                "es_rejected_execution_exception",
                format!("this cluster sent {} {} messages in a burst and may send {} a minute after it: this one isn't sent", burst as u32, kind.name(), per_min as u32),
            ));
        }
        *tokens -= 1.0;
        Ok(())
    }
}

/// A notification setting as it applies: the cluster's (transient over persistent), else the
/// node's (an operator's `elasticsearch.yml`, as the YAML suites configure their accounts).
pub fn setting(cluster: &crate::Cluster, st: &crate::meta::ClusterState, key: &str) -> Option<String> {
    st.metadata.cluster_setting(key).or_else(|| cluster.config.node_setting(key)).map(str::to_string)
}

/// A list setting as it applies ([`setting`]).
pub fn list_setting(cluster: &crate::Cluster, st: &crate::meta::ClusterState, key: &str) -> Option<Vec<String>> {
    st.metadata.transient.get_list(key).or_else(|| st.metadata.persistent.get_list(key)).or_else(|| cluster.config.node_setting(key).map(|v| v.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()))
}

/// The names of the accounts of type `ty` (`xpack.notification.<ty>.account.<name>.*`) the
/// cluster's settings, its secure settings and the node's settings mention.
pub fn account_names(cluster: &crate::Cluster, st: &crate::meta::ClusterState, ty: &str) -> BTreeSet<String> {
    let prefix = format!("xpack.notification.{ty}.account.");
    let settings = st.metadata.persistent.iter().chain(st.metadata.transient.iter()).map(|(k, _)| k.clone());
    settings
        .chain(secure::names(st))
        .chain(cluster.config.node_settings.iter().map(|(k, _)| k.clone()))
        // `domain_allowlist` and `recipient_allowlist` sit under `account.` but name no account.
        .filter_map(|k| k.strip_prefix(&prefix).and_then(|r| r.split_once('.')).map(|(n, _)| n.to_string()))
        .filter(|n| !n.is_empty())
        .collect()
}

/// An account's setting `xpack.notification.<ty>.account.<name>.<key>` ([`setting`]).
pub fn account_setting(cluster: &crate::Cluster, st: &crate::meta::ClusterState, ty: &str, name: &str, key: &str) -> Option<String> {
    setting(cluster, st, &format!("xpack.notification.{ty}.account.{name}.{key}"))
}

/// Whether `v` as JSON would take more than `limit` bytes, estimated without writing it (strings
/// and keys by their length, a little for punctuation and scalars) and stopping as soon as it
/// knows: a large payload is refused before it's copied.
pub fn json_exceeds(v: &crate::json::Value, limit: usize) -> bool {
    use crate::json::Value;
    let mut size = 0usize;
    let mut stack = vec![v];
    while let Some(v) = stack.pop() {
        size += match v {
            Value::Str(s) => s.len() + 2,
            Value::Arr(a) => {
                stack.extend(a.iter());
                2 + a.len()
            }
            Value::Obj(m) => {
                for (k, x) in m {
                    size += k.len() + 3;
                    stack.push(x);
                }
                2 + m.len()
            }
            _ => 5,
        };
        if size > limit {
            return true;
        }
    }
    false
}

/// The bytes `s` takes, refused past `max` (`what` names it).
pub fn bounded(what: &str, s: &str, max: usize) -> EsResult<()> {
    if s.len() > max {
        return Err(EsError::illegal_argument(format!("the rendered {what} is {} bytes, over the {max} one message may weigh: it isn't sent", s.len())));
    }
    Ok(())
}

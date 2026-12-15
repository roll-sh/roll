//! Unusual behaviour (docs/permissions.md, "Unusual behaviour"): a token or agent's grant doing
//! something it hasn't done in its last 30 days, or doing it far more often than it does, as
//! Zenity watches an agent's execution paths and Entra's Conditional Access weighs an agent's risk.
//!
//! Each grant's month is what its requests that ran made of it: per UTC day, product, action and
//! upstream tool, a count ([`crate::store`]'s `grant_usage`, kept by the audit writer from the rows
//! the gate writes anyway, never on a request's own path). A request is unusual when it's the
//! grant's first use in 30 days of a product, of an action on a product, or of an upstream MCP
//! server's tool, or when today's count of an action reaches [`SPIKE_TIMES`] its median day and at
//! least [`SPIKE_MIN`]. The first [`GRACE_DAYS`] of a grant (or of roll counting) learn: nothing is
//! unusual then.
//!
//! Always: one `unusual` alert on `access.alert` per grant, kind and day. With the policy's
//! `unusual: "ask"`, the request asks a person as the flow guard's do; approving it lets that
//! through for the rest of the day, and the run it approved joins the month. It never widens
//! anything and never refuses on its own.

use roll_auth::scope::Action;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub const DAY_MS: i64 = 86_400_000;
/// How far back a grant's own pattern reaches.
pub const WINDOW_DAYS: i64 = 30;
/// A grant's learning window: nothing it does is unusual for its first week. Also from when roll
/// started counting, so an upgrade doesn't find every grant's every request new.
pub const GRACE_DAYS: i64 = 7;
/// A spike: today's count of an action reaches this many times the grant's median day of it...
pub const SPIKE_TIMES: u64 = 10;
/// ...and at least this many.
pub const SPIKE_MIN: u64 = 100;
/// The audit row's decision of a request this asked about.
pub const ASKED: &str = "ask (unusual)";
/// The alert's kind on `access.alert`.
pub const ALERT: &str = "unusual";
/// The route of an upstream MCP server's tool's call. Its resource is `<upstream>/<tool>`, and
/// `:<value>` after it for a tool with a resource argument.
pub const UPSTREAM_CALL: &str = "/v1/mcp/upstreams/{id}/tools/{tool}/call";
/// How long a node keeps a grant's month before reading it again. A finding is always read again
/// before it asks anyone, so this only delays noticing what other nodes saw.
const FRESH_MS: i64 = 60_000;
/// Grants' months kept per node at most.
const KEPT: usize = 10_000;
/// What a person's yes is kept under among the guard's passes (`flow_passes`): a flow guard's
/// target starts with a tool's name, which never starts with `!`.
const PASS: &str = "!unusual ";

/// The policy's `unusual`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unusual {
    /// An alert, and the request goes on (the default).
    #[default]
    Alert,
    /// An alert, and the request asks a person first.
    Ask,
}

impl Unusual {
    pub fn is_alert(&self) -> bool {
        *self == Unusual::Alert
    }
}

/// What made a request unusual.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    /// The grant's first use of the product in 30 days.
    Product,
    /// Its first use of the action on the product.
    Action,
    /// Its first call of the upstream tool.
    Tool,
    /// Today's count of the action against its median day.
    Spike,
}

impl What {
    pub fn as_str(self) -> &'static str {
        match self {
            What::Product => "product",
            What::Action => "action",
            What::Tool => "tool",
            What::Spike => "spike",
        }
    }
}

/// One reason a request is unusual. Names a product, an action and a tool, and counts: never a
/// resource (a tool's resource carries an argument's value) nor anything from a body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub unusual: What,
    pub product: String,
    pub action: Action,
    /// The upstream tool (`<upstream>/<tool>`), for a tool's call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// A spike: today's count with this request, the median day of the window, and where a spike
    /// starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub today: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u64>,
}

impl Finding {
    /// What a person's yes to it is kept under for the day.
    pub fn pass(&self) -> String {
        match (self.unusual, &self.tool) {
            (What::Product, _) => format!("{PASS}product {}", self.product),
            (What::Tool, Some(t)) => format!("{PASS}tool {t}"),
            (w, _) => format!("{PASS}{} {} {}", w.as_str(), self.product, self.action),
        }
    }

    pub fn words(&self) -> String {
        match self.unusual {
            What::Product => format!("its first use of {} in {WINDOW_DAYS} days", self.product),
            What::Action => format!("its first {} on {} in {WINDOW_DAYS} days", self.action, self.product),
            What::Tool => format!("its first call of {} in {WINDOW_DAYS} days", self.tool.as_deref().unwrap_or_default()),
            What::Spike => format!(
                "{} {} {} today, against a median of {} a day over {WINDOW_DAYS} days (a spike from {})",
                self.today.unwrap_or_default(),
                self.action,
                self.product,
                self.median.unwrap_or_default(),
                self.threshold.unwrap_or_default()
            ),
        }
    }
}

/// Why it asks, in words: every finding.
pub fn why(found: &[Finding]) -> String {
    format!("unusual for this token: {}", found.iter().map(Finding::words).collect::<Vec<_>>().join("; "))
}

/// An upstream tool's call's tool (`<upstream>/<tool>`, its argument's value cut off); none for
/// anything else.
pub fn tool_of(route: &str, resource: Option<&str>) -> Option<String> {
    (route == UPSTREAM_CALL).then_some(())?;
    let r = resource?;
    let tool = r.split(roll_auth::scope::VALUE_SEPARATOR).next().unwrap_or(r);
    tool.contains('/').then(|| tool.to_string())
}

/// The UTC day `at` is in.
pub fn day_of(at: i64) -> i64 {
    at.div_euclid(DAY_MS)
}

/// A grant's month as counted: per product and action, its count each day; and the tools it
/// called. Days before the window aren't read.
#[derive(Clone, Debug, Default)]
pub struct Pattern {
    /// When it started learning (unix ms): the grant's creation (its root's, for an exchanged
    /// child), or when roll started counting, whichever is later.
    pub since: i64,
    /// `(product, action)` → day → count.
    pub days: HashMap<(String, String), BTreeMap<i64, u64>>,
    pub tools: HashSet<String>,
}

impl Pattern {
    /// Add `n` uses on `day`.
    pub fn add(&mut self, day: i64, product: &str, action: &str, tool: Option<&str>, n: u64) {
        *self.days.entry((product.to_string(), action.to_string())).or_default().entry(day).or_default() += n;
        if let Some(t) = tool.filter(|t| !t.is_empty()) {
            self.tools.insert(t.to_string());
        }
    }

    /// Whether `at` is still in its learning window.
    pub fn learning(&self, at: i64) -> bool {
        at - self.since < GRACE_DAYS * DAY_MS
    }

    /// What's unusual about one more use at `at`: none while it's learning. A new product names
    /// the product (its action is new with it), then a new tool, then a spike.
    pub fn judge(&self, product: &str, action: Action, tool: Option<&str>, at: i64) -> Vec<Finding> {
        if self.learning(at) {
            return Vec::new();
        }
        let today = day_of(at);
        let from = today - WINDOW_DAYS;
        let used = |p: &str, a: Option<&str>| self.days.iter().any(|((dp, da), days)| dp == p && a.is_none_or(|a| a == da) && days.range(from..).any(|(_, n)| *n > 0));
        let finding = |unusual| Finding { unusual, product: product.to_string(), action, tool: None, today: None, median: None, threshold: None };
        let mut found = Vec::new();
        if !used(product, None) {
            found.push(finding(What::Product));
        } else if !used(product, Some(action.as_str())) {
            found.push(finding(What::Action));
        }
        if let Some(t) = tool
            && !self.tools.contains(t)
        {
            found.push(Finding { tool: Some(t.to_string()), ..finding(What::Tool) });
        }
        // Its median day of the action, over the days it was learning or past them in the window
        // (a day without it counts as none), and today's count with this request.
        let counts = self.days.get(&(product.to_string(), action.as_str().to_string()));
        let first = from.max(day_of(self.since));
        let mut per_day: Vec<u64> = (first..today).map(|d| counts.and_then(|c| c.get(&d)).copied().unwrap_or(0)).collect();
        let now = counts.and_then(|c| c.get(&today)).copied().unwrap_or(0) + 1;
        if !per_day.is_empty() {
            per_day.sort_unstable();
            let median = per_day[per_day.len() / 2];
            let threshold = SPIKE_MIN.max(SPIKE_TIMES.saturating_mul(median));
            if now >= threshold {
                found.push(Finding { today: Some(now), median: Some(median), threshold: Some(threshold), ..finding(What::Spike) });
            }
        }
        found
    }
}

/// A grant's month as a node read it: when, and what it has counted since.
type Kept = (i64, Arc<Mutex<Pattern>>);

/// Grants' months on this node, each read again after [`FRESH_MS`], and what was told today.
#[derive(Default)]
pub struct Patterns {
    kept: Mutex<HashMap<String, Kept>>,
    told: Mutex<HashSet<(String, What, i64)>>,
}

impl Patterns {
    /// A grant's month as this node has it, unless it's older than [`FRESH_MS`] at `now`.
    pub fn get(&self, grant: &str, now: i64) -> Option<Arc<Mutex<Pattern>>> {
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.get(grant).filter(|(at, _)| now - at < FRESH_MS).map(|(_, p)| p.clone())
    }

    pub fn put(&self, grant: &str, now: i64, p: Pattern) -> Arc<Mutex<Pattern>> {
        let p = Arc::new(Mutex::new(p));
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= KEPT {
            kept.retain(|_, (at, _)| now - *at < FRESH_MS);
            if kept.len() >= KEPT {
                kept.clear();
            }
        }
        kept.insert(grant.to_string(), (now, p.clone()));
        p
    }

    /// Whether this node told `what` about `grant` on `day` already, marking it told if not.
    pub fn told(&self, grant: &str, what: What, day: i64) -> bool {
        let mut t = self.told.lock().unwrap_or_else(|e| e.into_inner());
        if t.len() >= KEPT {
            t.retain(|(_, _, d)| *d == day);
            if t.len() >= KEPT {
                t.clear();
            }
        }
        !t.insert((grant.to_string(), what, day))
    }
}

impl crate::Access {
    /// What's unusual about `grant`'s request now (its product, action and upstream tool): from
    /// this node's copy of its month, or read again (`fresh`, or when the copy is stale).
    pub async fn unusual(self: &Arc<Self>, grant: &str, product: &str, action: Action, tool: Option<&str>, at: i64, fresh: bool) -> crate::Result<Vec<Finding>> {
        let kept = if fresh { None } else { self.patterns.get(grant, at) };
        let p = match kept {
            Some(p) => p,
            None => {
                let (a, g) = (self.clone(), grant.to_string());
                let read = tokio::task::spawn_blocking(move || a.store.pattern(&g, at)).await.map_err(|e| crate::Error::Internal(e.to_string()))??;
                self.patterns.put(grant, at, read)
            }
        };
        let p = p.lock().unwrap_or_else(|e| e.into_inner());
        Ok(p.judge(product, action, tool, at))
    }

    /// A request that goes on: this node's copy of the grant's month has it at once (the store's
    /// count follows from its audit row).
    pub fn unusual_used(&self, grant: &str, product: &str, action: Action, tool: Option<&str>, at: i64) {
        if let Some(p) = self.patterns.get(grant, at) {
            p.lock().unwrap_or_else(|e| e.into_inner()).add(day_of(at), product, action.as_str(), tool, 1);
        }
    }

    /// Whether every one of `found` was told today already (a read region: its replica says so),
    /// so nothing is left to tell. A read that fails says no.
    pub async fn unusual_all_told(self: &Arc<Self>, grant: &str, found: &[Finding], at: i64) -> bool {
        let (a, g, whats, day) = (self.clone(), grant.to_string(), found.iter().map(|f| f.unusual).collect::<Vec<_>>(), day_of(at));
        tokio::task::spawn_blocking(move || a.store.all_told(&g, &whats, day)).await.ok().and_then(|r| r.ok()).unwrap_or(false)
    }

    /// Tell what's unusual about a grant's request on the operator's feed (and its person's, for
    /// their own token's): each kind once a day per grant, on any node. `asks`: the policy made it
    /// ask. Names the grant, the product, action or tool, and counts; never a resource or a value.
    pub fn tell_unusual(self: &Arc<Self>, grant: &crate::store::Grant, found: &[Finding], asks: bool, at: i64) {
        let day = day_of(at);
        let new: Vec<Finding> = found.iter().filter(|f| !self.patterns.told(&grant.id, f.unusual, day)).cloned().collect();
        if new.is_empty() {
            return;
        }
        let (a, id, name, user) = (self.clone(), grant.id.clone(), grant.name.clone(), grant.user.clone());
        tokio::task::spawn_blocking(move || {
            for f in new {
                match a.store.tell_unusual(&id, f.unusual, day) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        tracing::warn!(error = %e, grant = %id, "telling unusual behaviour");
                        continue;
                    }
                }
                let mut data = serde_json::to_value(&f).unwrap_or_default();
                data["grant"] = serde_json::json!(id);
                data["name"] = serde_json::json!(name);
                data["why"] = serde_json::json!(f.words());
                data["asks"] = serde_json::json!(asks);
                a.alert_for(ALERT, data, user.as_deref());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tools_value_is_cut_off() {
        assert_eq!(tool_of(UPSTREAM_CALL, Some("up_1/create_issue:acme/site")).as_deref(), Some("up_1/create_issue"));
        assert_eq!(tool_of("/v1/projects/{id}", Some("up_1/x")), None);
    }
}

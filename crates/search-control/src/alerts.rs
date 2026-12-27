//! Alerts on a cluster's own health (docs/search/logs-end-to-end.md, section 3; the contract in
//! docs/search/README.md, "Health alerts").
//!
//! A rule is `{metric, op, threshold, window}` over what the control plane already keeps of a
//! cluster: its request metrics (the catalog's minute ring, as `GET …/metrics` reads it) and its
//! usage (this month's cost, as `GET …/usage` prices it). Rules live in roll's catalog, not in the
//! cluster: they hold while the cluster sleeps, and nothing through its Elasticsearch API reaches
//! them.
//!
//! - **Evaluation.** Every metering pass, on one node of a fleet (the singleton `search-alerts`;
//!   every node's pass has put its minutes in the catalog by then, so a window may miss up to one
//!   pass of another node's newest requests). A window is its whole minutes and the current one
//!   so far, and a rate is over the seconds it covers. A window with no requests gives latency and
//!   error rates no value, which isn't a breach; its request rate is 0.
//! - **State changes.** `ok` to `firing` and back, each a compare-and-swap on the rule's `seq` in
//!   one catalog write that also queues its deliveries (the outbox, `search_alert_deliveries`,
//!   one row per target, unique per change and target): a change is queued once, and never
//!   sent inline. A test send queues rows the same way.
//! - **Delivery.** A worker of its own (started after each metering pass and each test send,
//!   never awaited by either) keeps [`BATCH`] sends going, claiming more as each ends, fairly
//!   across tenants (at most [`PER_TENANT`] of a tenant's in flight on every node together, the
//!   fewest in flight first, each its oldest first), under a token of its own,
//!   on the database's clock, for [`CLAIM_MS`] (well past a send's timeouts), and records each
//!   outcome only while the row is still its claim. At least once: a node that dies between a
//!   send and its record sends it again after the claim lapses, with the same
//!   `x-roll-delivery`. A state change supersedes the rule's older pending ones (only the newest
//!   state is owed: one may have been tried already, or be in flight), and every payload carries
//!   the rule's `seq`, so a receiver keeps the newest whatever order things arrive in (a chat line
//!   says its state and when it began). A webhook is a signed POST through
//!   `roll_net::PublicOnly` with no redirects (a private address is refused, by name or literal),
//!   as roll code's webhooks are signed: `x-roll-signature-256: sha256=<hex HMAC-SHA256(secret,
//!   "{timestamp}.{body}")>` with `x-roll-event`, `x-roll-delivery` and `x-roll-timestamp`. A chat
//!   target posts to a channel of a roll code chat install the rule's maker owns ([`AlertChat`],
//!   rolld's). Every send, either kind, asks again whether the rule's maker may still read the
//!   cluster, and a chat send whether the install is still theirs. [`ATTEMPTS`] tries, waits
//!   growing threefold from `SearchConfig::alert_retry` up to six hours; the newest
//!   [`KEPT_DELIVERIES`] finished deliveries of a rule are kept (a pending one never goes), and a
//!   test send is refused within [`TEST_EVERY_MS`] of the last or with [`MAX_PENDING`] pending.
//!
//! Search keeps its own outbox: roll code's (`review_deliveries`) is in code's database, so a
//! search state change couldn't promise into it in its own transaction.

use crate::control::{Control, ControlError, Result};
use crate::meter::now_ms;
use crate::store::SearchCluster;
use code_sql::{OptionalExtension, Row, params};
use search_server::metrics::Stats;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

/// Rules a cluster may have.
pub const MAX_RULES: usize = 20;
/// Targets a rule may deliver to.
pub const MAX_TARGETS: usize = 5;
/// Tries of a delivery before it's `failed`.
pub const ATTEMPTS: i64 = 8;
/// Finished deliveries kept per rule (the newest).
pub const KEPT_DELIVERIES: i64 = 50;
/// How long a claimed delivery is the claimer's: well past a webhook's 10 s and a chat post's
/// 30 s timeouts, so a claim never lapses while its send runs.
pub const CLAIM_MS: i64 = 120_000;
/// Deliveries one worker sends at once.
const BATCH: i64 = 8;
/// A tenant's deliveries in flight at most (on every node together), so one tenant's backlog, or
/// its receivers that never answer, can't hold up another's.
const PER_TENANT: i64 = 2;
/// Why a send of a deleted rule's delivery didn't happen (its row went with the rule).
const RULE_GONE: &str = "the rule was deleted";
/// Why a rule stopped: its maker lost the cluster (a person removed, a token revoked, expired or
/// idle). It's shown on the rule, and it starts again if they get it back.
const MAKER_LOST: &str = "the rule's maker may no longer read the cluster";
/// A send that couldn't look that up: tried again, and none of its [`ATTEMPTS`].
const MAKER_UNREAD: &str = "roll couldn't look up whether the rule's maker may still read the cluster: it tries again";
/// The least time between test sends of a rule.
pub const TEST_EVERY_MS: i64 = 30_000;
/// Pending deliveries past which a rule's test send is refused.
pub const MAX_PENDING: i64 = 20;
/// A rule's value is written when it moves, and at least this often.
const VALUE_EVERY_S: i64 = 600;
/// Who made a rule with an operator's scoped token: the operator's authority for webhooks, but
/// no one's chat installs.
pub const OPERATOR_TOKEN: &str = "operator-token:";

/// A rule's maker, as [`Control::set_alert_makers`]'s hook is asked about them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maker<'a> {
    /// A person (`usr_…`).
    Person(&'a str),
    /// An operator's scoped token, by its grant's id.
    Token(&'a str),
}

/// Whether a rule's maker may still read a cluster (rolld's: roll-access, now). `Err`: it couldn't
/// be looked up, which is no answer.
pub type AlertMakers = Arc<dyn Fn(Maker<'_>, &str) -> std::result::Result<bool, String> + Send + Sync>;
/// The longest wait between tries.
const MAX_WAIT_MS: i64 = 6 * 3600 * 1000;

/// What a rule watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// The 99th (95th) percentile latency over the window, in milliseconds.
    P99Ms,
    P95Ms,
    /// 5xx answers, a percentage of requests.
    ErrorRate,
    /// 429 answers (the cluster's limits), a percentage of requests.
    ThrottleRate,
    /// Requests a second.
    RequestRate,
    /// This UTC month's cost so far, in US dollars (`GET …/usage`'s pricing); no window.
    MonthCostUsd,
    /// This UTC month's cost so far as a percentage of the cluster's spend cap (`crate::spend`;
    /// no value without a cap): rules at 50, 80 and 100 warn before and when it stops; no window.
    SpendCapPct,
}

impl Metric {
    pub const ALL: [Metric; 7] = [Metric::P99Ms, Metric::P95Ms, Metric::ErrorRate, Metric::ThrottleRate, Metric::RequestRate, Metric::MonthCostUsd, Metric::SpendCapPct];

    /// Whether it's the month so far, which takes no window.
    fn monthly(self) -> bool {
        matches!(self, Metric::MonthCostUsd | Metric::SpendCapPct)
    }

    pub fn name(self) -> &'static str {
        match self {
            Metric::P99Ms => "p99_ms",
            Metric::P95Ms => "p95_ms",
            Metric::ErrorRate => "error_rate",
            Metric::ThrottleRate => "throttle_rate",
            Metric::RequestRate => "request_rate",
            Metric::MonthCostUsd => "month_cost_usd",
            Metric::SpendCapPct => "spend_cap_pct",
        }
    }

    pub fn parse(s: &str) -> Option<Metric> {
        Metric::ALL.into_iter().find(|m| m.name() == s)
    }

    /// Its value over `minutes` of request metrics that cover `seconds`.
    pub fn of_requests(self, minutes: &[(i64, Stats)], seconds: i64) -> Option<f64> {
        let mut all = Stats::default();
        for (_, s) in minutes {
            all.merge(s);
        }
        let k = all.all();
        let n = k.requests();
        let share = |x: u64| (n > 0).then_some(x as f64 * 100.0 / n as f64);
        match self {
            Metric::P99Ms => k.latency.quantile(0.99).map(|us| us / 1000.0),
            Metric::P95Ms => k.latency.quantile(0.95).map(|us| us / 1000.0),
            Metric::ErrorRate => share(k.server_errors),
            Metric::ThrottleRate => share(k.rejected),
            Metric::RequestRate => Some(n as f64 / seconds.max(1) as f64),
            Metric::MonthCostUsd | Metric::SpendCapPct => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Gt,
    Ge,
    Lt,
    Le,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Lt => "<",
            Op::Le => "<=",
        }
    }

    pub fn parse(s: &str) -> Option<Op> {
        [Op::Gt, Op::Ge, Op::Lt, Op::Le].into_iter().find(|o| o.name() == s)
    }

    pub fn holds(self, value: f64, threshold: f64) -> bool {
        match self {
            Op::Gt => value > threshold,
            Op::Ge => value >= threshold,
            Op::Lt => value < threshold,
            Op::Le => value <= threshold,
        }
    }
}

/// Where a rule's changes go.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A signed POST; the secret sealed to its rule and place.
    Webhook { url: String, secret: String },
    /// A channel of a roll code chat install (`slack` or `discord`).
    Chat { platform: String, install: String, channel: String },
}

impl Target {
    fn stored(&self) -> Value {
        match self {
            Target::Webhook { url, secret } => json!({ "type": "webhook", "url": url, "secret": secret }),
            Target::Chat { platform, install, channel } => json!({ "type": platform, "install": install, "channel": channel }),
        }
    }

    fn from_stored(v: &Value) -> Option<Target> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match v.get("type").and_then(Value::as_str)? {
            "webhook" => Some(Target::Webhook { url: s("url")?, secret: s("secret")? }),
            p => Some(Target::Chat { platform: p.to_string(), install: s("install")?, channel: s("channel")? }),
        }
    }

    /// As answers show it: a webhook's origin only (a path may hold a token), never its secret.
    fn shown(&self) -> Value {
        match self {
            Target::Webhook { url, .. } => json!({ "type": "webhook", "url": shown_url(url) }),
            Target::Chat { platform, install, channel } => json!({ "type": platform, "install": install, "channel": channel }),
        }
    }
}

/// `url`'s scheme, host and port, and `/…` when it has more.
fn shown_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            let origin = u.origin().ascii_serialization();
            if u.path() == "/" && u.query().is_none() { origin } else { format!("{origin}/…") }
        }
        Err(_) => "…".into(),
    }
}

/// A rule, as the catalog keeps it.
#[derive(Clone, Debug)]
pub struct Rule {
    pub id: String,
    pub cluster_id: String,
    pub name: String,
    pub metric: Metric,
    pub op: Op,
    pub threshold: f64,
    /// 0 for [`Metric::MonthCostUsd`].
    pub window_s: i64,
    pub targets: Vec<Target>,
    /// Who made it (`usr_…`, or `crate::remotes::OPERATOR`): chat targets post as far as they
    /// still may.
    pub made_by: String,
    pub created_at: i64,
    pub firing: bool,
    /// When it last changed state (its creation at first).
    pub since: i64,
    pub value: Option<f64>,
    pub evaluated_at: Option<i64>,
    /// Bumped by each state change.
    pub seq: i64,
    /// Why it's stopped ([`MAKER_LOST`]): it isn't evaluated, and nothing it owes is sent.
    pub maker_lost: Option<String>,
    /// Its metric and op are ones this build knows (a rule from a later build is skipped).
    pub known: bool,
}

const RULE_COLS: &str = "id, cluster_id, name, metric, op, threshold, window_s, targets, made_by, created_at, state, since, value, evaluated_at, seq, maker_lost";

fn rule_row(r: &Row<'_>) -> code_sql::Result<Rule> {
    let metric: String = r.get(3)?;
    let op: String = r.get(4)?;
    let targets: String = r.get(7)?;
    let state: String = r.get(10)?;
    let known = Metric::parse(&metric).is_some() && Op::parse(&op).is_some();
    Ok(Rule {
        known,
        id: r.get(0)?,
        cluster_id: r.get(1)?,
        name: r.get(2)?,
        metric: Metric::parse(&metric).unwrap_or(Metric::RequestRate),
        op: Op::parse(&op).unwrap_or(Op::Gt),
        threshold: r.get(5)?,
        window_s: r.get(6)?,
        targets: serde_json::from_str::<Vec<Value>>(&targets).unwrap_or_default().iter().filter_map(Target::from_stored).collect(),
        made_by: r.get(8)?,
        created_at: r.get(9)?,
        firing: state == "firing",
        since: r.get(11)?,
        value: r.get(12)?,
        evaluated_at: r.get(13)?,
        seq: r.get(14)?,
        maker_lost: r.get(15)?,
    })
}

impl Rule {
    fn window(&self) -> Value {
        if self.window_s == 0 { Value::Null } else { Value::from(window_text(self.window_s)) }
    }

    /// As the API answers it.
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "metric": self.metric.name(),
            "op": self.op.name(),
            "threshold": self.threshold,
            "window": self.window(),
            "targets": self.targets.iter().map(Target::shown).collect::<Vec<_>>(),
            "state": if self.maker_lost.is_some() { "maker_lost" } else if self.firing { "firing" } else { "ok" },
            "reason": self.maker_lost,
            "since": self.since,
            "value": self.value,
            "evaluated_at": self.evaluated_at,
            "created_at": self.created_at,
        })
    }

    /// `p99_ms > 500 over 5m`.
    fn text(&self) -> String {
        let over = if self.window_s == 0 { String::new() } else { format!(" over {}", window_text(self.window_s)) };
        format!("{} {} {}{over}", self.metric.name(), self.op.name(), self.threshold)
    }
}

/// `300` as `5m`, `7200` as `2h`.
fn window_text(s: i64) -> String {
    if s % 3600 == 0 { format!("{}h", s / 3600) } else { format!("{}m", s / 60) }
}

/// `5m` or `2h` (whole minutes, 1m to 24h).
fn parse_window(s: &str) -> Option<i64> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = n.parse().ok()?;
    let s = match unit {
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        _ => return None,
    };
    (60..=86_400).contains(&s).then_some(s)
}

/// Delivers chat targets through roll code's chat installs (rolld's, over `code_control::Code`).
#[async_trait::async_trait]
pub trait AlertChat: Send + Sync {
    /// Whether `made_by` (`usr_…`, or `crate::remotes::OPERATOR`) may post through `install` on
    /// `platform`: an install of their own roll code owner.
    async fn may_use(&self, made_by: &str, platform: &str, install: &str) -> std::result::Result<bool, String>;
    /// Posts `text` (plain; the install escapes it) to `channel`.
    async fn post(&self, install: &str, channel: &str, text: &str) -> std::result::Result<(), String>;
}

/// The control's alert parts.
pub struct Alerts {
    chat: OnceLock<Arc<dyn AlertChat>>,
    /// Whether a rule's maker may still read its cluster (rolld's, roll-access's answer now).
    makers: OnceLock<AlertMakers>,
    http: reqwest::Client,
    /// Held while this node's worker runs.
    delivering: tokio::sync::Mutex<()>,
    /// Something was queued since the worker last looked (a test send): it looks again before
    /// it stops.
    kick: std::sync::atomic::AtomicBool,
    /// Wakes a running worker waiting on its sends: rows were queued, so free slots claim them now.
    wake: tokio::sync::Notify,
    /// Makers (and their cluster) the last pass found may not read it: a second pass in a row
    /// that does stops their rules ([`MAKER_LOST`]). A lookup that failed only skips a pass, however
    /// often it does, so it neither stops a rule nor makes it say it fires again.
    doubted: std::sync::Mutex<std::collections::HashSet<(String, String)>>,
}

impl Alerts {
    pub fn new(allow_private: bool) -> Alerts {
        let mut b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).no_proxy();
        if !allow_private {
            b = b.dns_resolver(roll_net::PublicOnly);
        }
        Alerts { chat: OnceLock::new(), makers: OnceLock::new(), http: b.build().expect("the alerts' HTTP client"), delivering: tokio::sync::Mutex::new(()), kick: std::sync::atomic::AtomicBool::new(false), wake: tokio::sync::Notify::new(), doubted: Default::default() }
    }
}

/// A new rule as the API takes it (no `Debug`: a target holds a secret).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRule {
    pub name: Option<String>,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub window: Option<String>,
    pub targets: Vec<NewTarget>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTarget {
    #[serde(rename = "type")]
    pub kind: String,
    pub url: Option<String>,
    /// A webhook's signing secret, which the receiver also has (16 to 200 characters).
    pub secret: Option<String>,
    pub install: Option<String>,
    pub channel: Option<String>,
}

impl From<code_sql::Error> for ControlError {
    fn from(e: code_sql::Error) -> ControlError {
        ControlError::Internal(e.into())
    }
}

fn invalid(m: impl Into<String>) -> ControlError {
    ControlError::Invalid(m.into())
}

pub(crate) fn sealed_kind(rule: &str, i: usize) -> String {
    format!("search alert webhook secret {rule} {i}")
}

impl Control {
    /// Gives chat targets a way out (rolld's; without it they're refused).
    pub fn set_alert_chat(&self, chat: Arc<dyn AlertChat>) {
        let _ = self.alerts.chat.set(chat);
    }

    /// How a rule's maker's rights are asked on every send and every pass (rolld's: roll-access's
    /// `read` on the cluster now, a person's or a token's). Without it, a person's rule sends only
    /// while they own the cluster, and a token's never.
    pub fn set_alert_makers(&self, f: AlertMakers) {
        let _ = self.alerts.makers.set(f);
    }

    /// Whether `r`'s maker may still read its cluster: the operator always; a person, or an
    /// operator's scoped token (live, not revoked), as roll-access decides now.
    async fn maker_may(&self, r: &Rule) -> std::result::Result<bool, String> {
        self.maker_reads(&r.made_by, &r.cluster_id).await
    }

    /// Whether `made_by` (a rule's or an export's maker) may still read cluster `cluster_id`:
    /// the operator always; a person, or an operator's scoped token (live, not revoked), as
    /// roll-access decides now. `Err`: it couldn't be looked up.
    pub(crate) async fn maker_reads(&self, made_by: &str, cluster_id: &str) -> std::result::Result<bool, String> {
        if made_by == crate::remotes::OPERATOR {
            return Ok(true);
        }
        match self.alerts.makers.get() {
            Some(f) => {
                let (f, maker, id) = (f.clone(), made_by.to_string(), cluster_id.to_string());
                tokio::task::spawn_blocking(move || f(maker.strip_prefix(OPERATOR_TOKEN).map_or(Maker::Person(&maker), Maker::Token), &id)).await.map_err(|e| e.to_string())?
            }
            // No way to ask: a token's doesn't send; a person's, while they own the cluster.
            None => Ok(!made_by.starts_with(OPERATOR_TOKEN) && self.store.get(cluster_id).await.map_err(|e| e.to_string())?.is_some_and(|c| c.owner.as_deref() == Some(made_by))),
        }
    }

    /// Records on `r` whether its maker may read its cluster (`may`, asked already), when that
    /// changed.
    fn note_maker(&self, r: &Rule, may: bool) -> bool {
        if may == r.maker_lost.is_none() {
            return may;
        }
        let (rid, lost) = (r.id.clone(), (!may).then_some(MAKER_LOST));
        if let Err(e) = self.store.db().write(move |x| x.execute("UPDATE search_alert_rules SET maker_lost = ?1 WHERE id = ?2", params![lost, rid]).map(drop)) {
            tracing::warn!(rule = r.id, error = %e, "recording a search alert rule's maker failed");
        }
        may
    }

    /// A webhook URL a rule may name: http(s), a host, no credentials, and not a private address
    /// written as one (a name that resolves to one fails when sent).
    fn check_webhook(&self, url: &str) -> Result<()> {
        let u = url::Url::parse(url).map_err(|_| invalid(format!("[url] isn't a URL: {}", shown_url(url))))?;
        if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none_or(str::is_empty) || !u.username().is_empty() || u.password().is_some() || url.len() > 2048 {
            return Err(invalid("[url] must be an http or https URL with a host, no credentials, at most 2048 bytes"));
        }
        if !self.cfg.alerts_allow_private && roll_net::literal_private_host(&u) {
            return Err(invalid("[url] is a private address: alerts are only sent to public ones"));
        }
        Ok(())
    }

    /// Adds a rule to cluster `id`, made by `made_by`.
    pub async fn create_alert(&self, id: &str, made_by: &str, b: NewRule) -> Result<Value> {
        let c = self.get(id).await?;
        let metric = Metric::parse(&b.metric).ok_or_else(|| invalid(format!("[metric] is one of {}", Metric::ALL.map(Metric::name).join(", "))))?;
        let op = Op::parse(&b.op).ok_or_else(|| invalid("[op] is one of >, >=, <, <="))?;
        if !b.threshold.is_finite() {
            return Err(invalid("[threshold] must be a number"));
        }
        let window_s = match (metric, b.window.as_deref()) {
            (m, None) if m.monthly() => 0,
            (m, Some(_)) if m.monthly() => return Err(invalid(format!("[{}] is the month so far: it takes no [window]", m.name()))),
            (_, None) => return Err(invalid("[window] is required, e.g. 5m (whole minutes, 1m to 24h)")),
            (_, Some(w)) => parse_window(w).ok_or_else(|| invalid("[window] is whole minutes from 1m to 24h, e.g. 5m or 2h"))?,
        };
        let name = b.name.unwrap_or_default();
        if name.len() > 100 || name.chars().any(char::is_control) {
            return Err(invalid("[name] is at most 100 bytes, no control characters"));
        }
        if b.targets.is_empty() || b.targets.len() > MAX_TARGETS {
            return Err(invalid(format!("[targets] holds 1 to {MAX_TARGETS} targets")));
        }
        let rule_id = format!("alr_{}", crate::control::new_id().trim_start_matches("srch_"));
        let mut targets = Vec::new();
        for (i, t) in b.targets.into_iter().enumerate() {
            match t.kind.as_str() {
                "webhook" => {
                    let (Some(url), Some(secret)) = (t.url, t.secret) else { return Err(invalid("a webhook target needs [url] and [secret]")) };
                    if t.install.is_some() || t.channel.is_some() {
                        return Err(invalid("a webhook target takes [url] and [secret] only"));
                    }
                    self.check_webhook(&url)?;
                    if !(16..=200).contains(&secret.len()) {
                        return Err(invalid("a webhook's [secret] is 16 to 200 characters (your receiver checks signatures with it)"));
                    }
                    // Only roll secrets' parser decides what a reference is. A reference isn't read
                    // here: deliveries would be signed with the guessable text `roll://…`.
                    if !matches!(roll_secrets::Reference::parse(&secret), Ok(None)) {
                        return Err(invalid("a webhook's [secret] is the secret itself: a roll:// reference isn't read here"));
                    }
                    targets.push(Target::Webhook { url, secret: self.store.seal_secret(&sealed_kind(&rule_id, i), &secret) });
                }
                "slack" | "discord" => {
                    let (Some(install), Some(channel)) = (t.install, t.channel) else { return Err(invalid("a chat target needs [install] and [channel]")) };
                    if t.url.is_some() || t.secret.is_some() {
                        return Err(invalid("a chat target takes [install] and [channel] only: never a copied webhook URL"));
                    }
                    if channel.is_empty() || channel.len() > 64 || !channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                        return Err(invalid("[channel] is the platform's channel id"));
                    }
                    let Some(chat) = self.alerts.chat.get() else { return Err(invalid("chat targets need roll code's chat ops on this server")) };
                    if !chat.may_use(made_by, &t.kind, &install).await.map_err(|e| ControlError::Internal(anyhow::anyhow!(e)))? {
                        return Err(invalid(format!("[install] isn't a {} install of yours (roll code's chat ops: connect one first)", t.kind)));
                    }
                    targets.push(Target::Chat { platform: t.kind, install, channel });
                }
                other => return Err(invalid(format!("a target's [type] is webhook, slack or discord, not [{other}]"))),
            }
        }
        let now = now_ms() / 1000;
        let stored = serde_json::to_string(&targets.iter().map(Target::stored).collect::<Vec<_>>()).unwrap_or_default();
        let cid = c.id.clone();
        let rule = Rule { id: rule_id, cluster_id: cid.clone(), name, metric, op, threshold: b.threshold, window_s, targets, made_by: made_by.to_string(), created_at: now, firing: false, since: now, value: None, evaluated_at: None, seq: 0, known: true, maker_lost: None };
        let r = rule.clone();
        let added = self.store.db().write(move |x| {
            let n: i64 = x.query_row("SELECT COUNT(*) FROM search_alert_rules WHERE cluster_id = ?1", params![cid], |row| row.get(0))?;
            if n as usize >= MAX_RULES {
                return Ok::<_, code_sql::Error>(false);
            }
            x.execute(
                &format!("INSERT INTO search_alert_rules ({RULE_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'ok', ?11, NULL, NULL, 0, NULL)"),
                params![r.id, r.cluster_id, r.name, r.metric.name(), r.op.name(), r.threshold, r.window_s, stored, r.made_by, r.created_at, r.since],
            )?;
            Ok(true)
        })?;
        if !added {
            return Err(ControlError::Conflict(format!("cluster [{}] has {MAX_RULES} alert rules, the most it may have: delete one first", c.name)));
        }
        Ok(rule.to_value())
    }

    async fn rule_of(&self, cluster_id: &str, rule: &str) -> Result<Rule> {
        let (cid, rid) = (cluster_id.to_string(), rule.to_string());
        let found = self.store.db().read(move |x| x.query_row(&format!("SELECT {RULE_COLS} FROM search_alert_rules WHERE id = ?1 AND cluster_id = ?2"), params![rid, cid], rule_row).optional())?;
        found.ok_or_else(|| ControlError::NotFound(format!("no alert rule [{rule}]")))
    }

    pub async fn alerts(&self, id: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let cid = c.id.clone();
        let rules: Vec<Rule> = self.store.db().read(move |x| x.query(&format!("SELECT {RULE_COLS} FROM search_alert_rules WHERE cluster_id = ?1 ORDER BY created_at, id"), params![cid], rule_row))?;
        Ok(json!({ "rules": rules.iter().map(Rule::to_value).collect::<Vec<_>>() }))
    }

    pub async fn alert(&self, id: &str, rule: &str) -> Result<Value> {
        let c = self.get(id).await?;
        Ok(self.rule_of(&c.id, rule).await?.to_value())
    }

    /// Deletes a rule and what it still owed.
    pub async fn delete_alert(&self, id: &str, rule: &str) -> Result<()> {
        let c = self.get(id).await?;
        let (cid, rid) = (c.id.clone(), rule.to_string());
        let gone = self.store.db().write(move |x| {
            let n = x.execute("DELETE FROM search_alert_rules WHERE id = ?1 AND cluster_id = ?2", params![rid, cid])?;
            x.execute("DELETE FROM search_alert_deliveries WHERE rule_id = ?1", params![rid])?;
            Ok::<_, code_sql::Error>(n)
        })?;
        if gone == 0 {
            return Err(ControlError::NotFound(format!("no alert rule [{rule}]")));
        }
        Ok(())
    }

    /// Queues a test delivery to each of a rule's targets (sent by the worker, started now).
    pub async fn test_alert(&self, id: &str, rule: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let r = self.rule_of(&c.id, rule).await?;
        let now = self.store.db().now_ms()?;
        let payload = payload(&c, &r, "search.alert.test", r.value, now / 1000, r.seq);
        let ids: Vec<String> = (0..r.targets.len()).map(|_| format!("ald_{}", crate::control::new_id().trim_start_matches("srch_"))).collect();
        let (rid, cid, rows, tenant) = (r.id.clone(), c.id.clone(), ids.clone(), tenant_of(&c, &r.made_by));
        let queued = self.store.db().write(move |x| {
            // One test at a time, and not onto a backlog: a test send is a person's click, not a
            // way to post in a loop.
            let recent: i64 = x.query_row("SELECT COUNT(*) FROM search_alert_deliveries WHERE rule_id = ?1 AND event = 'search.alert.test' AND created_at > ?2", params![rid, (now - TEST_EVERY_MS) / 1000], |row| row.get(0))?;
            let pending: i64 = x.query_row("SELECT COUNT(*) FROM search_alert_deliveries WHERE rule_id = ?1 AND status = 'pending'", params![rid], |row| row.get(0))?;
            if recent > 0 || pending >= MAX_PENDING {
                return Ok::<_, code_sql::Error>(false);
            }
            for (i, d) in rows.iter().enumerate() {
                x.execute(
                    "INSERT INTO search_alert_deliveries (id, rule_id, cluster_id, target, event, seq, payload, status, attempts, next_at, created_at, tenant) VALUES (?1, ?2, ?3, ?4, 'search.alert.test', NULL, ?5, 'pending', 0, ?6, ?7, ?8)",
                    params![d, rid, cid, i as i64, payload, now, now / 1000, tenant],
                )?;
            }
            trim_deliveries(x, &rid)?;
            Ok(true)
        })?;
        if !queued {
            return Err(ControlError::Busy(format!("rule [{rule}] had a test send in the last {} s, or has {MAX_PENDING} deliveries pending: try again later", TEST_EVERY_MS / 1000)));
        }
        self.spawn_delivery();
        Ok(json!({ "queued": ids }))
    }

    pub async fn alert_deliveries(&self, id: &str, rule: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let r = self.rule_of(&c.id, rule).await?;
        let rid = r.id.clone();
        let rows: Vec<Value> = self.store.db().read(move |x| {
            x.query(
                "SELECT id, target, event, status, attempts, next_at, last_status, last_error, created_at, delivered_at FROM search_alert_deliveries WHERE rule_id = ?1 ORDER BY created_at DESC, id LIMIT 50",
                params![rid],
                |row| {
                    let (id, target, event, status): (String, i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
                    let (attempts, next_at, last_status, last_error): (i64, i64, Option<i64>, Option<String>) = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?);
                    let (created_at, delivered_at): (i64, Option<i64>) = (row.get(8)?, row.get(9)?);
                    Ok(json!({
                        "id": id,
                        "target": target,
                        "event": event,
                        "next_at": (status == "pending").then_some(next_at / 1000),
                        "status": status,
                        "attempts": attempts,
                        "last_status": last_status,
                        "last_error": last_error,
                        "created_at": created_at,
                        "delivered_at": delivered_at,
                    }))
                },
            )
        })?;
        Ok(json!({ "deliveries": rows }))
    }

    /// One evaluation of every rule (the metering pass's, on one node of a fleet): each state
    /// change written with its deliveries in one transaction, a value only when it changed (or
    /// every [`VALUE_EVERY_S`]), a cluster's minutes read once for all its rules.
    pub(crate) async fn evaluate_alerts(&self) -> anyhow::Result<()> {
        if let Some(cl) = self.cluster_leases().map(|l| l.cluster().clone())
            && !tokio::task::spawn_blocking(move || cl.singleton("search-alerts")).await.unwrap_or(false)
        {
            return Ok(());
        }
        let rules: Vec<Rule> = self.store.db().read(|x| {
            x.query(&format!("SELECT {} FROM search_alert_rules r JOIN search_clusters c ON c.id = r.cluster_id WHERE c.deleted_at IS NULL ORDER BY r.cluster_id", RULE_COLS.split(", ").map(|col| format!("r.{col}")).collect::<Vec<_>>().join(", ")), params![], rule_row)
        })?;
        let now_s = now_ms() / 1000;
        let minute = now_s - now_s.rem_euclid(60);
        // On a fleet each node hands a cluster's minutes over on its own pass, so the current
        // minute and the last may still be missing the owner's: only whole minutes up to the one
        // before the last count there. One node hands its own over before this pass.
        let fleet = self.cluster_leases().is_some();
        let mut i = 0;
        while i < rules.len() {
            let cid = rules[i].cluster_id.clone();
            let end = rules[i..].iter().position(|r| r.cluster_id != cid).map_or(rules.len(), |n| i + n);
            let group = &rules[i..end];
            i = end;
            let Some(c) = self.store.get(&cid).await? else { continue };
            // The longest window's minutes, once: each rule takes its own from them.
            let longest = group.iter().map(|r| r.window_s).max().unwrap_or(0);
            let start = if fleet { minute - 60 - longest } else { minute - longest + 60 };
            let minutes = if longest > 0 { self.store.metrics_since(&c.id, 60, start).await? } else { Vec::new() };
            // Asked once a pass per maker of this cluster's rules: Some(true) may read it, Some(false)
            // has lost it (two passes in a row said so), None is in doubt (skipped this pass).
            let mut makers: std::collections::HashMap<String, Option<bool>> = std::collections::HashMap::new();
            for r in group.iter().filter(|r| r.known) {
                // A rule whose maker lost the cluster stops (and says so) until they have it back.
                let verdict = match makers.get(&r.made_by) {
                    Some(v) => *v,
                    None => {
                        let may = self.maker_may(r).await;
                        let mut doubted = self.alerts.doubted.lock().unwrap_or_else(|e| e.into_inner());
                        let key = (r.made_by.clone(), r.cluster_id.clone());
                        let v = match may {
                            Ok(true) => {
                                doubted.remove(&key);
                                Some(true)
                            }
                            Ok(false) if doubted.contains(&key) => Some(false),
                            Ok(false) => {
                                doubted.insert(key);
                                None
                            }
                            Err(_) => None,
                        };
                        makers.insert(r.made_by.clone(), v);
                        v
                    }
                };
                let Some(may) = verdict else { continue };
                let resumed = may && r.maker_lost.is_some();
                if !self.note_maker(r, may) {
                    continue;
                }
                let value = match r.metric {
                    Metric::MonthCostUsd => Some(self.month_cost(&c.id, now_s).await?),
                    Metric::SpendCapPct => match c.spend_cap_usd {
                        Some(cap) => Some(self.month_cost(&c.id, now_s).await? * 100.0 / cap),
                        None => None,
                    },
                    m => {
                        // Its whole minutes and the current one so far (a rate is over the seconds
                        // they cover), or on a fleet its whole minutes before the last, as many of
                        // them as the ring still holds (a 24h window's two oldest share slots with
                        // the newest two).
                        let oldest = minute - (crate::store::MINUTE_SLOTS - 1) * 60;
                        let (from, to) = if fleet { ((minute - 60 - r.window_s).max(oldest), minute - 60) } else { (minute - r.window_s + 60, now_s) };
                        let seconds = to - from;
                        let mine: Vec<(i64, Stats)> = minutes.iter().filter(|(at, _)| *at >= from && (!fleet || *at < to)).cloned().collect();
                        m.of_requests(&mine, seconds)
                    }
                };
                self.judge(&c, r, value, now_s, resumed).await?;
            }
        }
        // Tenants not served for a day go (one comes back first in line, as a new one does).
        let day_ago = self.store.db().now_ms()? - 86_400_000;
        self.store.db().write(move |x| x.execute("DELETE FROM search_alert_tenants WHERE served_at < ?1", params![day_ago]).map(drop))?;
        Ok(())
    }

    /// Records `r`'s new `value`: its state change with what that owes, or the value alone when it
    /// moved. A rule `resumed` (its maker may read the cluster again) that still fires says so
    /// again: what it owed while it was stopped was never sent.
    async fn judge(&self, c: &SearchCluster, r: &Rule, value: Option<f64>, now_s: i64, resumed: bool) -> anyhow::Result<()> {
        let breach = value.is_some_and(|v| r.op.holds(v, r.threshold));
        let again = resumed && breach && r.firing;
        if breach == r.firing && !again {
            let moved = value.map(|v| (v * 1000.0).round()) != r.value.map(|v| (v * 1000.0).round());
            if moved || r.evaluated_at.is_none_or(|t| now_s - t >= VALUE_EVERY_S) {
                let (rid, seq) = (r.id.clone(), r.seq);
                self.store.db().write(move |x| x.execute("UPDATE search_alert_rules SET value = ?1, evaluated_at = ?2 WHERE id = ?3 AND seq = ?4", params![value, now_s, rid, seq]).map(drop))?;
            }
            return Ok(());
        }
        let event = if breach { "search.alert.firing" } else { "search.alert.resolved" };
        let since = if again { r.since } else { now_s };
        let body = payload(c, &Rule { firing: breach, since, value, ..r.clone() }, event, value, now_s, r.seq + 1);
        let ids: Vec<String> = (0..r.targets.len()).map(|_| format!("ald_{}", crate::control::new_id().trim_start_matches("srch_"))).collect();
        let (rid, cid, seq, state, tenant) = (r.id.clone(), r.cluster_id.clone(), r.seq, if breach { "firing" } else { "ok" }, tenant_of(c, &r.made_by));
        let now = self.store.db().now_ms()?;
        self.store.db().write(move |x| {
            // Another evaluator's change won: nothing more is owed.
            if x.execute("UPDATE search_alert_rules SET state = ?1, since = ?2, value = ?3, evaluated_at = ?6, seq = seq + 1 WHERE id = ?4 AND seq = ?5", params![state, since, value, rid, seq, now_s])? == 0 {
                return Ok::<_, code_sql::Error>(());
            }
            // Only the newest state is owed: an older change still pending would arrive after
            // this one (or with it) and say the opposite. One in flight keeps its claim (it still
            // counts against its tenant) until its send ends.
            x.execute("UPDATE search_alert_deliveries SET status = 'superseded' WHERE rule_id = ?1 AND seq IS NOT NULL AND status = 'pending'", params![rid])?;
            for (i, d) in ids.iter().enumerate() {
                x.execute(
                    "INSERT INTO search_alert_deliveries (id, rule_id, cluster_id, target, event, seq, payload, status, attempts, next_at, created_at, tenant) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, ?8, ?9, ?10) ON CONFLICT (rule_id, seq, target) DO NOTHING",
                    params![d, rid, cid, i as i64, event, seq + 1, body, now, now / 1000, tenant],
                )?;
            }
            trim_deliveries(x, &rid)
        })?;
        Ok(())
    }

    /// This UTC month's cost of `c` so far, as `GET …/usage` prices it.
    /// From the monthly rollup ([`crate::store::Store::month_totals`]): one row and the storage
    /// changes, however busy the month was.
    pub(crate) async fn month_cost(&self, id: &str, now_s: i64) -> anyhow::Result<f64> {
        let start = crate::store::month_start(now_s);
        let totals = self.store.month_totals(id, start, now_s).await?;
        // The comparisons' hours and size don't enter roll's own cost.
        Ok(self.cfg.pricing.cost(&totals, 0.0, 0).total_usd)
    }

    /// Starts this node's worker unless it runs already (after a metering pass, a test send):
    /// never awaited, so one tenant's slow webhook holds up nothing else. A worker that's about
    /// to stop looks again first, so what was just queued doesn't wait for the next pass.
    pub(crate) fn spawn_delivery(&self) {
        let Some(me) = self.me.get().and_then(std::sync::Weak::upgrade) else { return };
        me.alerts.kick.store(true, std::sync::atomic::Ordering::SeqCst);
        me.alerts.wake.notify_one();
        tokio::spawn(async move {
            loop {
                // Another run holds it: it sees the kick before it stops.
                let Ok(running) = me.alerts.delivering.try_lock() else { return };
                me.run_deliveries().await;
                drop(running);
                if !me.alerts.kick.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
            }
        });
    }

    /// Sends what's due, after any run of this node's worker ends (tests; the worker is
    /// [`Control::spawn_delivery`]'s).
    pub async fn deliver_alerts(&self) {
        let _running = self.alerts.delivering.lock().await;
        self.run_deliveries().await;
    }

    /// Keeps [`BATCH`] sends going, claiming more as each ends or rows are queued (fairly across
    /// tenants), so one slow send holds up only its own slot.
    async fn run_deliveries(&self) {
        use futures::StreamExt;
        let claim = format!("alc_{}", crate::control::new_id().trim_start_matches("srch_"));
        let mut running = futures::stream::FuturesUnordered::new();
        loop {
            let free = BATCH - running.len() as i64;
            if free > 0 {
                match claim_deliveries(self.store.db(), &claim, CLAIM_MS, free) {
                    Ok(due) => {
                        for d in due {
                            running.push(async move {
                                let outcome = self.send(&d.id, &d.rule, d.target, &d.payload).await;
                                (d, outcome)
                            });
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "claiming search alert deliveries failed"),
                }
            }
            if running.is_empty() {
                if self.alerts.kick.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                return;
            }
            // A send ending frees a slot; rows queued meanwhile claim the free ones at once.
            let next = tokio::select! {
                done = running.next() => done,
                () = self.alerts.wake.notified() => None,
            };
            let Some((d, outcome)) = next else { continue };
            // What couldn't be looked up isn't a try: however long that lasts, the message stays owed.
            let unread = matches!(&outcome, Err((_, e)) if e == MAKER_UNREAD);
            let tries = d.attempts + i64::from(!unread);
            let gone = matches!(&outcome, Err((_, e)) if e == RULE_GONE);
            let outcome = match outcome {
                Ok(code) => Outcome { status: "delivered", wait_ms: 0, code, error: None },
                Err((code, e)) if tries >= ATTEMPTS && !unread => Outcome { status: "failed", wait_ms: 0, code, error: Some(e) },
                Err((code, e)) => Outcome { status: "pending", wait_ms: wait_ms(self.cfg.alert_retry, if unread { 1 } else { tries }), code, error: Some(e) },
            };
            match finish_delivery(self.store.db(), &d.id, &claim, tries, &outcome) {
                Ok(true) => {}
                // A deleted rule's rows went with it; a superseded one's state isn't owed.
                Ok(false) if gone => {}
                Ok(false) => tracing::info!(delivery = d.id, "a search alert delivery's outcome wasn't recorded: its claim lapsed, or a newer state superseded it"),
                Err(e) => tracing::warn!(error = %e, "recording a search alert delivery failed"),
            }
        }
    }

    /// One try: the HTTP status a webhook answered (`None` for chat), or why it failed.
    async fn send(&self, delivery: &str, rule: &str, target: i64, payload: &str) -> std::result::Result<Option<i64>, (Option<i64>, String)> {
        let rid = rule.to_string();
        let r = match self.store.db().read(move |x| x.query_row(&format!("SELECT {RULE_COLS} FROM search_alert_rules WHERE id = ?1"), params![rid], rule_row).optional()) {
            Ok(Some(r)) => r,
            Ok(None) => return Err((None, RULE_GONE.into())),
            Err(e) => return Err((None, format!("reading the rule failed: {e}"))),
        };
        // The maker's rights now, not when they made it, whatever the target (a pass records it
        // on the rule).
        match self.maker_may(&r).await {
            Ok(true) => {}
            Ok(false) => return Err((None, MAKER_LOST.into())),
            Err(_) => return Err((None, MAKER_UNREAD.into())),
        }
        let event: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
        match r.targets.get(target as usize) {
            None => Err((None, "the rule has no such target".into())),
            Some(Target::Webhook { url, secret }) => {
                let Some(secret) = self.store.open_secret(&sealed_kind(&r.id, target as usize), secret) else { return Err((None, "the webhook's secret can't be opened".into())) };
                let parsed = url::Url::parse(url).map_err(|_| (None, "the webhook's URL doesn't parse".to_string()))?;
                if !self.cfg.alerts_allow_private && roll_net::literal_private_host(&parsed) {
                    return Err((None, "a private address: not sent".into()));
                }
                let ts = now_ms() / 1000;
                let kind = event.get("event").and_then(Value::as_str).unwrap_or("search.alert");
                let answer = self
                    .alerts
                    .http
                    .post(parsed)
                    .header("content-type", "application/json")
                    .header("user-agent", "roll-search-alerts")
                    .header("x-roll-event", kind)
                    .header("x-roll-delivery", delivery)
                    .header("x-roll-timestamp", ts.to_string())
                    .header("x-roll-signature-256", signature(&secret, ts, payload.as_bytes()))
                    .body(payload.to_string())
                    .send()
                    .await;
                match answer {
                    // The body isn't read: the status is the answer.
                    Ok(a) if a.status().is_success() => Ok(Some(a.status().as_u16() as i64)),
                    Ok(a) => Err((Some(a.status().as_u16() as i64), format!("the webhook answered {}", a.status().as_u16()))),
                    Err(e) => Err((None, send_error(&e))),
                }
            }
            Some(Target::Chat { platform, install, channel }) => {
                let Some(chat) = self.alerts.chat.get() else { return Err((None, "chat ops aren't running on this server".into())) };
                // And the install still theirs.
                match chat.may_use(&r.made_by, platform, install).await {
                    Ok(true) => {}
                    Ok(false) => return Err((None, "the install is no longer one of the rule maker's".into())),
                    Err(e) => return Err((None, e)),
                }
                chat.post(install, channel, &chat_text(&event)).await.map(|()| None).map_err(|e| (None, e))
            }
        }
    }
}

/// Why a send failed, without the URL (it may hold a token).
fn send_error(e: &reqwest::Error) -> String {
    let mut s = if e.is_timeout() {
        "timed out".to_string()
    } else if e.is_connect() {
        "couldn't connect".to_string()
    } else {
        "the request failed".to_string()
    };
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(c) = src {
        if c.to_string().contains("private") {
            s.push_str(": a private address, not sent");
            break;
        }
        src = c.source();
    }
    s
}

/// `sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>`, as roll code signs its webhooks.
pub fn signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
    use roll_crypto::hmac::Mac;
    let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// The wait before try `tries + 1`: `base` × 3^(tries − 1), at most six hours.
pub(crate) fn wait_ms(base: Duration, tries: i64) -> i64 {
    let base = base.as_millis().min(MAX_WAIT_MS as u128) as i64;
    let mut w = base.max(1);
    for _ in 1..tries {
        w = w.saturating_mul(3).min(MAX_WAIT_MS);
    }
    w
}

/// What a delivery carries. `seq` is the rule's state version (its changes count up): a
/// receiver that got deliveries out of order keeps the newest.
fn payload(c: &SearchCluster, r: &Rule, event: &str, value: Option<f64>, at: i64, seq: i64) -> String {
    json!({
        "event": event,
        "seq": seq,
        "at": at,
        "cluster": { "id": c.id, "name": c.name },
        "rule": { "id": r.id, "name": r.name, "metric": r.metric.name(), "op": r.op.name(), "threshold": r.threshold, "window": r.window() },
        "state": if event == "search.alert.test" { Value::Null } else { Value::from(if r.firing { "firing" } else { "ok" }) },
        "value": value,
        "text": format!("{} ({})", r.text(), r.name).replace(" ()", ""),
    })
    .to_string()
}

/// A delivery as a chat line, saying when its state began: chat has no `seq`, so a line that
/// arrives late (a retry, a send in flight when the state changed again) reads as the older one.
fn chat_text(event: &Value) -> String {
    let s = |p: &[&str]| p.iter().try_fold(event, |v, k| v.get(*k)).and_then(Value::as_str).unwrap_or_default().to_string();
    let what = match event.get("event").and_then(Value::as_str) {
        Some("search.alert.firing") => "firing",
        Some("search.alert.resolved") => "resolved",
        _ => "test",
    };
    let value = event.get("value").and_then(Value::as_f64).map(|v| format!(", now {}", (v * 100.0).round() / 100.0)).unwrap_or_default();
    let at = event.get("at").and_then(Value::as_i64).and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|t| t.format(" at %Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
    format!("roll search alert {what}{at}: cluster {}: {}{value}", s(&["cluster", "name"]), s(&["text"]))
}

/// Keeps a rule's newest [`KEPT_DELIVERIES`] finished deliveries; a pending one never goes (a
/// change still owed must reach its target).
fn trim_deliveries(x: &code_sql::Conn<'_>, rule: &str) -> code_sql::Result<()> {
    x.execute(
        "DELETE FROM search_alert_deliveries WHERE rule_id = ?1 AND status <> 'pending' AND id NOT IN (SELECT id FROM search_alert_deliveries WHERE rule_id = ?1 AND status <> 'pending' ORDER BY created_at DESC, id DESC LIMIT ?2)",
        params![rule, KEPT_DELIVERIES],
    )
    .map(drop)
}

/// A claimed delivery.
pub(crate) struct Due {
    pub id: String,
    pub rule: String,
    pub target: i64,
    pub payload: String,
    pub attempts: i64,
}

/// What a try came to.
pub(crate) struct Outcome {
    pub status: &'static str,
    /// The wait before the next try (`pending` only).
    pub wait_ms: i64,
    pub code: Option<i64>,
    pub error: Option<String>,
}

/// Whose deliveries of a rule `made_by` made on `c` count as: a person's rule, that person's (a
/// project co-member's rules on someone's cluster spend their own share, not the cluster's
/// person's); the operator's or a token's, the person `c`'s caps count (its owner, or who made it
/// in a project), else (an operator's cluster) the cluster's own.
fn tenant_of(c: &SearchCluster, made_by: &str) -> String {
    if made_by != crate::remotes::OPERATOR && !made_by.starts_with(OPERATOR_TOKEN) {
        return made_by.to_string();
    }
    c.counted_toward().map_or_else(|| c.id.clone(), str::to_owned)
}

/// Claims up to `limit` due deliveries under token `claim` for `claim_ms`, on the database's
/// clock (one clock for every node): a row is due while pending and its `next_at` passed, which
/// a claim moves on, so no two workers hold one at once. Fair across tenants: a tenant's rows in
/// flight (claimed by any worker, not lapsed) and the ones taken here are at most
/// [`PER_TENANT`]; the tenants with the fewest in flight go first, and among them the one served
/// longest ago (round robin, `search_alert_tenants`), each its oldest row first. So a tenant
/// with a backlog, or receivers that never answer, holds at most its share of the sends however
/// busy the worker is, and however many tenants it spreads over, another's row waits one turn.
pub(crate) fn claim_deliveries(db: &code_sql::Db, claim: &str, claim_ms: i64, limit: i64) -> code_sql::Result<Vec<Due>> {
    let now = db.now_ms()?;
    let claim = claim.to_string();
    db.write(move |x| {
        // In flight: claimed and not lapsed, pending or superseded while its send runs.
        let due: Vec<(Due, i64, String)> = x.query(
            "SELECT d.id, d.rule_id, d.target, d.payload, d.attempts, d.next_at, d.t FROM \
             (SELECT id, rule_id, target, payload, attempts, next_at, COALESCE(tenant, cluster_id) AS t, ROW_NUMBER() OVER (PARTITION BY COALESCE(tenant, cluster_id) ORDER BY next_at, id) AS rn FROM search_alert_deliveries WHERE status = 'pending' AND next_at <= ?1) d \
             LEFT JOIN (SELECT COALESCE(tenant, cluster_id) AS t, COUNT(*) AS n FROM search_alert_deliveries WHERE status IN ('pending', 'superseded') AND next_at > ?1 AND claim IS NOT NULL GROUP BY COALESCE(tenant, cluster_id)) f ON f.t = d.t \
             LEFT JOIN search_alert_tenants s ON s.tenant = d.t \
             WHERE d.rn + COALESCE(f.n, 0) <= ?3 ORDER BY d.rn + COALESCE(f.n, 0), COALESCE(s.served_at, 0), d.next_at, d.id LIMIT ?2",
            params![now, limit, PER_TENANT],
            |r| Ok((Due { id: r.get(0)?, rule: r.get(1)?, target: r.get(2)?, payload: r.get(3)?, attempts: r.get(4)? }, r.get(5)?, r.get(6)?)),
        )?;
        let mut mine = Vec::new();
        for (d, at, tenant) in due {
            if x.execute("UPDATE search_alert_deliveries SET next_at = ?1, claim = ?2 WHERE id = ?3 AND next_at = ?4 AND status = 'pending'", params![now + claim_ms, claim, d.id, at])? == 1 {
                x.execute("INSERT INTO search_alert_tenants (tenant, served_at) VALUES (?1, ?2) ON CONFLICT (tenant) DO UPDATE SET served_at = excluded.served_at", params![tenant, now])?;
                mine.push(d);
            }
        }
        Ok(mine)
    })
}

/// Records a try of delivery `id`, only while it's still `claim`'s (a lapsed claim another worker
/// took is that worker's to record): whether it was. A row superseded while its send ran is let
/// go (it no longer counts as in flight) and records nothing.
pub(crate) fn finish_delivery(db: &code_sql::Db, id: &str, claim: &str, tries: i64, o: &Outcome) -> code_sql::Result<bool> {
    let now = db.now_ms()?;
    let (id, claim, status, code, error) = (id.to_string(), claim.to_string(), o.status, o.code, o.error.clone());
    let next_at = now + o.wait_ms;
    let delivered = (status == "delivered").then_some(now / 1000);
    db.write(move |x| {
        if x.execute(
            "UPDATE search_alert_deliveries SET status = ?1, attempts = ?2, next_at = ?3, last_status = ?4, last_error = ?5, delivered_at = ?6, claim = NULL WHERE id = ?7 AND claim = ?8 AND status = 'pending'",
            params![status, tries, next_at, code, error, delivered, id, claim],
        )? == 1
        {
            return Ok(true);
        }
        x.execute("UPDATE search_alert_deliveries SET claim = NULL WHERE id = ?1 AND claim = ?2 AND status = 'superseded'", params![id, claim])?;
        Ok(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A claim that lapsed and was taken by another worker is that worker's: the first one's
    /// outcome isn't recorded (so it can't undo or repeat the second's), and each try goes once.
    #[test]
    fn a_lapsed_claim_records_nothing() {
        let store = crate::store::Store::memory().unwrap();
        let db = store.db();
        db.write(|x| {
            x.execute(
                "INSERT INTO search_alert_deliveries (id, rule_id, cluster_id, target, event, seq, payload, status, attempts, next_at, created_at) VALUES ('ald_1', 'alr_1', 'srch_1', 0, 'search.alert.test', NULL, '{}', 'pending', 0, 0, 0)",
                params![],
            )
            .map(drop)
        })
        .unwrap();
        // Claimed by A for no time at all, so it lapses at once and B takes it.
        assert_eq!(claim_deliveries(db, "A", -1, 8).unwrap().len(), 1);
        assert_eq!(claim_deliveries(db, "B", CLAIM_MS, 8).unwrap().len(), 1);
        assert!(claim_deliveries(db, "C", CLAIM_MS, 8).unwrap().is_empty(), "held by B");
        let done = Outcome { status: "delivered", wait_ms: 0, code: Some(200), error: None };
        assert!(!finish_delivery(db, "ald_1", "A", 1, &done).unwrap(), "A's claim lapsed");
        assert!(finish_delivery(db, "ald_1", "B", 1, &done).unwrap());
        assert!(!finish_delivery(db, "ald_1", "B", 2, &done).unwrap(), "recorded once");
        // The operator's and a token's rules count toward the person a cluster's caps count, owned
        // or made in a project (no owner), else the cluster; a person's rule toward that person, so
        // a project co-member's rules on usr_a's cluster spend the co-member's share.
        let made = |id: &str, owner: Option<&str>, made_by: Option<&str>, rule_by: &str| {
            let mut c = crate::store::tests::cluster(id, id);
            (c.owner, c.made_by) = (owner.map(Into::into), made_by.map(Into::into));
            tenant_of(&c, rule_by)
        };
        let token = format!("{OPERATOR_TOKEN}grt_ci");
        assert_eq!(
            [made("srch_a1", None, Some("usr_a"), crate::remotes::OPERATOR), made("srch_a2", None, Some("usr_a"), &token), made("srch_a3", Some("usr_a"), None, "usr_a"), made("srch_op", None, None, crate::remotes::OPERATOR), made("srch_a1", None, Some("usr_a"), "usr_b")],
            ["usr_a", "usr_a", "usr_a", "srch_op", "usr_b"]
        );
        // Fair between tenants however busy the worker: one tenant's older backlog, over two
        // clusters, holds at most PER_TENANT sends, and another's newer row goes as a slot frees.
        let add = |rows: &[(&str, &str, &str, i64)]| {
            let rows: Vec<(String, String, String, i64)> = rows.iter().map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), *d)).collect();
            db.write(move |x| {
                for (id, cluster, tenant, at) in &rows {
                    x.execute(
                        "INSERT INTO search_alert_deliveries (id, rule_id, cluster_id, target, event, seq, payload, status, attempts, next_at, created_at, tenant) VALUES (?1, 'alr_x', ?2, 0, 'search.alert.test', NULL, '{}', 'pending', 0, ?3, 0, ?4)",
                        params![id, cluster, at, tenant],
                    )?;
                }
                Ok::<_, code_sql::Error>(())
            })
            .unwrap();
        };
        add(&[("ald_a1", "srch_a1", "usr_a", 1), ("ald_a2", "srch_a2", "usr_a", 2), ("ald_a3", "srch_a1", "usr_a", 3), ("ald_a4", "srch_a2", "usr_a", 4), ("ald_b1", "srch_b", "usr_b", 9)]);
        let claim = |token: &str, n: i64| claim_deliveries(db, token, CLAIM_MS, n).unwrap().into_iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(claim("D", 2), ["ald_a1", "ald_b1"], "a tenant each, not a cluster each");
        // A slot at a time, as a busy worker claims: usr_a's second, then nothing of usr_a's.
        assert_eq!(claim("E", 1), ["ald_a2"]);
        assert!(claim("F", 1).is_empty(), "usr_a has PER_TENANT in flight");
        add(&[("ald_b2", "srch_b", "usr_b", 10)]);
        assert_eq!(claim("G", 1), ["ald_b2"], "usr_b's newer row before usr_a's older ones");
    }

    #[test]
    fn windows_months_and_waits() {
        assert_eq!((parse_window("5m"), parse_window("2h"), parse_window("24h"), parse_window("0m"), parse_window("25h"), parse_window("5s")), (Some(300), Some(7200), Some(86_400), None, None, None));
        // 2026-11-27T04:00:00Z is in the month that began 2026-11-01T00:00:00Z.
        assert_eq!(crate::store::month_start(1_795_752_000), 1_793_491_200);
        assert_eq!(crate::store::month_start(1_793_491_200), 1_793_491_200);
        let base = Duration::from_secs(30);
        assert_eq!((wait_ms(base, 1), wait_ms(base, 2), wait_ms(base, 20)), (30_000, 90_000, MAX_WAIT_MS));
        // The format roll code's receivers check.
        assert_eq!(signature("s", 1, b"{}"), format!("sha256={}", {
            use roll_crypto::hmac::Mac;
            let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(b"s").unwrap();
            m.update(b"1.{}");
            hex::encode(m.finalize().into_bytes())
        }));
    }
}

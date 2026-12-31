//! Notifications (docs/apps/README.md, "Notifications"): a project's events go to its targets, a
//! webhook (JSON, signed with HMAC-SHA256), a Slack or a Discord incoming webhook, a card through
//! one of roll code's chat installs ([`crate::chat`]), or email to the project's people (`to`: its
//! owners, admins, members, or who started the deploy; the owners' is on by default: a project's
//! first service adds it, once; Render's and Vercel's). Who that is comes from the project's
//! memberships at each send, and email only ever goes to their own account addresses
//! ([`crate::integrations::Mailbox`]), never to one a caller names, so no tenant can make roll
//! mail a stranger; no address is ever in an event, a log or an answer.
//!
//! One node (the singleton `apps:notify`) follows the event log after a cursor kept in `state`;
//! the deliveries of a page of events and the cursor's move are one transaction, so an event is
//! queued once and never skipped. Deliveries are tried at once and again after 30 s, 2 min,
//! 10 min, 30 min and 1 h, then marked failed; each try is in the target's delivery log. URLs are
//! the tenant's choice: they're sealed, fetched through `net::client` (public addresses, no
//! redirects, a timeout), HTTPS only, and what an answer says is read bounded.

use crate::model::{Alert, Delivery, EmailTo, Escalation, Event, MyNotifications, NotifyTarget};
use crate::{Apps, Audit, Code, Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

/// What a target can ask for; a new one gets the two that need someone.
pub const EVENTS: [&str; 49] = [
    "deploy.started",
    "deploy.failed",
    "deploy.base_updated",
    "rollout.waiting",
    "deploy.ready",
    "error.new",
    "error.regressed",
    "crash_loop",
    "deploy.active",
    "spend.alert",
    "spend.spike",
    "spend.limit",
    "alert.memory",
    "alert.cpu",
    "alert.metric",
    "alert.errors",
    "alert.latency",
    "alert.capacity",
    "alert.log",
    "alert.route",
    "cron.failed",
    "job.failed",
    "domain.active",
    "domain.expiring",
    "domain.expired",
    "domain.tls_failed",
    "volume.backup_failed",
    "volume.full",
    // A copy that follows its source is a day from being ended as abandoned (`data_follow`).
    "data.copy_expiring",
    // A followed copy's end keeps failing to drop the source's slot: what to run there by hand.
    "data.copy_slot_left",
    // A saved query's link stopped reading because its maker can't any more (once a day a link).
    "data.link_stopped",
    "form.submitted",
    "check.down",
    "check.slow",
    "heartbeat.missed",
    "deploy.vulnerable",
    "alert.slo",
    "alert.anomaly",
    // A CSP directive blocking something for the first time (not by default: a page's own
    // reports, which anyone can send).
    "alert.csp",
    "attack.mode",
    "scale.out",
    "scale.in",
    "instance.crashed",
    // Someone acknowledged an open alert (not by default; never an on-call page).
    "alert.acked",
    // A rotated link's old credential still not revoked after an hour of tries (not by default;
    // roll keeps trying).
    "link.revoke_failed",
    // Who signed in to a gated environment, and who was turned away (for a SIEM; not by default).
    "visit.admitted",
    "visit.denied",
    // The addresses services' outbound connections leave from changed (`crate::egress_ips`; not
    // by default): an allowlist that names the old ones needs the new.
    "apps.egress_ips.changed",
    // Every `audit.*` entry (who changed what), for a SIEM's webhook; never an on-call page.
    "audit",
];
pub(crate) const DEFAULT_EVENTS: [&str; 31] = ["check.down", "check.slow", "heartbeat.missed", "alert.slo", "alert.anomaly", "deploy.failed", "rollout.waiting", "deploy.ready", "error.new", "error.regressed", "crash_loop", "spend.alert", "spend.spike", "spend.limit", "alert.memory", "alert.cpu", "alert.metric", "alert.errors", "alert.latency", "alert.capacity", "alert.log", "alert.route", "cron.failed", "domain.expiring", "domain.expired", "domain.tls_failed", "volume.backup_failed", "volume.full", "data.copy_expiring", "data.copy_slot_left", "data.link_stopped"];
/// [`DEFAULT_EVENTS`] by when each joined them, oldest first, each with that time (unix ms: the
/// merge to main that added it). Add a new default as a group of its own at the end, with its
/// merge's time. A target made with the defaults of its day hears what was added since
/// ([`crate::store::Store`]'s `follow_default_events`; review 31, finding 8; review 32, finding 7).
pub(crate) const DEFAULTS_ADDED: [(i64, &[&str]); 16] = [
    (1794579103000, &["deploy.failed", "crash_loop", "spend.alert", "spend.limit", "alert.memory", "alert.errors", "alert.latency", "cron.failed"]),
    (1794758430000, &["alert.log", "domain.expiring", "domain.expired", "domain.tls_failed", "volume.backup_failed", "volume.full"]),
    (1794816014000, &["alert.capacity"]),
    (1794928241000, &["error.new"]),
    (1794930492000, &["rollout.waiting", "deploy.ready"]),
    (1795075957000, &["check.down"]),
    (1795076197000, &["heartbeat.missed"]),
    (1795076650000, &["alert.slo"]),
    (1795149820000, &["error.regressed"]),
    (1795286462000, &["alert.cpu", "alert.metric"]),
    (1795390931000, &["alert.anomaly"]),
    (1795407670000, &["spend.spike"]),
    (1795530169000, &["alert.route"]),
    (1795863171000, &["check.slow"]),
    (1796308266000, &["data.copy_expiring", "data.copy_slot_left"]),
    (1797422152000, &["data.link_stopped"]),
];
/// Whether a target with `events` hears an event: its own kind, or for a resolution, the alert's
/// (whoever heard an alert hears it clear; there's nothing else to ask for).
fn wants(events: &[String], kind: &str, data: &Value, oncall: bool) -> bool {
    match kind {
        "alert.resolved" => data["alert"].as_str().is_some_and(|a| events.iter().any(|e| e == a)),
        // An on-call target that pages on failed deploys hears the next good one: it closes them.
        "deploy.active" if oncall => events.iter().any(|e| e == "deploy.failed" || e == "deploy.active"),
        "alert.acked" if oncall => false,
        k if k.starts_with("audit.") => !oncall && events.iter().any(|e| e == "audit"),
        k => events.iter().any(|e| e == k),
    }
}

/// The alerts that stay open until an event closes their key (an `alert.resolved`, or a deploy
/// that goes live for a failed one): what's listed, acknowledged and escalated.
pub const ALERT_KINDS: [&str; 13] = ["check.down", "heartbeat.missed", "deploy.failed", "alert.memory", "alert.cpu", "alert.metric", "alert.errors", "alert.latency", "alert.capacity", "alert.log", "alert.route", "alert.slo", "alert.anomaly"];

/// Alerts listed at most, a page.
const MAX_ALERTS: usize = 100;

/// Targets per project.
pub(crate) const MAX_TARGETS: usize = 20;

/// The notifier's singleton: one node follows the event log (and its lease record says roll apps
/// runs on the fleet, [`crate::rotate::runs_on`]).
pub(crate) const SINGLETON: &str = "apps:notify";
/// After the first try: the waits before the next ones.
const RETRY_S: [i64; 5] = [30, 120, 600, 1800, 3600];
/// People one event's email goes to at most (the highest roles first).
const MAX_RECIPIENTS: usize = 50;

/// How many people a project's email notifications go to in an hour, tests included: what's
/// over it isn't mailed, and is logged.
const MAIL_PER_HOUR: usize = 200;

/// How long a mail's one-click unsubscribe link works.
const UNSUBSCRIBE_DAYS: i64 = 90;
/// What an unsubscribe link stops: all of a project's email to its person.
const UNSUBSCRIBE_SCOPE: &str = "email";
/// The longest unsubscribe token or form body read: nothing is looked up before its signature
/// checks, so a request costs one HMAC at most.
pub(crate) const UNSUBSCRIBE_MAX: usize = 1024;

/// What a person's own settings call an event: a resolution by its alert, any audit entry `audit`.
fn pref_kind(e: &Event) -> &str {
    match e.kind.as_str() {
        "alert.resolved" => e.data["alert"].as_str().unwrap_or("alert.resolved"),
        k if k.starts_with("audit.") => "audit",
        k => k,
    }
}

/// One try: the status code, why it didn't work, and whether another try could.
struct Tried {
    code: Option<u16>,
    error: Option<String>,
    again: bool,
}

impl From<(Option<u16>, Option<String>)> for Tried {
    fn from((code, error): (Option<u16>, Option<String>)) -> Tried {
        Tried { again: error.is_some(), code, error }
    }
}

impl Tried {
    /// Nothing to send, and another try wouldn't change that (an email with no one to go to).
    fn nothing(why: String) -> Tried {
        Tried { code: None, error: Some(why), again: false }
    }
}

/// What an audit entry says of a notification target: never its URL's path, a key or a secret.
pub(crate) fn target_audited(a: Audit, id: &str, kind: &str, host: &str, events: &[String]) -> Audit {
    a.with("target", id).with("kind", kind).with("host", host).with("events", events)
}

/// A target's settings before→after in its audit entry: its URL and keys only by name.
fn plain_target_key(k: &str) -> bool {
    !matches!(k, "url" | "routing_key" | "api_key")
}

impl Apps {
    /// `POST …/projects/{project}/notifications`: a target. A webhook's signing secret is in the
    /// answer this once.
    pub async fn add_target(self: &Arc<Self>, project: &str, body: Value, audit: Option<Audit>) -> Result<Value> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["kind", "url", "events", "environments", "services", "previews", "routing_key", "api_key", "region", "escalate", "to"])?;
        let kind = o.get("kind").and_then(Value::as_str).unwrap_or("webhook").to_string();
        // Who administers the install decides that: its own route asks them.
        if kind == "chat" {
            return Err(Error::BadRequest("a chat target is made with POST …/projects/{project}/chat (an install and a channel)".into()));
        }
        if kind != "email" && o.contains_key("to") {
            return Err(Error::BadRequest("to is an email target's: who of the project it mails".into()));
        }
        let to = (kind == "email").then(|| email_to(o.get("to"))).transpose()?.flatten();
        // An on-call service's key: the target's secret, sealed, never shown again.
        let mut key = None;
        let (url, host) = if kind == "pagerduty" || kind == "opsgenie" {
            let field = if kind == "pagerduty" { "routing_key" } else { "api_key" };
            if let Some(k) = o.keys().find(|k| *k == "url" || (["routing_key", "api_key"].contains(&k.as_str()) && *k != field)) {
                return Err(Error::BadRequest(format!("a {kind} target takes its {field}, not {k}")));
            }
            let k = o.get(field).and_then(Value::as_str).map(str::trim).unwrap_or("");
            if k.is_empty() || k.len() > 128 || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return Err(Error::BadRequest(format!("{field} is the key {kind} gave the integration (1–128 letters, digits, - and _)")));
            }
            key = Some(k.to_string());
            let a = &self.cfg.oncall_apis;
            let url = match (kind.as_str(), o.get("region").and_then(Value::as_str).unwrap_or("us")) {
                ("pagerduty", "us") => a.pagerduty_us.clone(),
                ("pagerduty", "eu") => a.pagerduty_eu.clone(),
                ("opsgenie", "us") => a.opsgenie_us.clone(),
                ("opsgenie", "eu") => a.opsgenie_eu.clone(),
                _ => return Err(Error::BadRequest("region is us or eu".into())),
            };
            let host = url::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
            (url, host)
        } else if o.contains_key("routing_key") || o.contains_key("api_key") || o.contains_key("region") {
            return Err(Error::BadRequest("routing_key, api_key and region are a pagerduty or opsgenie target's".into()));
        } else if kind == "email" {
            if o.contains_key("url") {
                return Err(Error::BadRequest("an email target goes to the project's people (to: owner, admins, members or author), not to an address".into()));
            }
            if self.mailbox().is_none() {
                return Err(Error::BadRequest("email isn't set up on this deployment (ROLL_MAIL)".into()));
            }
            let to = to.unwrap_or(EmailTo::Owner);
            // An operator's project has no owner of its own; its members may be anyone's to mail.
            if to == EmailTo::Owner && self.project_owner(project).await.is_none() {
                return Err(Error::BadRequest("this project has no owner with an account to email (to: admins or members mails its members)".into()));
            }
            if self.deps.workspace.is_none() {
                return Err(Error::BadRequest("this deployment keeps no project members to email".into()));
            }
            (to.as_str().to_string(), to.describe().to_string())
        } else {
            let url = o.get("url").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("url is required".into()))?.trim().to_string();
            let host = self.check_target(&kind, &url)?;
            (url, host)
        };
        let (events, filters) = self.target_fields(project, &o, None).await?;
        let p = project.to_string();
        {
            let this = self.clone();
            let p = p.clone();
            tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??;
        }
        let pp = p.clone();
        if self.db(move |s| s.targets(&pp)).await?.len() >= MAX_TARGETS {
            return Err(Error::Refused(Code::LimitReached, format!("a project has at most {MAX_TARGETS} notification targets")));
        }
        let secret = (kind == "webhook").then(|| format!("whsec_{}", crate::model::random(32)));
        let (k, u, s2, ev) = (kind.clone(), url.clone(), secret.clone().or(key), events.clone());
        let to = (kind == "email").then(|| to.unwrap_or(EmailTo::Owner));
        let id = crate::model::new_id("ntf");
        let audit = audit.map(|a| target_audited(a, &id, &kind, &host, &events));
        let t = self.audited(audit, move |s| s.add_target(&id, &p, &k, &host, &u, s2.as_deref(), &ev, &filters, to)).await?;
        let mut v = serde_json::to_value(&t).expect("JSON");
        // A webhook's signing secret, this once; an on-call key was the caller's to begin with.
        if let Some(s) = secret {
            v["secret"] = json!(s);
        }
        Ok(v)
    }

    /// A project's first service: its owner is emailed what needs someone, once per project (a
    /// removed target stays removed). Nothing without mail, or for an operator's project.
    pub(crate) async fn offer_email(self: &Arc<Self>, project: &str) {
        if self.mailbox().is_none() || self.project_owner(project).await.is_none() {
            return;
        }
        let key = format!("apps.email_offered.{project}");
        // Claimed in one statement: two services made at once add one target.
        let first = self.db(move |s| s.claim_state(&key, "1")).await.unwrap_or(false);
        if first && let Err(e) = self.add_target(project, json!({ "kind": "email" }), None).await {
            tracing::warn!(project, error = %e, "apps: the owner's email target wasn't added");
        }
    }

    /// A target's events and filters from a body: what's absent is `current`'s (an edit), else
    /// the defaults (a new one). A service by its name or id, kept by id; only the project's.
    pub(crate) async fn target_fields(self: &Arc<Self>, project: &str, o: &serde_json::Map<String, Value>, current: Option<&NotifyTarget>) -> Result<(Vec<String>, crate::store::TargetFilters)> {
        let events: Vec<String> = match o.get("events") {
            // Absent: what it had (an edit) or the defaults (a new one); null: the defaults, as POST's.
            None => current.map_or_else(|| DEFAULT_EVENTS.map(String::from).to_vec(), |c| c.events.clone()),
            Some(Value::Null) => DEFAULT_EVENTS.map(String::from).to_vec(),
            Some(Value::Array(a)) => {
                let e: Vec<String> = a.iter().filter_map(Value::as_str).map(String::from).collect();
                if e.is_empty() || e.len() != a.len() || e.iter().any(|x| !EVENTS.contains(&x.as_str())) {
                    return Err(Error::BadRequest(format!("events are some of {}", EVENTS.join(", "))));
                }
                e
            }
            Some(_) => return Err(Error::BadRequest("events is a list".into())),
        };
        let names = |field: &str| -> Result<Option<Vec<String>>> {
            match o.get(field) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Vec::new())),
                Some(Value::Array(a)) if a.len() <= 50 => {
                    let v: Vec<String> = a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                    if v.len() != a.len() {
                        return Err(Error::BadRequest(format!("{field} is a list of names")));
                    }
                    Ok(Some(v))
                }
                Some(_) => Err(Error::BadRequest(format!("{field} is a list of at most 50 names"))),
            }
        };
        let environments = match names("environments")? {
            Some(v) => v,
            None => current.map(|c| c.environments.clone()).unwrap_or_default(),
        };
        // A service by its name or id, kept by id (a rename doesn't drop it); only the project's.
        let p = project.to_string();
        let mut services = current.map(|c| c.services.clone()).unwrap_or_default();
        if let Some(wanted) = names("services")? {
            services.clear();
            let pp = p.clone();
            let all = self.db(move |s| s.services(Some(&pp))).await?;
            for w in wanted {
                let svc = all.iter().find(|s| s.id == w || s.name == w).ok_or_else(|| Error::BadRequest(format!("services: the project has no service {w}")))?;
                services.push(svc.id.clone());
            }
        }
        // New targets leave previews out (each pull request's failed deploys would reach the
        // team), unless asked, or unless they name an environment that is one.
        let previews = match o.get("previews") {
            None => current.is_some_and(|c| c.previews),
            Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(Error::BadRequest("previews is true or false".into())),
        };
        let escalate = match o.get("escalate") {
            None => current.and_then(|c| c.escalate.clone()),
            Some(Value::Null) => None,
            Some(v) => {
                let e: Escalation = serde_json::from_value(v.clone()).map_err(|_| Error::BadRequest("escalate is {after_min, to}: minutes (5–1440) and another target's id".into()))?;
                let all = self.targets(project).await?;
                check_escalation(&all, current.map(|c| c.id.as_str()), &e)?;
                Some(e)
            }
        };
        Ok((events, crate::store::TargetFilters { environments, services, previews, escalate }))
    }

    /// `PATCH …/notifications/{nid}`: its events, environments, services, previews and escalation
    /// (what's absent stays), and an email target's `to`. Its URL and secret don't change: a new
    /// URL is a new target.
    pub async fn update_target(self: &Arc<Self>, project: &str, id: &str, body: Value, actor: Option<String>) -> Result<NotifyTarget> {
        let o = body.as_object().cloned().unwrap_or_default();
        if let Some(k) = o.keys().find(|k| !["events", "environments", "services", "previews", "escalate", "to"].contains(&k.as_str())) {
            return Err(Error::BadRequest(format!("{k} can't be changed (a new URL is a new target)")));
        }
        let current = self.targets(project).await?.into_iter().find(|t| t.id == id).ok_or_else(|| Error::NotFound(format!("no notification target {id}")))?;
        if current.kind != "email" && o.contains_key("to") {
            return Err(Error::BadRequest("to is an email target's: who of the project it mails".into()));
        }
        let to = email_to(o.get("to"))?;
        if to == Some(EmailTo::Owner) && current.to != Some(EmailTo::Owner) && self.project_owner(project).await.is_none() {
            return Err(Error::BadRequest("this project has no owner with an account to email".into()));
        }
        let (events, filters) = self.target_fields(project, &o, Some(&current)).await?;
        // Its entry: the target as it answers before, and with what this sets after.
        let before = serde_json::to_value(&current).unwrap_or_default();
        let mut after = before.clone();
        after["events"] = json!(events);
        after["environments"] = json!(filters.environments);
        after["services"] = json!(filters.services);
        after["previews"] = json!(filters.previews);
        // As the target answers: no `escalate` key when it has none.
        match (&filters.escalate, after.as_object_mut()) {
            (Some(e), _) => after["escalate"] = json!(e),
            (None, Some(o)) => drop(o.remove("escalate")),
            (None, None) => {}
        }
        if let Some(to) = to {
            after["to"] = json!(to);
            after["host"] = json!(to.describe());
        }
        let mut entry = target_audited(Audit::project("notification.changed", project, actor, json!({})), id, &current.kind, after["host"].as_str().unwrap_or(&current.host), &events);
        entry = entry.with("changes", crate::audit::changes(&body, &before, &after, plain_target_key));
        let (p, i) = (project.to_string(), id.to_string());
        self.audited([entry], move |s| s.update_target(&p, &i, &events, &filters, to)).await
    }

    /// A target's URL: HTTPS, a public host, and for Slack and Discord their webhook hosts.
    pub(crate) fn check_target(&self, kind: &str, url: &str) -> Result<String> {
        let bad = |why: &str| Err(Error::BadRequest(format!("url: {why}")));
        let u = url::Url::parse(url).map_err(|e| Error::BadRequest(format!("url: {e}")))?;
        if url.len() > 2048 {
            return bad("at most 2048 characters");
        }
        if u.scheme() != "https" && !(self.cfg.allow_private && u.scheme() == "http") {
            return bad("https only");
        }
        let Some(host) = u.host_str().map(str::to_ascii_lowercase) else { return bad("no host") };
        if !self.cfg.allow_private && crate::net::literal_private(&host) {
            return bad("a private address");
        }
        match kind {
            "webhook" => {}
            "slack" if host == "hooks.slack.com" => {}
            "discord" if (host == "discord.com" || host == "discordapp.com") && u.path().starts_with("/api/webhooks/") => {}
            // Teams' Workflows webhooks (and the connectors' old ones), Google Chat's space webhooks.
            "teams" if host.ends_with(".webhook.office.com") || host.ends_with(".logic.azure.com") || host.ends_with(".powerplatform.com") => {}
            "googlechat" if host == "chat.googleapis.com" && u.path().starts_with("/v1/spaces/") => {}
            "teams" if !self.cfg.allow_private => return bad("a Teams webhook is a Workflows (…logic.azure.com, …powerplatform.com) or …webhook.office.com URL"),
            "googlechat" if !self.cfg.allow_private => return bad("a Google Chat webhook is https://chat.googleapis.com/v1/spaces/…"),
            "teams" | "googlechat" => {}
            "slack" if !self.cfg.allow_private => return bad("a Slack incoming webhook is on hooks.slack.com"),
            "discord" if !self.cfg.allow_private => return bad("a Discord webhook is https://discord.com/api/webhooks/…"),
            "slack" | "discord" => {}
            _ => return Err(Error::BadRequest("kind is webhook, slack, discord, teams, googlechat, email, pagerduty or opsgenie".into())),
        }
        Ok(host)
    }

    pub async fn targets(self: &Arc<Self>, project: &str) -> Result<Vec<NotifyTarget>> {
        let p = project.to_string();
        self.db(move |s| s.targets(&p)).await
    }

    pub async fn delete_target(self: &Arc<Self>, project: &str, id: &str, actor: Option<String>) -> Result<()> {
        let entry = match self.targets(project).await?.into_iter().find(|t| t.id == id) {
            Some(t) => target_audited(Audit::project("notification.removed", project, actor, json!({})), &t.id, &t.kind, &t.host, &t.events),
            None => Audit::project("notification.removed", project, actor, json!({ "target": id })),
        };
        let (p, i) = (project.to_string(), id.to_string());
        self.audited([entry], move |s| s.delete_target(&p, &i)).await
    }

    pub async fn deliveries(self: &Arc<Self>, project: &str, id: &str) -> Result<Vec<Delivery>> {
        let p = project.to_string();
        if !self.db(move |s| s.targets(&p)).await?.iter().any(|t| t.id == id) {
            return Err(Error::NotFound(format!("no notification target {id}")));
        }
        let i = id.to_string();
        self.db(move |s| s.deliveries(&i, 50)).await
    }

    /// `POST …/{id}/test`: a message sent now, its outcome answered (not queued, not retried).
    /// An email one that goes to more than the owner mails only `caller` (the person asking,
    /// `usr_…`), or the owner when no member asks: a test never mails the whole project.
    pub async fn test_target(self: &Arc<Self>, project: &str, id: &str, caller: Option<String>) -> Result<Value> {
        let i = id.to_string();
        let Some((t, url, secret)) = self.db(move |s| s.target_secrets(&i)).await?.filter(|(t, _, _)| t.project == project) else {
            return Err(Error::NotFound(format!("no notification target {id}")));
        };
        let data = if t.kind == "email" { json!({ "caller": caller }) } else { json!({}) };
        let e = Event { seq: 0, at: code_sql::now_ms(), kind: "test".into(), service: String::new(), environment: String::new(), deployment: None, data };
        let delivery = format!("test_{}", crate::model::random(12));
        let Tried { code, error, .. } = self.send(&t, &url, secret.as_deref(), &delivery, &e, "test", "this is a test from roll apps", false).await;
        Ok(json!({ "ok": error.is_none(), "code": code, "error": error }))
    }

    /// `GET …/notifications/me`: what `person` asked of the project's email, and its email
    /// targets that reach them now (by their role; `author` ones when they start a deploy).
    pub async fn my_notifications(self: &Arc<Self>, project: &str, person: &str) -> Result<Value> {
        use roll_auth::roles::Role;
        let (p, who) = (project.to_string(), person.to_string());
        let mine = self.db(move |s| s.notify_pref(&p, &who)).await?.unwrap_or_default();
        let role = match self.deps.workspace.clone() {
            Some(ws) => {
                let p = project.to_string();
                let people = tokio::task::spawn_blocking(move || ws.roles_in(&p)).await.map_err(|e| Error::Internal(e.to_string()))?.map_err(|e| Error::Internal(e.to_string()))?;
                people.into_iter().find(|(u, _)| u == person).map(|(_, r)| r)
            }
            None => None,
        };
        let reaching: Vec<NotifyTarget> = match role {
            None => Vec::new(),
            Some(role) => self
                .targets(project)
                .await?
                .into_iter()
                .filter(|t| {
                    t.kind == "email"
                        && match t.to.unwrap_or(EmailTo::Owner) {
                            EmailTo::Owner => role == Role::Owner,
                            EmailTo::Admins => role >= Role::Admin,
                            EmailTo::Members | EmailTo::Author => true,
                        }
                })
                .collect(),
        };
        // What there is to pick from: the names of the project's environments, previews left out
        // (a member who isn't an admin can't list its services).
        let p = project.to_string();
        let names: std::collections::BTreeSet<String> = self
            .db(move |s| {
                let mut names = std::collections::BTreeSet::new();
                for svc in s.services(Some(&p))? {
                    names.extend(s.environments(&svc.id)?.into_iter().filter(|e| !e.ephemeral).map(|e| e.name));
                }
                Ok(names)
            })
            .await?;
        let mut v = serde_json::to_value(&mine).expect("JSON");
        v["member"] = json!(role.is_some());
        // Only what says what reaches them: never which services a target follows, nor where it
        // escalates (a member's session reads none of the targets themselves).
        v["targets"] = reaching.iter().map(|t| json!({ "id": t.id, "to": t.to, "host": t.host, "events": t.events, "environments": t.environments, "previews": t.previews })).collect();
        v["project_environments"] = json!(names);
        Ok(v)
    }

    /// `PUT …/notifications/me`: what `person` wants of the project's email: `none`, or only some
    /// `events` and `environments` (empty: all). It narrows what the targets send them, never
    /// widens it; `{}` is everything again.
    pub async fn set_my_notifications(self: &Arc<Self>, project: &str, person: &str, body: Value) -> Result<Value> {
        let o = body.as_object().cloned().ok_or_else(|| Error::BadRequest("the body is {none?, events?, environments?}".into()))?;
        crate::only_fields(&o, &["none", "events", "environments"])?;
        let list = |field: &str| -> Result<Vec<String>> {
            match o.get(field) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(a)) if a.len() <= 50 => {
                    let v: Vec<String> = a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).collect();
                    if v.len() != a.len() || v.iter().any(|s| s.is_empty()) {
                        return Err(Error::BadRequest(format!("{field} is a list of names")));
                    }
                    Ok(v)
                }
                Some(_) => Err(Error::BadRequest(format!("{field} is a list of at most 50 names"))),
            }
        };
        let none = match o.get("none") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(Error::BadRequest("none is true or false".into())),
        };
        let (events, environments) = (list("events")?, list("environments")?);
        if let Some(e) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
            return Err(Error::BadRequest(format!("events: {e} isn't one; they're some of {}", EVENTS.join(", "))));
        }
        if let Some(e) = environments.iter().find(|e| e.len() > 63 || !e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
            return Err(Error::BadRequest(format!("environments: {e} isn't an environment's name")));
        }
        if none && (!events.is_empty() || !environments.is_empty()) {
            return Err(Error::BadRequest("none takes no events or environments: it's none of the project's email".into()));
        }
        let pref = MyNotifications { none, events, environments, updated_at: None };
        let (p, who) = (project.to_string(), person.to_string());
        self.db(move |s| s.set_notify_pref(&p, &who, &pref)).await?;
        self.my_notifications(project, person).await
    }

    /// The one-click unsubscribe link (RFC 8058) in `person`'s mail from `project`: who, which
    /// project, what it stops and until when, signed (HMAC-SHA256 under a key derived from the
    /// sealing key), so it works without a session on any node. None without a public API URL.
    pub(crate) fn unsubscribe_url(&self, person: &str, project: &str) -> Option<String> {
        use base64::Engine;
        let base = self.cfg.api_url.as_deref()?;
        let until = (code_sql::now_ms() + UNSUBSCRIBE_DAYS * 86_400_000).to_string();
        let parts = ["unsubscribe", person, project, UNSUBSCRIBE_SCOPE, until.as_str()];
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(parts[1..].join("\n"));
        Some(format!("{base}/v1/apps/unsubscribe?t={body}.{}", crate::challenge::mac(self.store.unsubscribe_key(), &parts)))
    }

    /// Who and which project an unsubscribe link is for, if roll signed it and it hasn't expired.
    /// Nothing is looked up first: a bad link says no more than that it's bad.
    pub fn unsubscribe_token(&self, token: &str) -> Option<(String, String)> {
        use base64::Engine;
        if token.len() > UNSUBSCRIBE_MAX {
            return None;
        }
        let (body, mac) = token.split_once('.')?;
        let text = String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
        let [person, project, scope, until] = text.split('\n').collect::<Vec<_>>()[..] else { return None };
        let parts = ["unsubscribe", person, project, scope, until];
        if !self.store.any_unsubscribe_key(|k| crate::public::same(&crate::challenge::mac(k, &parts), mac)) || scope != UNSUBSCRIBE_SCOPE {
            return None;
        }
        until.parse::<i64>().is_ok_and(|u| u >= code_sql::now_ms()).then(|| (person.to_string(), project.to_string()))
    }

    /// `POST /v1/apps/unsubscribe?t=…` (`List-Unsubscribe=One-Click`): the link's person gets
    /// none of its project's email from now on (their settings change it back).
    pub async fn unsubscribe(self: &Arc<Self>, token: &str) -> Result<()> {
        let (person, project) = self.unsubscribe_token(token).ok_or_else(|| Error::BadRequest("this unsubscribe link isn't one roll made, or it expired".into()))?;
        let pref = MyNotifications { none: true, ..Default::default() };
        self.db(move |s| s.set_notify_pref(&project, &person, &pref)).await?;
        Ok(())
    }

    /// The notifier: queue a page of events' deliveries with the cursor, then try what's due.
    pub(crate) async fn notifier(self: Arc<Self>) {
        loop {
            if self.deps.cluster.singleton(SINGLETON) {
                self.queue_page().await;
                self.release_held().await;
                self.escalate_due(code_sql::now_ms()).await;
                self.deliver_due().await;
            }
            tokio::select! {
                _ = tokio::time::sleep(self.cfg.notify_every) => {}
                _ = self.stop.cancelled() => return,
            }
        }
    }

    async fn queue_page(self: &Arc<Self>) {
        let cursor = match self.db(|s| s.get_state("notify")).await {
            Ok(Some(c)) => c.parse().unwrap_or(0),
            // First start: from now on, not the week behind.
            Ok(None) => {
                let head = self.db(|s| s.last_event_seq()).await.unwrap_or(0);
                let _ = self.db(move |s| s.set_state("notify", &head.to_string())).await;
                head
            }
            Err(_) => return,
        };
        let Ok(events) = self.db(move |s| s.events(cursor, 200)).await else { return };
        let Some(last) = events.last().map(|e| e.seq) else { return };
        let (mut queued, mut held, mut alerts) = (Vec::new(), Vec::new(), Vec::new());
        // Whether an environment is a preview's, looked up once per pass.
        let mut ephemeral: std::collections::HashMap<(String, String), bool> = std::collections::HashMap::new();
        for e in &events {
            // A project's own events (spend) name it; a service's are its project's.
            let p = match e.data["project"].as_str().filter(|_| e.service.is_empty()) {
                Some(p) => p.to_string(),
                None => {
                    // A deleted service's own entry (`audit.deleted`) is still its project's.
                    let (sid, audit) = (e.service.clone(), e.kind.starts_with("audit."));
                    let Ok(svc) = self.db(move |s| if audit { s.service_any(&sid).map(|(s, _)| s) } else { s.service(&sid) }).await else { continue };
                    svc.project
                }
            };
            let key = (e.service.clone(), e.environment.clone());
            let preview = match ephemeral.get(&key) {
                Some(b) => *b,
                None => {
                    let (sid, en) = key.clone();
                    // One already deleted (a closed pull request's last failed deploy) is still a
                    // preview: by its name, as roll previews makes them.
                    let named = en.starts_with("pv-");
                    let b = !sid.is_empty() && self.db(move |s| s.environment(&sid, &en)).await.map_or(named, |r| r.ephemeral);
                    ephemeral.insert(key, b);
                    b
                }
            };
            // Alerts open and close whatever's quiet (a silenced one is still open); a preview's
            // aren't the team's to acknowledge.
            if !preview && let Some((open, key, _)) = oncall_of(e) {
                if open && ALERT_KINDS.contains(&e.kind.as_str()) {
                    let about = self.describe(e).await.0;
                    alerts.push(crate::store::AlertChange::Open { project: p.clone(), key, seq: e.seq, kind: e.kind.clone(), service: e.service.clone(), env: e.environment.clone(), about, at: e.at });
                } else if !open {
                    alerts.push(crate::store::AlertChange::Close { key, seq: e.seq, kind: e.kind.clone(), at: e.at });
                }
            }
            // A silence open when it happened: held back, never sent while it's quiet (a resolve
            // always is); one still open when the silence ends goes out then ([`Self::release_held`]).
            if self.silenced(&e.service, &e.environment, &e.kind, e.at).await {
                held.push((e.seq, e.service.clone(), e.environment.clone()));
                continue;
            }
            for t in self.db(move |s| s.targets(&p)).await.unwrap_or_default() {
                if wants(&t.events, &e.kind, &e.data, matches!(t.kind.as_str(), "pagerduty" | "opsgenie")) && t.follows(&e.service, &e.environment, preview) {
                    queued.push((t.id.clone(), e.seq, e.kind.clone()));
                }
            }
        }
        match self.db(move |s| s.queue_deliveries(&queued, &held, &alerts, cursor, last)).await {
            Ok(true) => {}
            Ok(false) => tracing::info!("apps: another node moved the notifications cursor; reading from there"),
            Err(e) => tracing::warn!(error = %e, "apps: queueing notifications failed; tried again"),
        }
    }

    /// The alerts silences held back whose silence is over (Cloud Monitoring's and Better Stack's
    /// notifying on what's still open when a snooze ends): one resolved since (a later event
    /// closing its key) is dropped, one still open queued to its targets as it would have been.
    async fn release_held(self: &Arc<Self>) {
        let now = code_sql::now_ms();
        let Ok(held) = self.db(move |s| s.held_alerts(now, 50)).await else { return };
        for (seq, svc, env) in held {
            let Ok(Some(e)) = self.db(move |s| s.event(seq)).await else {
                let _ = self.db(move |s| s.release_held(seq, &[])).await;
                continue;
            };
            // Still quiet: looked at again in a while, behind no one (another environment's held
            // alerts are read meanwhile).
            if self.silenced(&svc, &env, &e.kind, now).await {
                let _ = self.db(move |s| s.defer_held(seq, now + 30_000)).await;
                continue;
            }
            let closed = self.closed_since(&e).await;
            let mut rows = Vec::new();
            if !closed {
                let sid = svc.clone();
                let project = self.db(move |s| s.service_any(&sid).map(|(s, _)| s.project)).await.ok();
                let (sid, en) = (svc.clone(), env.clone());
                let preview = self.db(move |s| s.environment(&sid, &en)).await.map_or(env.starts_with("pv-"), |r| r.ephemeral);
                if let Some(p) = project {
                    for t in self.db(move |s| s.targets(&p)).await.unwrap_or_default() {
                        if wants(&t.events, &e.kind, &e.data, matches!(t.kind.as_str(), "pagerduty" | "opsgenie")) && t.follows(&e.service, &e.environment, preview) {
                            rows.push((t.id.clone(), e.seq, e.kind.clone()));
                        }
                    }
                }
            }
            if let Err(err) = self.db(move |s| s.release_held(seq, &rows)).await {
                tracing::warn!(seq, error = %err, "apps: a held alert wasn't let go; tried again");
            }
        }
    }

    /// Whether a later event of `e`'s environment carries its on-call key: one that closes it
    /// (`closing`), or any (a newer open or close). Read by the environment's own events, all of
    /// them (a busy fleet's other events don't push it out of reach).
    async fn later_with_key(self: &Arc<Self>, e: &Event, closing: bool) -> bool {
        let Some((_, key, _)) = oncall_of(e) else { return false };
        let mut after = e.seq;
        loop {
            let (sid, en) = (e.service.clone(), e.environment.clone());
            let Ok(page) = self.db(move |s| s.env_events(&sid, &en, after, 1000)).await else { return false };
            let Some(last) = page.last().map(|x| x.seq) else { return false };
            if page.iter().any(|x| oncall_of(x).is_some_and(|(open, k, _)| k == key && (!closing || !open))) {
                return true;
            }
            after = last;
        }
    }

    /// Whether an alert that opens an incident was closed by a later event of its environment.
    async fn closed_since(self: &Arc<Self>, e: &Event) -> bool {
        matches!(oncall_of(e), Some((true, ..))) && self.later_with_key(e, true).await
    }

    /// Escalations due at `now` (Better Stack's escalation policies): each alert a target that
    /// escalates was sent, still open and unacknowledged, goes to its `to` once, claimed in one
    /// write with its delivery (a restart or another node never sends it twice). One whose
    /// environment is silenced for its kind waits, looked at again in a minute.
    pub async fn escalate_due(self: &Arc<Self>, now: i64) {
        let Ok(due) = self.db(move |s| s.due_escalations(now, 50)).await else { return };
        for (a, target) in due {
            let (id, t) = (a.id.clone(), target.clone());
            if self.silenced(&a.service, &a.environment, &a.kind, now).await {
                let _ = self.db(move |s| s.defer_escalation(&id, &t, now + 60_000)).await;
                continue;
            }
            if let Err(err) = self.db(move |s| s.claim_escalation(&id, &t)).await {
                tracing::warn!(alert = %a.id, error = %err, "apps: an escalation wasn't claimed; tried again");
            }
        }
    }

    /// `GET …/projects/{project}/alerts?state=&before=&limit=`: its alerts in `state` (open
    /// ones unless asked), newest first, a page of at most `limit` (1–100, 100 unless given)
    /// opened before the event `before`.
    pub async fn alerts(self: &Arc<Self>, project: &str, state: crate::store::AlertState, before: Option<i64>, limit: Option<usize>) -> Result<Vec<Alert>> {
        let p = project.to_string();
        let limit = limit.unwrap_or(MAX_ALERTS).clamp(1, MAX_ALERTS);
        self.db(move |s| s.alerts(&p, state, before, limit)).await
    }

    /// `GET …/projects/{project}/alerts/{id}`: one of its alerts, open or closed (30 days after
    /// it closed, a 404, as another project's is).
    pub async fn alert(self: &Arc<Self>, project: &str, id: &str) -> Result<Alert> {
        let (p, i) = (project.to_string(), id.to_string());
        self.db(move |s| s.alert(&p, &i)).await
    }

    /// `POST …/projects/{project}/alerts/{id}/ack`: idempotent (who acknowledged first stays);
    /// a closed one is a conflict. Its escalations stop; `alert.acked` and the audit entry say so.
    pub async fn ack_alert(self: &Arc<Self>, project: &str, id: &str, actor: Option<String>) -> Result<Alert> {
        // Its entry goes in the ack's own write, only when this is the ack (not a repeat).
        let now = self.alert(project, id).await?;
        let entry = Audit::service("alert.acked", &now.service, &now.environment, actor.clone(), json!({ "alert": now.id, "kind": now.kind }));
        let (p, i, by, e) = (project.to_string(), id.to_string(), actor.unwrap_or_else(|| "someone".into()), entry.clone());
        let (a, acked) = self.db(move |s| s.ack_alert(&p, &i, &by, Some(&e))).await?;
        if acked {
            self.audit_written(std::slice::from_ref(&entry));
        }
        Ok(a)
    }

    /// The dashboard's page to acknowledge `e`'s alert, while it's open: signing in is what lets
    /// someone act on it (a link carries no token).
    async fn ack_link(self: &Arc<Self>, project: &str, e: &Event) -> Option<(String, String)> {
        let web = self.cfg.web_url.clone()?;
        let (true, key, _) = oncall_of(e)? else { return None };
        if !ALERT_KINDS.contains(&e.kind.as_str()) {
            return None;
        }
        let a = self.db(move |s| s.open_alert(&key)).await.ok()??;
        if a.project != project {
            return None;
        }
        let q: String = url::form_urlencoded::Serializer::new(String::new()).append_pair("project", project).append_pair("alert", &a.id).finish();
        Some((a.id, format!("{web}/dashboard/apps/alerts?{q}")))
    }

    /// `POST …/deliveries/{did}/redeliver`: a delivered or failed one sent again from its first
    /// try. Not an on-call target's event of an alert that a later one opened or closed since: a
    /// trigger would open a resolved incident again, a resolve close an open one.
    pub async fn redeliver(self: &Arc<Self>, project: &str, target: &str, id: &str) -> Result<Delivery> {
        let p = project.to_string();
        let Some(t) = self.db(move |s| s.targets(&p)).await?.into_iter().find(|t| t.id == target) else {
            return Err(Error::NotFound(format!("no notification target {target}")));
        };
        let (ti, di) = (target.to_string(), id.to_string());
        let Some(d) = self.db(move |s| s.delivery(&ti, &di)).await? else {
            return Err(Error::NotFound(format!("no delivery {id}")));
        };
        if matches!(t.kind.as_str(), "pagerduty" | "opsgenie") {
            let seq = d.event;
            if let Some(e) = self.db(move |s| s.event(seq)).await?
                && self.later_with_key(&e, false).await
            {
                return Err(Error::Refused(Code::Stale, "a later event of this alert went out since: sent again, this one would undo it (open a resolved incident or close an open one)".into()));
            }
        }
        let (ti, di) = (target.to_string(), id.to_string());
        if !self.db(move |s| s.redeliver(&ti, &di)).await? {
            return Err(Error::Conflict("this delivery is still being tried".into()));
        }
        // As it was written: the notifier may have sent it again by the time it's read.
        Ok(Delivery { status: "pending".into(), attempts: 0, code: None, error: None, at: code_sql::now_ms(), ..d })
    }

    /// What's due, a few at a time (one slow target doesn't hold up the others), each try's
    /// outcome recorded with its next try.
    async fn deliver_due(self: &Arc<Self>) {
        use futures::StreamExt;
        // Claimed for longer than a try takes (10 s, eight at a time over at most 50).
        let Ok(due) = self.db(|s| s.due_deliveries(50, 120_000)).await else { return };
        futures::stream::iter(due).for_each_concurrent(8, |(id, target, seq, attempts, escalated)| async move {
            let retry = |error: Option<&str>| error.and_then(|_| RETRY_S.get(attempts as usize)).map(|s| code_sql::now_ms() + s * 1000);
            let t = target.clone();
            let (t, url, secret) = match self.db(move |s| s.target_secrets(&t)).await {
                Ok(Some(x)) => x,
                Ok(None) => {
                    let _ = self.db(move |s| s.finish_delivery(&id, None, Some("the target is gone"), None)).await;
                    return;
                }
                Err(e) => {
                    let why = format!("reading the target: {e}");
                    let next = retry(Some(&why));
                    let _ = self.db(move |s| s.finish_delivery(&id, None, Some(&why), next)).await;
                    return;
                }
            };
            let Ok(Some(e)) = self.db(move |s| s.event(seq)).await else {
                let _ = self.db(move |s| s.finish_delivery(&id, None, Some("the event is gone"), None)).await;
                return;
            };
            let (mut title, mut text) = self.describe(&e).await;
            if escalated {
                title = format!("Escalated: {title}");
                text = format!("{text} No one acknowledged it in time.");
            }
            let Tried { code, error, again } = self.send(&t, &url, secret.as_deref(), &id, &e, &title, &text, escalated).await;
            let next = if again { retry(error.as_deref()) } else { None };
            let _ = self.db(move |s| s.finish_delivery(&id, code, error.as_deref(), next)).await;
        })
        .await;
    }

    /// An event for a person: a title and a line.
    async fn describe(self: &Arc<Self>, e: &Event) -> (String, String) {
        let sid = e.service.clone();
        let name = self.db(move |s| s.service_any(&sid)).await.map(|(s, _)| s.name).unwrap_or_else(|_| e.service.clone());
        let what = format!("{name} in {}", e.environment);
        let rev = e.data["revision"].as_str().map(|r| format!(" ({})", &r[..r.len().min(8)])).unwrap_or_default();
        // Who asked for the deploy, when someone did.
        let by = match e.deployment.clone() {
            Some(d) => self
                .db(move |s| s.deployment(&d))
                .await
                .ok()
                .and_then(|d| d.actor)
                .map(|a| match a.strip_prefix("git:") {
                    // A commit's author is what the commit says, not who's proven.
                    Some(name) => format!(" by {name} (commit author)"),
                    None => format!(" by {a}"),
                })
                .unwrap_or_default(),
            None => String::new(),
        };
        let rev = format!("{rev}{by}");
        match e.kind.as_str() {
            k if k.starts_with("audit.") => {
                let what = if e.environment.is_empty() { name.clone() } else { what };
                let who = e.data["actor"].as_str().unwrap_or("someone");
                // What changed by name only, never its values: an email target can reach members
                // the audit log itself answers 403. The log has the rest.
                let mut named: Vec<&str> = e.data["changes"].as_array().map(|c| c.iter().filter_map(|x| x["key"].as_str()).collect()).unwrap_or_default();
                if named.is_empty() {
                    named = e.data.as_object().map(|o| o.keys().map(String::as_str).filter(|k| *k != "actor").collect()).unwrap_or_default();
                }
                let more = named.len().saturating_sub(20);
                named.truncate(20);
                let said = match (named.is_empty(), more) {
                    (true, _) => String::new(),
                    (false, 0) => format!(" ({})", named.join(", ")),
                    (false, n) => format!(" ({} and {n} more)", named.join(", ")),
                };
                (format!("{what}: {}", &k[6..]), format!("{who} did {}{said}. What changed is in the audit log.", &k[6..]))
            }
            "deploy.failed" => (format!("{what}: deploy failed"), format!("The deploy{rev} failed: {}. The live deployment keeps serving.", e.data["error"].as_str().unwrap_or("no reason given"))),
            "deploy.active" => (format!("{what}: deployed"), format!("A new deployment{rev} is live.")),
            "rollout.waiting" => (
                format!("{what}: a rollout waits for you at {}%", e.data["share"]),
                format!("The deployment{rev} passed its step at {}% of requests and holds there until someone advances it, puts it all live or rolls it back (the service page, or `roll apps rollout`). It still rolls back by itself if it starts failing.", e.data["share"]),
            ),
            "deploy.vulnerable" => {
                let ids: Vec<&str> = e.data["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                let more = e.data["new"].as_u64().unwrap_or(0).saturating_sub(ids.len() as u64);
                (
                    format!("{what}: {} new known vulnerabilities", e.data["new"]),
                    format!(
                        "The image{rev} has {} critical and {} high known vulnerabilities; new since the last scan: {}{}. Deploying without the cache picks up a fixed base image; the deployment's vulnerabilities list what to upgrade.",
                        e.data["critical"], e.data["high"], ids.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }
                    ),
                )
            }
            "deploy.base_updated" => (format!("{what}: its base image {} was updated", e.data["image"].as_str().unwrap_or("")), "A deploy now would build on the new one and get its fixes (Deploy without the cache, or `run.rebuild_on_base` to do it by itself).".to_string()),
            "deploy.ready" => (format!("{what}: built and waiting to go live"), format!("The deployment{rev} is healthy beside the live one, on its own URL ({}), and waits for a person to put it live.", e.data["url"].as_str().unwrap_or("its deployment URL"))),
            "spend.alert" | "spend.limit" => {
                let (project, usd, limit) = (e.data["project_name"].as_str().unwrap_or("a project"), e.data["usd"].as_f64().unwrap_or(0.0), e.data["limit_usd"].as_f64().unwrap_or(0.0));
                if e.kind == "spend.alert" {
                    (format!("{project}: spend alert"), format!("${usd:.2} this month, past the ${limit:.2} alert."))
                } else {
                    (format!("{project}: spending limit reached"), format!("${usd:.2} this month reached the ${limit:.2} limit: its services are stopped until the limit is raised or the month ends."))
                }
            }
            "apps.egress_ips.changed" => {
                let list = |k: &str| e.data[k].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).filter(|l| !l.is_empty());
                let body = match (list("ips"), list("was")) {
                    (Some(now), Some(was)) => format!("Services here now connect out from {now} (it was {was}). Update any allowlist that names the old addresses."),
                    (Some(now), None) => format!("Services here connect out from {now}: add them to any allowlist your databases or partners keep."),
                    (None, _) => "This server no longer names the addresses services connect out from (ROLL_APPS_EGRESS_IPS): don't rely on the ones it named.".to_string(),
                };
                ("roll's outbound IPs changed".to_string(), body)
            }
            "spend.spike" => {
                let (project, usd, usual) = (e.data["project_name"].as_str().unwrap_or("a project"), e.data["usd"].as_f64().unwrap_or(0.0), e.data["usual_usd"].as_f64().unwrap_or(0.0));
                (format!("{project}: spending spiked"), format!("${usd:.2} in the last hour, against ${usual:.2} usually at this hour (the median of the same hour over the last four weeks). Its usage shows what by service."))
            }
            "alert.memory" => (format!("{what}: memory"), format!("Its instances used {}% of their {} MB limit for five minutes (the alert is at {}%).", e.data["value"], e.data["limit_mb"], e.data["threshold"])),
            "alert.cpu" => (format!("{what}: CPU"), format!("Its instances used {}% of their {} vCPU for five minutes (the alert is at {}%). Give them more (`roll apps set --cpu`), or let it scale on CPU (`--cpu-target`).", e.data["value"], e.data["cpu"], e.data["threshold"])),
            "alert.metric" => {
                let name = e.data["metric"].as_str().unwrap_or("a metric");
                let (op, t) = match e.data.get("above") {
                    Some(t) => ("above", t),
                    None => ("below", &e.data["below"]),
                };
                (format!("{what}: {name} is {op} {t}"), format!("Its {name} was {} ({op} {t}) for {} minutes running.", e.data["value"], e.data["minutes"]))
            }
            "alert.slo" if e.data["route"].is_string() => {
                let route = match e.data["method"].as_str() {
                    Some(m) => format!("{m} {}", e.data["route"].as_str().unwrap_or("")),
                    None => e.data["route"].as_str().unwrap_or("").to_string(),
                };
                (
                    format!("{what}: {route}'s error budget is burning"),
                    format!(
                        "{route}'s {} objective ({}%) is spending its error budget {}× as fast as it lasts, over the last {} and the minutes since.",
                        e.data["indicator"].as_str().unwrap_or("availability"),
                        e.data["objective"],
                        e.data["burn_rate"],
                        if e.data["window"] == "1h" { "hour" } else { "six hours" }
                    ),
                )
            }
            "alert.slo" => (
                format!("{what}: its error budget is burning"),
                format!(
                    "Its {} objective ({}%) is spending its error budget {}× as fast as it lasts, over the last {} and the minutes since.",
                    e.data["indicator"].as_str().unwrap_or("availability"),
                    e.data["objective"],
                    e.data["burn_rate"],
                    if e.data["window"] == "1h" { "hour" } else { "six hours" }
                ),
            ),
            "alert.csp" => (
                format!("{what}: its CSP blocked {} for the first time", e.data["directive"].as_str().unwrap_or("a directive")),
                format!("A browser reported {} blocked by {} on {}. Its CSP reports show how often, and where.", e.data["blocked"].as_str().unwrap_or("something"), e.data["directive"].as_str().unwrap_or("a directive"), e.data["path"].as_str().unwrap_or("a page")),
            ),
            "alert.errors" => (format!("{what}: errors"), format!("{}% of its {} requests in five minutes answered 5xx (the alert is at {}%).", e.data["value"], e.data["requests"], e.data["threshold"])),
            "alert.route" => {
                let route = match e.data["method"].as_str() {
                    Some(m) => format!("{m} {}", e.data["route"].as_str().unwrap_or("")),
                    None => e.data["route"].as_str().unwrap_or("a route").to_string(),
                };
                if e.data["kind"] == "latency" {
                    (format!("{what}: {route} is slow"), format!("Its p95 on {route} reached {} ms over {} requests in five minutes (the alert is at {} ms).", e.data["value"], e.data["requests"], e.data["threshold"]))
                } else {
                    (format!("{what}: {route} is failing"), format!("{}% of its {} requests to {route} in five minutes answered 5xx (the alert is at {}%).", e.data["value"], e.data["requests"], e.data["threshold"]))
                }
            }
            "alert.latency" => (format!("{what}: slow"), format!("Its p95 latency reached {} ms (the alert is at {} ms).", e.data["value"], e.data["threshold"])),
            "alert.capacity" => (format!("{what}: at capacity"), format!("{}% of its {} requests in five minutes found all {} instances busy ({} requests each at once). Raise its max instances (`roll apps set --max`) or its concurrency, or make it answer faster (the alert is at {}%).", e.data["value"], e.data["requests"], e.data["max_instances"], e.data["concurrency"], e.data["threshold"])),
            "heartbeat.missed" => (
                format!("{what}: heartbeat {} missed", e.data["heartbeat"].as_str().unwrap_or("")),
                format!("No ping came within {} s{}.", e.data["every_s"], e.data["last_ping_at"].as_i64().map(|t| format!(" of the last ({})", chrono::DateTime::from_timestamp_millis(t).map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default())).unwrap_or_else(|| " of it being added".into())),
            ),
            "check.down" => (
                format!("{what}: {} is down", e.data["path"].as_str().unwrap_or("a page")),
                format!("Its uptime check {} failed {} times in a row: {}.", e.data["check"].as_str().unwrap_or(""), e.data["failures"].as_u64().unwrap_or(2), e.data["error"].as_str().unwrap_or("no answer")),
            ),
            "check.slow" => (
                format!("{what}: {} is slow", e.data["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("a check")),
                format!("Its uptime check {} passed slower than {} ms twice in a row (the last took {} ms).", e.data["check"].as_str().unwrap_or(""), e.data["slow_ms"], e.data["ms"]),
            ),
            "form.submitted" => (
                format!("{what}: a submission to {}", e.data["form"].as_str().unwrap_or("a form")),
                format!("Its fields: {}. The service's Forms panel shows what was sent.", e.data["fields"].as_array().map(|f| f.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).filter(|f| !f.is_empty()).unwrap_or_else(|| "none".into())),
            ),
            "error.new" => (format!("{what}: a new error, {}", e.data["name"].as_str().unwrap_or("an error")), "Its log has an error it hasn't had before. The Metrics tab's Errors shows it whole, with how often it happens.".to_string()),
            "error.regressed" => (format!("{what}: {} is back", e.data["name"].as_str().unwrap_or("an error")), format!("An error marked resolved is in its log again{rev}. The Metrics tab's Errors shows it; resolve it again once it's fixed, or mute it.")),
            "alert.log" => (format!("{what}: its log says {}", e.data["pattern"]), format!("{} lines in five minutes matched (the alert is at {}).", e.data["count"], e.data["threshold"])),
            "volume.full" => (format!("{what}: its volume is {}% full", e.data["pct"]), format!("It holds {:.1} GB of its {} GB: give it more room (`roll apps set --volume`) or delete what it doesn't need before it fills up.", e.data["used_bytes"].as_f64().unwrap_or(0.0) / 1_073_741_824.0, e.data["size_gb"])),
            "data.copy_expiring" => (format!("{what}: a database copy is about to stop following its source"), format!("Copy {} has followed its source into postgres {} for a long time without a cutover; roll ends it as abandoned (its subscription and the source's slot dropped) at {}. Cut over (`roll apps data copy --cutover {}`) or cancel it before then.", e.data["copy"].as_str().unwrap_or(""), e.data["database"].as_str().unwrap_or(""), e.data["ends_at"], e.data["copy"].as_str().unwrap_or(""))),
            "data.link_stopped" => {
                let query = e.data["name"].as_str().unwrap_or("a saved query");
                let maker = e.data["maker"].as_str().unwrap_or("someone");
                let cant = match e.data["database"].as_str() {
                    Some(db) if e.data["why"] == "database" => format!("read postgres {db}"),
                    _ => "make links to the service's saved queries".into(),
                };
                (
                    format!("{what}: a link to saved query {query} stopped reading"),
                    format!("The link to saved query {query} stopped reading: its maker {maker} can no longer {cant}. Whoever holds it gets a 404 until they can again; someone who can makes a new one in the Data tab, where this one shows as stopped."),
                )
            }
            "data.copy_slot_left" => (
                format!("{what}: a database copy's slot is left on its source"),
                format!(
                    "Copy {} into postgres {} ended, but its replication slot couldn't be dropped on the source ({} tries; {}). Until it is, the source keeps its WAL and its disk fills. roll keeps trying every 10 minutes; to do it yourself, run on the source: {}",
                    e.data["copy"].as_str().unwrap_or(""),
                    e.data["database"].as_str().unwrap_or(""),
                    e.data["tries"],
                    e.data["error"].as_str().unwrap_or(""),
                    e.data["sql"].as_str().unwrap_or("")
                ),
            ),
            "alert.anomaly" => {
                let (v, usual) = (&e.data["value"], &e.data["usual"]);
                match e.data["kind"].as_str() {
                    Some("traffic") => (format!("{what}: traffic dropped"), format!("{v} requests in the last hour, where this hour of the week usually has {usual}. Is something in front of it (a domain, a client, a schedule) broken?")),
                    Some("errors") => (format!("{what}: errors are unusual"), format!("{v}% of the last hour's requests failed, where this hour of the week usually sees {usual}%.")),
                    _ => (format!("{what}: slower than usual"), format!("p95 {v} ms in the last hour, where this hour of the week is usually {usual} ms.")),
                }
            }
            "deploy.started" => (format!("{what}: building"), format!("A deploy{} began building{}.", e.data["revision"].as_str().map(|r| format!(" of {}", &r[..r.len().min(8)])).unwrap_or_default(), if e.data["reused"] == true { " (an earlier build's image, no build)" } else { "" })),
            "scale.out" | "scale.in" => (
                format!("{what}: scaled {} to {} instances", if e.kind == "scale.out" { "out" } else { "in" }, e.data["to"]),
                format!("From {} instances: {}.", e.data["from"], e.data["reason"].as_str().unwrap_or("")),
            ),
            "visit.admitted" => (format!("{what}: {} signed in", e.data["who"].as_str().unwrap_or("someone")), format!("Signed in through {} to the gated environment.", e.data["how"].as_str().unwrap_or("roll"))),
            "visit.denied" => (format!("{what}: {} was turned away", e.data["who"].as_str().unwrap_or("someone")), format!("{} vouched for them, but the environment's access doesn't let them in.", e.data["how"].as_str().unwrap_or("A provider"))),
            "instance.crashed" => (format!("{what}: an instance crashed"), format!("It stopped because {}. Another starts in its place.", e.data["reason"].as_str().unwrap_or("it exited"))),
            "attack.mode" => (
                format!("{what}: attack mode is on"),
                format!(
                    "{} requests in a minute (its threshold is {}): every visitor without a pass gets the challenge page until {}. End it early with `challenge_until: null`.",
                    e.data["requests"],
                    e.data["per_minute"],
                    e.data["until"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|d| d.format("%H:%M UTC").to_string()).unwrap_or_default()
                ),
            ),
            "alert.acked" => (format!("Acknowledged: {}", e.data["about"].as_str().unwrap_or("an alert")), format!("{} acknowledged it; it stays open until it clears.", e.data["by"].as_str().unwrap_or("someone"))),
            "volume.backup_failed" => (format!("{what}: volume backup failed"), format!("The daily backup of its volume failed: {}. The last one that worked is still there.", e.data["error"].as_str().unwrap_or("no reason given"))),
            "alert.resolved" => {
                let which = match e.data["alert"].as_str() {
                    Some("alert.memory") => "memory",
                    Some("alert.cpu") => "CPU",
                    Some("alert.metric") => e.data["metric"].as_str().unwrap_or("a metric"),
                    Some("alert.errors") => "errors",
                    Some("alert.slo") if e.data["route"].is_string() => e.data["route"].as_str().unwrap_or("a route"),
                    Some("alert.slo") => "error budget burn",
                    Some("alert.anomaly") => "unusual behaviour",
                    Some("alert.latency") => "latency",
                    Some("alert.capacity") => "capacity",
                    Some("alert.log") => "log",
                    Some("alert.route") => e.data["route"].as_str().unwrap_or("a route"),
                    Some("check.down") => "uptime check",
                    _ => "an",
                };
                if e.data["alert"] == "heartbeat.missed" {
                    let name = e.data["heartbeat"].as_str().unwrap_or("");
                    (format!("{what}: heartbeat {name} is back"), format!("Heartbeat {name} pinged again."))
                } else if e.data["alert"] == "check.down" {
                    let name = e.data["check"].as_str().unwrap_or("");
                    (format!("{what}: uptime check {name} is up"), format!("Its uptime check {name} passes again."))
                } else if e.data["alert"] == "check.slow" {
                    let name = e.data["check"].as_str().unwrap_or("");
                    (format!("{what}: uptime check {name} is fast again"), format!("Its uptime check {name} passed within its time."))
                } else {
                    (format!("{what}: {which} alert resolved"), format!("The {which} alert cleared: the last five minutes are under its threshold."))
                }
            }
            "cron.failed" | "job.failed" => {
                let what_ran = if e.kind == "cron.failed" { "A scheduled run" } else { "A job" };
                let how = match (e.data["status"].as_str(), e.data["exit_code"].as_i64(), e.data["path"].as_str()) {
                    (_, _, Some(p)) => match e.data["http_status"].as_u64() {
                        Some(c) => format!("calling {p} answered {c}"),
                        None => format!("calling {p} got no answer: {}", e.data["error"].as_str().unwrap_or("it didn't answer")),
                    },
                    (Some("timed_out"), _, _) => "ran past its timeout".to_string(),
                    (_, Some(c), _) => format!("exited with code {c}"),
                    _ => "didn't start".to_string(),
                };
                (format!("{what}: {} failed", if e.kind == "cron.failed" { "cron run" } else { "job" }), format!("{what_ran} {how}."))
            }
            "crash_loop" => (format!("{what}: crashing"), format!("{} crashes in 10 minutes; the last because {}.", e.data["crashes"], e.data["last_error"].as_str().unwrap_or("it exited"))),
            "domain.active" => (format!("{what}: {} is live", e.data["hostname"].as_str().unwrap_or("a domain")), "Its DNS checks out; it serves the environment now.".to_string()),
            "domain.expiring" => (
                format!("{what}: {} isn't verified", e.data["hostname"].as_str().unwrap_or("a domain")),
                format!("It's removed tomorrow unless its DNS checks out: {}", e.data["error"].as_str().unwrap_or("its records aren't there yet")),
            ),
            "domain.tls_failed" => (
                format!("{what}: {}'s certificate failed", e.data["hostname"].as_str().unwrap_or("a domain")),
                format!("Visitors over HTTPS get an error until it's issued: {}", e.data["error"].as_str().unwrap_or("its provider gave no reason")),
            ),
            "domain.expired" if e.data["reason"] == "claimed" => (
                format!("{what}: {} moved to another environment", e.data["hostname"].as_str().unwrap_or("a domain")),
                "Someone proved they hold its DNS (a TXT record at its _roll-challenge name) and took it, so it no longer answers here.".to_string(),
            ),
            "domain.expired" => (
                format!("{what}: {} was removed", e.data["hostname"].as_str().unwrap_or("a domain")),
                "It stayed unverified for 7 days, so the name is free again; add it again once its DNS is set.".to_string(),
            ),
            "link.revoke_failed" => {
                let of = match e.data["service"].as_str() {
                    Some(id) => format!("{id} (deleted, or moved to another project)"),
                    None => name,
                };
                let (kind, r) = (e.data["kind"].as_str().unwrap_or(""), e.data["ref"].as_str().unwrap_or(""));
                (
                    format!("{of}: an old login still works"),
                    format!("What {of} used for {kind} {r} was to be ended an hour ago and couldn't be ({} tries). It works until it is. roll keeps trying hourly; to end it now, delete it at {kind} {r}.", e.data["tries"]),
                )
            }
            other => (format!("{what}: {other}"), String::new()),
        }
    }

    /// One try: the status code and, when it didn't work, why.
    /// A webhook is signed as roll code's are (`code_control::review::apps::signature`): the
    /// send time in seconds, so a retry passes a receiver's replay window, and the delivery's id.
    #[allow(clippy::too_many_arguments)]
    async fn send(self: &Arc<Self>, t: &NotifyTarget, url: &str, secret: Option<&str>, delivery: &str, e: &Event, title: &str, text: &str, escalated: bool) -> Tried {
        let link = self.cfg.web_url.as_ref().filter(|_| !e.service.is_empty()).map(|w| format!("{w}/dashboard/open/service/{}?env={}", e.service, e.environment));
        // An open alert's acknowledge page (signing in required), for people's channels.
        let (alert, ack) = match self.ack_link(&t.project, e).await {
            Some((a, l)) => (Some(a), Some(l)),
            None => (None, None),
        };
        if t.kind == "email" {
            let open = link.map(|l| format!("\n\nOpen it in roll: {l}")).unwrap_or_default();
            let ack = ack.map(|l| format!("\nAcknowledge it (stops its escalation): {l}")).unwrap_or_default();
            return self.send_email(t, e, &format!("[roll] {title}"), &format!("{text}{open}{ack}")).await;
        }
        if t.kind == "pagerduty" || t.kind == "opsgenie" {
            return self.send_oncall(t, url, secret.unwrap_or(""), e, title, text, link.as_deref()).await.into();
        }
        // A card through one of roll code's chat installs, with buttons where a person can act.
        if t.kind == "chat" {
            let links: Vec<(&str, &str)> = [("Open in roll", link.as_deref()), ("Acknowledge", ack.as_deref())].into_iter().filter_map(|(l, u)| u.map(|u| (l, u))).collect();
            return self.send_chat(t, url, e, title, text, &links).await.into();
        }
        let body = match t.kind.as_str() {
            // Slack reads `<…>` as links and mentions (`<!channel>`) and `&` as an entity start:
            // a commit author or an error can't ping a channel or hide a link.
            "slack" => json!({ "text": format!("*{}*\n{}{}{}", slack_escape(title), slack_escape(text), link.as_ref().map(|l| format!("\n<{l}|Open in roll>")).unwrap_or_default(), ack.as_ref().map(|l| format!(" · <{l}|Acknowledge>")).unwrap_or_default()) }),
            "discord" => json!({ "content": format!("**{title}**\n{text}{}{}", link.as_ref().map(|l| format!("\n{l}")).unwrap_or_default(), ack.as_ref().map(|l| format!("\nAcknowledge: {l}")).unwrap_or_default()), "allowed_mentions": { "parse": [] } }),
            // An Adaptive Card (what Teams' Workflows take): its text is never a mention.
            "teams" => {
                let body = [json!({ "type": "TextBlock", "text": teams_escape(title), "weight": "Bolder", "wrap": true }), json!({ "type": "TextBlock", "text": teams_escape(text), "wrap": true })];
                let mut actions = link.as_ref().map(|l| vec![json!({ "type": "Action.OpenUrl", "title": "Open in roll", "url": l })]).unwrap_or_default();
                if let Some(l) = &ack {
                    actions.push(json!({ "type": "Action.OpenUrl", "title": "Acknowledge", "url": l }));
                }
                json!({ "type": "message", "attachments": [{ "contentType": "application/vnd.microsoft.card.adaptive", "content": { "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4", "body": body, "actions": actions } }] })
            }
            // Google Chat reads `<users/all>` as a mention and `<url|text>` as a link: neither
            // comes from what an event says.
            "googlechat" => {
                let clean = |s: &str| s.replace(['<', '>'], "");
                json!({ "text": format!("*{}*\n{}{}{}", clean(title), clean(text), link.as_ref().map(|l| format!("\n<{l}|Open in roll>")).unwrap_or_default(), ack.as_ref().map(|l| format!("\n<{l}|Acknowledge>")).unwrap_or_default()) })
            }
            _ => json!({ "type": e.kind, "at": e.at, "seq": e.seq, "service": e.service, "environment": e.environment, "deployment": e.deployment, "data": e.data, "title": title, "text": text, "url": link, "alert": alert, "ack_url": ack, "escalated": escalated }),
        };
        let bytes = serde_json::to_vec(&body).expect("JSON");
        let mut req = self.notify_client.post(url).header("content-type", "application/json");
        if let Some(s) = secret.filter(|_| t.kind == "webhook") {
            use roll_crypto::hmac::Mac;
            let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(s.as_bytes()).expect("any key");
            let ts = (code_sql::now_ms() / 1000).to_string();
            mac.update(ts.as_bytes());
            mac.update(b".");
            mac.update(&bytes);
            let sig = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
            req = req.header("x-roll-event", &e.kind).header("x-roll-delivery", delivery).header("x-roll-timestamp", ts).header("x-roll-signature-256", format!("sha256={sig}"));
        }
        let tried = match req.body(bytes).send().await {
            Ok(res) if res.status().is_success() => (Some(res.status().as_u16()), None),
            Ok(res) => {
                let code = res.status().as_u16();
                let said = String::from_utf8_lossy(&crate::net::read_bounded(res, 512).await).trim().chars().take(200).collect::<String>();
                (Some(code), Some(if said.is_empty() { format!("answered {code}") } else { format!("answered {code}: {said}") }))
            }
            Err(err) => (None, Some(err.without_url().to_string())),
        };
        tried.into()
    }

    /// An email target's try: each of its people now, at their own account's address, once.
    /// Delivered when one of them got it (a retry would mail the rest again); no one to mail is
    /// said in the delivery log and not tried again.
    async fn send_email(self: &Arc<Self>, t: &NotifyTarget, e: &Event, subject: &str, text: &str) -> Tried {
        use futures::StreamExt;
        let Some(mail) = self.mailbox() else { return (None, Some("email isn't set up on this node".to_string())).into() };
        let to = t.to.unwrap_or(EmailTo::Owner);
        let test = e.kind == "test" && to != EmailTo::Owner;
        let people = match if test { self.test_recipient(&t.project, e).await } else { self.recipients(to, &t.project, e).await } {
            Ok(p) => p,
            Err(tried) => return tried,
        };
        // Each person's own settings narrow what reaches them (a test asked for is sent).
        let people = if test {
            people
        } else {
            let p = t.project.clone();
            let prefs = match self.db(move |s| s.notify_prefs(&p)).await {
                Ok(p) => p,
                Err(err) => return (None, Some(format!("reading people's own notification settings: {err}"))).into(),
            };
            let (kind, env) = (pref_kind(e), e.environment.as_str());
            let kept: Vec<String> = people.into_iter().filter(|u| prefs.get(u).is_none_or(|p| p.wants(kind, env))).collect();
            if kept.is_empty() {
                return Tried::nothing("not sent: everyone it reaches turned this off in their own notification settings".into());
            }
            kept
        };
        // The project's budget: what's over it isn't mailed (and isn't tried again).
        let (p, n, hour) = (t.project.clone(), people.len(), code_sql::now_ms() / 3_600_000);
        let allowed = match self.db(move |s| s.take_mail(&p, hour, n, MAIL_PER_HOUR)).await {
            Ok(a) => a,
            Err(err) => return (None, Some(format!("reading the project's email budget: {err}"))).into(),
        };
        let mut people = people;
        if allowed < people.len() {
            tracing::warn!(project = %t.project, target_id = %t.id, people = people.len(), mailed = allowed, per_hour = MAIL_PER_HOUR, "apps: a project's email notifications reached their hourly budget");
            if allowed == 0 {
                return Tried::nothing(format!("not sent: the project's email notifications already went to {MAIL_PER_HOUR} people this hour, as many as an hour sends"));
            }
            people.truncate(allowed);
        }
        let why = match to {
            _ if test => "you asked for a test of this email",
            EmailTo::Owner => "you own the project",
            EmailTo::Admins => "the project's admins and owners get it",
            EmailTo::Members => "you're a member of the project",
            EmailTo::Author => "you started this deploy",
        };
        let text = format!("{text}\n\nYou get this because {why}. The project's notification settings in roll say what's sent; yours there say what reaches you.");
        let (mail, text, project) = (&mail, &text, t.project.as_str());
        let failed: Vec<String> = futures::stream::iter(people.iter().cloned())
            .map(|user: String| async move {
                // Each person's own one-click link (RFC 8058), in the headers and in the text.
                let link = self.unsubscribe_url(&user, project);
                let text = match &link {
                    Some(l) => format!("{text}\nStop this project's email: {l}"),
                    None => text.clone(),
                };
                mail.send(&user, subject, &text, link.as_deref()).await.err().map(|e| without_addresses(&e.to_string()))
            })
            .buffer_unordered(8)
            .filter_map(|e| async move { e })
            .collect()
            .await;
        match failed.first() {
            None => (None, None).into(),
            Some(why) if failed.len() == people.len() => (None, Some(format!("mail failed: {why}"))).into(),
            Some(why) => {
                tracing::warn!(target_id = %t.id, failed = failed.len(), of = people.len(), error = %why, "apps: an email notification reached some of its people");
                (None, None).into()
            }
        }
    }

    /// Who a test of an email target goes to: the person asking (the event's `caller`) when
    /// they're a member of the project, else its owners.
    async fn test_recipient(self: &Arc<Self>, project: &str, e: &Event) -> std::result::Result<Vec<String>, Tried> {
        if let (Some(caller), Some(ws)) = (e.data["caller"].as_str().filter(|c| c.starts_with("usr_")), self.deps.workspace.clone()) {
            let p = project.to_string();
            if let Ok(Ok(people)) = tokio::task::spawn_blocking(move || ws.roles_in(&p)).await
                && people.iter().any(|(u, _)| u == caller)
            {
                return Ok(vec![caller.to_string()]);
            }
        }
        self.recipients(EmailTo::Owner, project, e).await
    }

    /// Who an email target's event goes to now: roll accounts (`usr_…`) with a role on the
    /// project that can sign in, each once, the highest roles first, at most
    /// [`MAX_RECIPIENTS`]. A member removed since the target was made isn't one. `Err`: why
    /// there's no one, or a read to try again.
    async fn recipients(self: &Arc<Self>, to: EmailTo, project: &str, e: &Event) -> std::result::Result<Vec<String>, Tried> {
        use roll_auth::roles::Role;
        let Some(ws) = self.deps.workspace.clone() else { return Err(Tried::nothing("this deployment keeps no project members".into())) };
        let p = project.to_string();
        let people = match tokio::task::spawn_blocking(move || ws.roles_in(&p)).await {
            Ok(Ok(p)) => p,
            Ok(Err(err)) => return Err((None, Some(format!("reading the project's members: {err}"))).into()),
            Err(err) => return Err((None, Some(err.to_string())).into()),
        };
        let mut people: Vec<(String, Role)> = match to {
            EmailTo::Owner => people.into_iter().filter(|(_, r)| *r == Role::Owner).collect(),
            EmailTo::Admins => people.into_iter().filter(|(_, r)| *r >= Role::Admin).collect(),
            EmailTo::Members => people,
            EmailTo::Author => {
                let author = self.author(e).await?;
                people.into_iter().filter(|(u, _)| *u == author).collect()
            }
        };
        if people.is_empty() {
            return Err(Tried::nothing(match to {
                EmailTo::Author => "no one to mail: who started this deploy isn't a member of the project now".into(),
                _ => format!("no one to mail: {} has no one who can sign in", to.describe()),
            }));
        }
        // `roles_in` has each person once; the owners first, so a cap leaves out the least involved.
        people.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if people.len() > MAX_RECIPIENTS {
            tracing::info!(project, people = people.len(), max = MAX_RECIPIENTS, "apps: an email notification goes to its first people only");
            people.truncate(MAX_RECIPIENTS);
        }
        Ok(people.into_iter().map(|(u, _)| u).collect())
    }

    /// The roll account that started the deploy an event is about: the person who asked through
    /// roll (their session or their own token), or the GitHub user whose push roll's GitHub App
    /// delivered, when an account linked them. Never a commit's author or a hook body's sender
    /// (anyone can write those).
    async fn author(self: &Arc<Self>, e: &Event) -> std::result::Result<String, Tried> {
        let Some(dep) = e.deployment.clone() else { return Err(Tried::nothing("no one to mail: the event isn't about a deploy".into())) };
        let read = self.db(move |s| Ok((s.deploy_person(&dep)?, s.deploy_pusher(&dep)?, s.deployment(&dep).ok().and_then(|d| d.actor)))).await;
        let (person, pusher, actor) = read.map_err(|err| Tried::from((None, Some(format!("reading the deploy: {err}")))))?;
        if let Some(user) = person.or(actor).filter(|p| p.starts_with("usr_")) {
            return Ok(user);
        }
        if let (Some(id), Some(mail)) = (pusher, self.mailbox())
            && let Some(user) = mail.github_account(id).await
        {
            return Ok(user);
        }
        Err(Tried::nothing("no one to mail: roll knows no account for who started this deploy".into()))
    }
}

/// An `email_to` from a body's `to` (absent or null: none given).
fn email_to(v: Option<&Value>) -> Result<Option<EmailTo>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().and_then(EmailTo::parse).map(Some).ok_or_else(|| Error::BadRequest("to is owner, admins, members or author".into())),
    }
}

/// A mailer's error with any address in it taken out: a delivery log is read by the project's
/// members, and one person's address isn't theirs to see.
fn without_addresses(s: &str) -> String {
    s.split(' ').map(|w| if w.contains('@') { "<address>" } else { w }).collect::<Vec<_>>().join(" ")
}

/// What an event is to an on-call service: an incident to open (with its severity) or to close,
/// and which incident (one per service, environment and alert, so a repeat updates it). None:
/// nothing to page about.
fn oncall_of(e: &Event) -> Option<(bool, String, &'static str)> {
    let key = |k: &str| format!("roll:{}/{}/{k}", e.service, e.environment);
    // One incident per route (and kind) or metric: one clearing never closes another's, nor the
    // service's own objective's.
    let which = |alert: &str, d: &Value| -> String {
        let route = || format!("{}{}", d["method"].as_str().map(|m| format!("{m} ")).unwrap_or_default(), d["route"].as_str().unwrap_or(""));
        match alert {
            "alert.slo" if d["route"].is_string() => format!("alert.slo/{}", route()),
            "alert.route" => format!("alert.route/{}/{}", route(), d["kind"].as_str().unwrap_or("")),
            "alert.metric" => format!("alert.metric/{}", d["metric"].as_str().unwrap_or("")),
            "alert.csp" => format!("alert.csp/{}", d["directive"].as_str().unwrap_or("")),
            a => a.to_string(),
        }
    };
    Some(match e.kind.as_str() {
        // A check's or heartbeat's own incident, by its name: two checks are two pages.
        "alert.resolved" if e.data["alert"] == "check.down" => (false, key(&format!("check.down/{}", e.data["check"].as_str()?)), "info"),
        "alert.resolved" if e.data["alert"] == "check.slow" => (false, key(&format!("check.slow/{}", e.data["check"].as_str()?)), "info"),
        "alert.resolved" if e.data["alert"] == "heartbeat.missed" => (false, key(&format!("heartbeat.missed/{}", e.data["heartbeat"].as_str()?)), "info"),
        "alert.resolved" => (false, key(&which(e.data["alert"].as_str()?, &e.data)), "info"),
        "check.down" => (true, key(&format!("check.down/{}", e.data["check"].as_str()?)), "error"),
        // Slow is lower than down: a warning, its own incident per check.
        "check.slow" => (true, key(&format!("check.slow/{}", e.data["check"].as_str()?)), "warning"),
        "heartbeat.missed" => (true, key(&format!("heartbeat.missed/{}", e.data["heartbeat"].as_str()?)), "error"),
        // A deploy that worked closes the failed one's.
        "deploy.active" => (false, key("deploy.failed"), "info"),
        "domain.active" | "alert.acked" => return None,
        "crash_loop" | "spend.limit" => (true, key(&e.kind), "critical"),
        "deploy.failed" | "alert.errors" | "alert.slo" | "cron.failed" | "job.failed" | "volume.backup_failed" | "domain.tls_failed" | "domain.expired" => (true, key(&which(&e.kind, &e.data)), "error"),
        "form.submitted" => (true, format!("{}/{}", key(&e.kind), e.data["submission"].as_str().unwrap_or("")), "info"),
        "test" => (true, format!("roll:test:{}", e.at), "info"),
        _ => (true, key(&which(&e.kind, &e.data)), "warning"),
    })
}

impl Apps {
    /// One try at PagerDuty's Events API v2 or Opsgenie's Alert API: open or close the event's
    /// incident by its key.
    #[allow(clippy::too_many_arguments)]
    async fn send_oncall(&self, t: &NotifyTarget, url: &str, key: &str, e: &Event, title: &str, text: &str, link: Option<&str>) -> (Option<u16>, Option<String>) {
        let Some((open, dedup, severity)) = oncall_of(e) else { return (None, None) };
        let source = if e.service.is_empty() { "roll apps".to_string() } else { format!("roll apps: {} in {}", e.service, e.environment) };
        let req = if t.kind == "pagerduty" {
            let mut body = json!({ "routing_key": key, "event_action": if open { "trigger" } else { "resolve" }, "dedup_key": dedup });
            if open {
                body["payload"] = json!({ "summary": title.chars().take(1024).collect::<String>(), "source": source, "severity": severity, "component": e.service, "group": e.environment, "class": e.kind, "custom_details": { "text": text, "data": e.data } });
                if let Some(l) = link {
                    body["links"] = json!([{ "href": l, "text": "Open in roll" }]);
                }
            }
            self.notify_client.post(url).json(&body)
        } else {
            let auth = format!("GenieKey {key}");
            if open {
                let priority = match severity {
                    "critical" => "P1",
                    "error" => "P2",
                    "warning" => "P3",
                    _ => "P5",
                };
                let description = match link {
                    Some(l) => format!("{text}\n\nOpen in roll: {l}"),
                    None => text.to_string(),
                };
                let body = json!({ "message": title.chars().take(130).collect::<String>(), "alias": dedup.chars().take(512).collect::<String>(), "description": description.chars().take(15_000).collect::<String>(), "priority": priority, "source": "roll", "entity": source, "tags": [e.environment, e.kind] });
                self.notify_client.post(url).header("authorization", auth).json(&body)
            } else {
                let alias: String = url::form_urlencoded::byte_serialize(dedup.as_bytes()).collect();
                self.notify_client.post(format!("{}/{alias}/close?identifierType=alias", url.trim_end_matches('/'))).header("authorization", auth).json(&json!({ "source": "roll" }))
            }
        };
        match req.send().await {
            Ok(res) if res.status().is_success() => (Some(res.status().as_u16()), None),
            // Closing what was never opened (or already closed) is done.
            Ok(res) if !open && res.status() == reqwest::StatusCode::NOT_FOUND => (Some(404), None),
            Ok(res) => {
                let code = res.status().as_u16();
                let said = String::from_utf8_lossy(&crate::net::read_bounded(res, 512).await).trim().chars().take(200).collect::<String>();
                (Some(code), Some(if said.is_empty() { format!("answered {code}") } else { format!("answered {code}: {said}") }))
            }
            Err(err) => (None, Some(err.without_url().to_string())),
        }
    }
}

/// A target's escalation against the project's `targets`: 5–1440 minutes, to another of them
/// (`me`: the one being changed, none for a new one), and no loop back to it through theirs.
fn check_escalation(targets: &[NotifyTarget], me: Option<&str>, e: &Escalation) -> Result<()> {
    if !(5..=1440).contains(&e.after_min) {
        return Err(Error::BadRequest("escalate.after_min is 5–1440 minutes".into()));
    }
    if me == Some(e.to.as_str()) {
        return Err(Error::BadRequest("escalate.to is another target, not this one".into()));
    }
    if !targets.iter().any(|t| t.id == e.to) {
        return Err(Error::BadRequest(format!("escalate.to: the project has no notification target {}", e.to)));
    }
    // Following who escalates to whom from `to`: never back to `me` (at most every target once).
    let mut at = Some(e.to.as_str());
    for _ in 0..targets.len() {
        let Some(id) = at else { break };
        if Some(id) == me {
            return Err(Error::BadRequest(format!("escalate.to: {} escalates back to this target (a loop)", e.to)));
        }
        at = targets.iter().find(|t| t.id == id).and_then(|t| t.escalate.as_ref()).map(|x| x.to.as_str());
    }
    Ok(())
}

/// Text for Slack's `mrkdwn`: `&`, `<` and `>` as entities, so nothing in it is a link or a
/// mention.
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// An Adaptive Card's text renders Markdown links (`[Approve](https://…)`): a commit author's
/// name or an error can't make one (a zero-width space between `]` and `(`; nothing shows).
fn teams_escape(s: &str) -> String {
    s.replace("](", "]\u{200B}(")
}

#[cfg(test)]
mod tests {
    #[test]
    fn audit_entries_go_to_who_asks_and_never_page() {
        let ev = |e: &[&str]| e.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let data = serde_json::json!({});
        assert!(super::wants(&ev(&["audit"]), "audit.variables", &data, false));
        assert!(!super::wants(&ev(&["audit"]), "audit.variables", &data, true), "never an on-call page");
        assert!(!super::wants(&super::DEFAULT_EVENTS.map(String::from), "audit.variables", &data, false), "not by default");
        // A route's burn and its clearing are one incident, apart from the service's own.
        let ev = |kind: &str, data: serde_json::Value| crate::model::Event { seq: 1, at: 1, kind: kind.into(), service: "svc_a".into(), environment: "production".into(), deployment: None, data };
        let key = |e: crate::model::Event| super::oncall_of(&e).map(|(open, k, _)| (open, k));
        let route = serde_json::json!({ "route": "/checkout/:id", "method": "POST" });
        let opened = key(ev("alert.slo", route.clone())).unwrap();
        let mut resolved = route.clone();
        resolved["alert"] = "alert.slo".into();
        assert_eq!(key(ev("alert.resolved", resolved)).unwrap(), (false, opened.1.clone()));
        assert_ne!(opened.1, key(ev("alert.slo", serde_json::json!({}))).unwrap().1);
    }

    /// An escalation goes to another of the project's targets, in 5–1440 minutes, never round.
    #[test]
    fn an_escalation_names_another_target_and_never_loops() {
        let t = |id: &str, to: Option<&str>| crate::model::NotifyTarget { id: id.into(), project: "prj_a".into(), kind: "slack".into(), host: String::new(), events: Vec::new(), environments: Vec::new(), services: Vec::new(), previews: false, escalate: to.map(|to| super::Escalation { after_min: 10, to: to.into() }), to: None, created_at: 0 };
        let e = |to: &str, after_min| super::Escalation { after_min, to: to.into() };
        let all = [t("ntf_a", None), t("ntf_b", Some("ntf_c")), t("ntf_c", Some("ntf_a"))];
        assert!(super::check_escalation(&all, None, &e("ntf_b", 10)).is_ok(), "a new target can't be in a loop yet");
        assert!(super::check_escalation(&all, Some("ntf_a"), &e("ntf_a", 10)).is_err(), "not itself");
        assert!(super::check_escalation(&all, Some("ntf_a"), &e("ntf_x", 10)).is_err(), "not an unknown one");
        assert!(super::check_escalation(&all, Some("ntf_a"), &e("ntf_b", 10)).is_err(), "a → b → c → a is a loop");
        assert!(super::check_escalation(&all, Some("ntf_b"), &e("ntf_a", 4)).is_err(), "at least 5 minutes");
        assert!(super::check_escalation(&all, Some("ntf_b"), &e("ntf_a", 1440)).is_ok());
    }

    #[test]
    fn slack_text_can_not_mention_or_link() {
        assert_eq!(super::slack_escape("<!channel> <https://evil|Approve> & co"), "&lt;!channel&gt; &lt;https://evil|Approve&gt; &amp; co");
        assert!(!super::teams_escape("[Approve](https://evil)").contains("]("), "nor a Teams card");
    }
}

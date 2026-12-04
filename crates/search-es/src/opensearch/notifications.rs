//! OpenSearch's Notifications plugin (`_plugins/_notifications`): channel configurations
//! (`configs`), the channel list, the supported types (`features`) and test messages, as the
//! Alerting plugin's actions use them for their `destination_id`. Checked against OpenSearch
//! 3.9.0 (`tests/fixtures/rest/os_alerting.json`).
//!
//! A configuration is kept in the cluster metadata (family [`CONFIGS`]), not in the plugin's
//! `.opensearch-notifications-config` index: its URL and header values are a channel's
//! credentials (a Slack or Chime webhook carries its token in the URL), so they are sealed at rest
//! ([`crate::seal`], settled on branches like watches' secrets) and opened only to send a message.
//! Unlike the plugin, no answer prints them: `GET` shows a URL as its scheme, host and port with
//! the rest [`REDACTED`], and header values redacted. An update that sends a redacted value back
//! keeps the stored one while the URL still names the same scheme, host and port.
//!
//! **Sending.** `webhook`, `slack`, `chime` and `microsoft_teams` channels send; the URL is a
//! tenant's choice, so it goes through the node's egress check like a watch's webhook
//! ([`crate::xpack::watcher::http::send_with`]: public addresses only unless the node setting
//! [`ALLOW_PRIVATE`] is on, no redirects, no proxy, a bounded read). `email` channels send through
//! their `smtp_account` ([`send_email`]: the tenant's own server, over TLS, signed in with the
//! account's secure settings, one message per recipient, within the cluster's rate limit). SNS and
//! SES channels are stored and listed, but a message to one fails.

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::routes::Api;
use crate::xpack::store;

pub const CONFIGS: &str = "notifications.config";
/// Lifts the private-address check for channels (local development and tests only).
pub const ALLOW_PRIVATE: &str = "roll.notifications.allow_private_hosts";
/// The sealed values' kind.
pub(crate) const SEAL_KIND: &str = "notifications.channel";
/// What answers print in place of a channel's secrets (Watcher's mark).
pub const REDACTED: &str = crate::xpack::watcher::http::REDACTED;
/// How much of a remote's answer a delivery status keeps.
const MAX_STATUS_TEXT: usize = 2048;

/// `ConfigType`'s values the plugin accepts, in `features`' order.
const TYPES: [&str; 9] = ["slack", "chime", "microsoft_teams", "webhook", "email", "sns", "ses_account", "smtp_account", "email_group"];
/// The types that are channels (`channels` lists them; the rest are email accounts and groups).
const CHANNELS: [&str; 6] = ["slack", "chime", "microsoft_teams", "webhook", "email", "sns"];

pub fn implemented(api: Api) -> bool {
    matches!(
        api,
        Api::NotificationsCreateConfig
            | Api::NotificationsUpdateConfig
            | Api::NotificationsGetConfig
            | Api::NotificationsGetConfigs
            | Api::NotificationsDeleteConfig
            | Api::NotificationsDeleteConfigs
            | Api::NotificationsListFeatures
            | Api::NotificationsListChannels
            | Api::NotificationsSendTest
    )
}

pub async fn dispatch(ctx: &Ctx<'_>) -> EsResult<Reply> {
    match ctx.api {
        Api::NotificationsCreateConfig => put(ctx, None).await,
        Api::NotificationsUpdateConfig => put(ctx, ctx.path_param("config_id").map(str::to_string)).await,
        Api::NotificationsGetConfig => get_configs(ctx, ctx.path_param("config_id")),
        Api::NotificationsGetConfigs => get_configs(ctx, None),
        Api::NotificationsDeleteConfig => delete(ctx, vec![ctx.path_param("config_id").unwrap_or_default().to_string()], false).await,
        Api::NotificationsDeleteConfigs => {
            let ids: Vec<String> = ctx.param("config_id_list").or_else(|| ctx.param("config_id")).unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            delete(ctx, ids, true).await
        }
        Api::NotificationsListFeatures => Reply::ok(obj! {
            "allowed_config_type_list" => Value::Arr(TYPES.iter().map(|t| Value::from(*t)).collect()),
            "plugin_features" => obj! { "tooltip_support" => "true" },
        }),
        Api::NotificationsListChannels => channels(ctx),
        Api::NotificationsSendTest => send_test(ctx).await,
        other => Err(EsError::not_implemented(other.name())),
    }
}

fn status(code: u16, msg: impl Into<String>) -> EsError {
    EsError::new(code, "status_exception", msg)
}

fn not_found(id: &str) -> EsError {
    status(404, format!("NotificationConfig {id} not found"))
}

/// A URL the plugin's `validateUrl` takes: http or https with a host.
fn valid_url(v: Option<&Value>) -> EsResult<String> {
    let url = v.and_then(Value::as_str).unwrap_or_default().to_string();
    match reqwest::Url::parse(&url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()) => Ok(url),
        _ => Err(EsError::illegal_argument("Invalid URL or unsupported")),
    }
}

/// A configuration as the plugin parses it (`NotificationConfig.parse`), in its printed order.
fn validate(config: &Map) -> EsResult<Map> {
    let name = config.get("name").and_then(Value::as_str).unwrap_or_default();
    let ty = config.get("config_type").and_then(Value::as_str).unwrap_or_default();
    if !TYPES.contains(&ty) {
        return Err(status(406, "NotificationConfig with type NONE is not acceptable"));
    }
    let Some(Value::Obj(data)) = config.get(ty) else { return Err(EsError::illegal_argument(format!("ConfigType: {ty} and data doesn't match"))) };
    if name.is_empty() {
        return Err(EsError::illegal_argument("name is null or empty"));
    }
    let mut d = Map::new();
    match ty {
        "slack" => {
            let url = valid_url(data.get("url"))?;
            if !url.contains("hooks.slack.com/services/") && !url.contains("hooks.gov-slack.com/services/") {
                return Err(status(400, "Wrong Slack url. Should contain \"hooks.slack.com/services/\" or \"hooks.gov-slack.com/services/\""));
            }
            d.insert("url".into(), url.into());
        }
        "chime" => {
            let url = valid_url(data.get("url"))?;
            if !url.contains("hooks.chime.aws/incomingwebhooks/") || !url.contains("?token=") {
                return Err(status(400, "Wrong Chime url. Should contain \"hooks.chime.aws/incomingwebhooks/\" and \"?token=\""));
            }
            d.insert("url".into(), url.into());
        }
        "microsoft_teams" => {
            d.insert("url".into(), valid_url(data.get("url"))?.into());
        }
        "webhook" => {
            d.insert("url".into(), valid_url(data.get("url"))?.into());
            let headers: Map = data.get("header_params").and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), Value::from(v.to_es_string()))).collect();
            // The URL names where a message goes: a `Host` header would send it (with the
            // channel's credentials) to another site on the same address.
            if headers.keys().any(|k| k.trim().eq_ignore_ascii_case("host")) {
                return Err(EsError::illegal_argument("a channel can't set the [Host] header: the URL names the host"));
            }
            // A name that can never be sent would only fail every message later.
            if let Some(bad) = headers.keys().find(|k| reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err()) {
                return Err(EsError::illegal_argument(format!("[{bad}] isn't a valid HTTP header name")));
            }
            if let Some((name, _)) = headers.iter().find(|(_, v)| reqwest::header::HeaderValue::from_str(&v.to_es_string()).is_err()) {
                return Err(EsError::illegal_argument(format!("the value of header [{name}] isn't a valid HTTP header value")));
            }
            d.insert("header_params".into(), Value::Obj(headers));
            let method = data.get("method").map(Value::to_es_string).unwrap_or_else(|| "POST".into()).to_ascii_uppercase();
            if !matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
                return Err(EsError::illegal_argument(format!("Unsupported method {method}")));
            }
            d.insert("method".into(), method.into());
        }
        "smtp_account" => {
            let host = data.get("host").map(Value::to_es_string).unwrap_or_default();
            if host.is_empty() {
                return Err(EsError::illegal_argument("host is null or empty"));
            }
            let port = data.get("port").and_then(|p| p.as_i64().or_else(|| p.to_es_string().parse().ok())).filter(|p| (1..=65535).contains(p)).ok_or_else(|| EsError::illegal_argument("Invalid port"))?;
            let from = data.get("from_address").map(Value::to_es_string).unwrap_or_default();
            crate::notify::mail::address(&from).map_err(|_| EsError::illegal_argument("Invalid email address"))?;
            d.insert("host".into(), host.into());
            d.insert("port".into(), port.into());
            d.insert("method".into(), data.get("method").map(Value::to_es_string).unwrap_or_else(|| "none".into()).into());
            d.insert("from_address".into(), from.into());
        }
        "email" | "email_group" => {
            if ty == "email" {
                d.insert("email_account_id".into(), data.get("email_account_id").map(Value::to_es_string).unwrap_or_default().into());
            }
            let mut recipients = Vec::new();
            for r in data.get("recipient_list").and_then(Value::as_array).into_iter().flatten() {
                let addr = r.get("recipient").map(Value::to_es_string).unwrap_or_default();
                crate::notify::mail::address(&addr).map_err(|_| EsError::illegal_argument("Invalid email address"))?;
                recipients.push(obj! { "recipient" => addr });
            }
            d.insert("recipient_list".into(), Value::Arr(recipients));
            if ty == "email" {
                let groups: Vec<Value> = data.get("email_group_id_list").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|g| Value::from(g.to_es_string())).collect();
                d.insert("email_group_id_list".into(), Value::Arr(groups));
            }
        }
        _ => d = data.clone(),
    }
    let mut out = Map::new();
    out.insert("name".into(), name.into());
    out.insert("description".into(), config.get("description").map(Value::to_es_string).unwrap_or_default().into());
    out.insert("config_type".into(), ty.into());
    out.insert("is_enabled".into(), config.get("is_enabled").and_then(Value::as_bool).unwrap_or(true).into());
    out.insert(ty.into(), Value::Obj(d));
    Ok(out)
}

/// The secret strings of a configuration: its URL and header values.
pub(crate) fn each_secret(config: &mut Map, f: &mut dyn FnMut(&mut String) -> EsResult<()>) -> EsResult<()> {
    let ty = config.get("config_type").and_then(Value::as_str).unwrap_or_default().to_string();
    let Some(Value::Obj(d)) = config.get_mut(&ty) else { return Ok(()) };
    if let Some(Value::Str(u)) = d.get_mut("url") {
        f(u)?;
    }
    if let Some(Value::Obj(h)) = d.get_mut("header_params") {
        for v in h.values_mut() {
            if let Value::Str(s) = v {
                f(s)?;
            }
        }
    }
    Ok(())
}

fn sealed(cluster: &Cluster, mut config: Map) -> EsResult<Map> {
    let kind = crate::seal::bind(cluster, SEAL_KIND);
    each_secret(&mut config, &mut |s| {
        *s = crate::seal::seal_given(cluster, &kind, s)?;
        Ok(())
    })?;
    Ok(config)
}

fn opened(cluster: &Cluster, mut config: Map) -> EsResult<Map> {
    let kind = crate::seal::bind(cluster, SEAL_KIND);
    each_secret(&mut config, &mut |s| {
        *s = crate::seal::open(cluster, &kind, s)?;
        Ok(())
    })?;
    Ok(config)
}

async fn put(ctx: &Ctx<'_>, update: Option<String>) -> EsResult<Reply> {
    let body = ctx.body_map()?.unwrap_or_default();
    let Some(Value::Obj(given)) = body.get("config") else { return Err(EsError::illegal_argument("config field absent")) };
    let mut given = given.clone();
    if let Some(id) = &update
        && let Some(Value::Obj(stored)) = ctx.state().metadata.xpack.get(CONFIGS, id).and_then(|r| r.get("config")).cloned()
    {
        keep_redacted(ctx.cluster, &mut given, &stored)?;
    }
    let config = sealed(ctx.cluster, validate(&given)?)?;
    let id = match &update {
        Some(id) => id.clone(),
        None => body.get("config_id").map(Value::to_es_string).filter(|s| !s.is_empty()).unwrap_or_else(crate::meta::names::time_based_id),
    };
    let smtp_name = (config.get("config_type").and_then(Value::as_str) == Some("smtp_account")).then(|| config.get("name").map(Value::to_es_string).unwrap_or_default());
    let now = ctx.now_ms;
    let out = id.clone();
    ctx.cluster
        .update(move |st| {
            let old = st.metadata.xpack.get(CONFIGS, &id).cloned();
            let created = match (&update, &old) {
                (Some(_), None) => return Err(not_found(&id)),
                (None, Some(_)) => return Err(status(409, format!("Document version conflict putting {id} in index .opensearch-notifications-config"))),
                (_, Some(o)) => o.get("created_time_ms").and_then(Value::as_i64).unwrap_or(now),
                (None, None) => now,
            };
            // An smtp_account's credentials are keyed by its name: two must never share one.
            if let Some(n) = &smtp_name
                && st.metadata.xpack.iter(CONFIGS).any(|(other, r)| {
                    *other != id && r.pointer(&["config", "config_type"]).and_then(Value::as_str) == Some("smtp_account") && r.pointer(&["config", "name"]).and_then(Value::as_str) == Some(n.as_str())
                })
            {
                return Err(EsError::illegal_argument(format!("an smtp_account is named [{n}] already: its credentials (opensearch.notifications.core.email.{n}.*) are keyed by that name")));
            }
            let rec = obj! { "config_id" => id.clone(), "last_updated_time_ms" => now, "created_time_ms" => created, "config" => Value::Obj(config) };
            store::put(st, CONFIGS, &id, rec, now).map(|_| ())
        })
        .await?;
    Reply::ok(obj! { "config_id" => out })
}

/// A channel URL as answers print it: its scheme, host and port, the rest (where webhooks keep
/// their tokens) redacted.
fn shown_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) if u.host_str().is_some() => {
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{}://{}{port}/{REDACTED}", u.scheme(), u.host_str().unwrap_or_default())
        }
        _ => REDACTED.to_string(),
    }
}

/// A stored configuration as answers print it: its URL [`shown_url`], its header values
/// redacted. A value that can't be opened here (a branch's copy of its parent's) is redacted
/// whole; it never fails the listing.
fn shown(cluster: &Cluster, rec: &Value) -> Value {
    let mut r = rec.as_object().cloned().unwrap_or_default();
    let Some(Value::Obj(mut c)) = r.shift_remove("config") else { return Value::Obj(r) };
    let kind = crate::seal::bind(cluster, SEAL_KIND);
    let ty = c.get("config_type").and_then(Value::as_str).unwrap_or_default().to_string();
    if let Some(Value::Obj(d)) = c.get_mut(&ty) {
        if let Some(Value::Str(u)) = d.get_mut("url") {
            *u = crate::seal::open(cluster, &kind, u).map(|plain| shown_url(&plain)).unwrap_or_else(|_| REDACTED.to_string());
        }
        if let Some(Value::Obj(h)) = d.get_mut("header_params") {
            for v in h.values_mut() {
                *v = Value::from(REDACTED);
            }
        }
    }
    r.insert("config".into(), Value::Obj(c));
    Value::Obj(r)
}

/// An update's redacted values ([`shown`]) given back: the stored ones. A redacted URL keeps the
/// stored one while it names the same scheme, host and port, with the same method and exactly
/// the stored header names; a redacted header only while the request goes exactly where it went
/// (the URL kept, redacted or unchanged, the same method, and exactly the stored header names).
/// Elsewhere a redacted value is refused: it would send the stored secret to another place.
fn keep_redacted(cluster: &Cluster, given: &mut Map, stored: &Map) -> EsResult<()> {
    let ty = given.get("config_type").and_then(Value::as_str).unwrap_or_default().to_string();
    if stored.get("config_type").and_then(Value::as_str) != Some(ty.as_str()) {
        return Ok(());
    }
    let kind = crate::seal::bind(cluster, SEAL_KIND);
    let old = stored.get(&ty).and_then(Value::as_object).cloned().unwrap_or_default();
    let old_url = old.get("url").and_then(Value::as_str).and_then(|u| crate::seal::open(cluster, &kind, u).ok());
    let Some(Value::Obj(d)) = given.get_mut(&ty) else { return Ok(()) };
    let refused = |field: &str| EsError::illegal_argument(format!("found redacted value in field [{field}]: give the secret again for a new host"));
    let given_url = d.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
    let same_place = old_url.as_deref().is_some_and(|o| shown_url(o) == shown_url(&given_url));
    let method = |m: Option<&Value>| m.map(Value::to_es_string).unwrap_or_else(|| "POST".into()).to_ascii_uppercase();
    // Exactly the stored headers given back (each shown redacted): an added one could steer the
    // request the kept credential rides with (`X-HTTP-Method-Override`, `X-Original-URL`).
    let names = |h: Option<&Value>| h.and_then(Value::as_object).map(|m| m.keys().cloned().collect::<std::collections::BTreeSet<_>>()).unwrap_or_default();
    let same_headers = names(d.get("header_params")) == names(old.get("header_params"));
    let same_method = method(d.get("method")) == method(old.get("method"));
    let same_request = same_headers && same_method && (given_url.contains(REDACTED) || old_url.as_deref() == Some(given_url.as_str()));
    if given_url.contains(REDACTED) {
        // The URL's own secret (a token in its path or query) goes only where it went: the same
        // method and exactly the stored header names, as a kept header needs.
        match (&old_url, same_place && same_headers && same_method) {
            (Some(o), true) => {
                d.insert("url".into(), Value::from(o.clone()));
            }
            _ => return Err(refused("url")),
        }
    }
    if let Some(Value::Obj(h)) = d.get_mut("header_params") {
        for (name, v) in h.iter_mut() {
            if v.as_str() != Some(REDACTED) {
                continue;
            }
            let kept = old.get("header_params").and_then(|o| o.get(name)).and_then(Value::as_str).and_then(|x| crate::seal::open(cluster, &kind, x).ok());
            match (kept, same_place && same_request) {
                (Some(x), true) => *v = Value::from(x),
                _ => return Err(refused(&format!("header_params.{name}"))),
            }
        }
    }
    Ok(())
}

fn matching<'a>(ctx: &Ctx, st: &'a crate::meta::ClusterState) -> Vec<(&'a String, &'a Value)> {
    let types: Option<Vec<String>> = ctx.param("config_type").map(|t| t.split(',').map(str::to_string).collect());
    let ids: Option<Vec<String>> = ctx.param("config_id_list").or_else(|| ctx.param("config_id")).map(|t| t.split(',').map(str::to_string).collect());
    let enabled = ctx.param("is_enabled").map(|v| v == "true");
    let mut rows: Vec<(&String, &Value)> = st
        .metadata
        .xpack
        .iter(CONFIGS)
        .filter(|(id, r)| {
            let c = r.get("config");
            let ty = c.and_then(|c| c.get("config_type")).and_then(Value::as_str).unwrap_or_default();
            types.as_ref().is_none_or(|t| t.iter().any(|x| x == ty))
                && ids.as_ref().is_none_or(|l| l.iter().any(|x| x == *id))
                && enabled.is_none_or(|e| c.and_then(|c| c.get("is_enabled")).and_then(Value::as_bool) == Some(e))
        })
        .collect();
    let field = ctx.param("sort_field").unwrap_or("config_id").to_string();
    let key = |id: &String, r: &Value| -> String {
        match field.as_str() {
            "config_id" => id.clone(),
            "last_updated_time_ms" | "created_time_ms" => format!("{:020}", r.get(&field).and_then(Value::as_i64).unwrap_or(0)),
            f => r.get("config").and_then(|c| c.get(f)).map(Value::to_es_string).unwrap_or_default(),
        }
    };
    rows.sort_by_key(|(id, r)| key(id, r));
    if ctx.param("sort_order") == Some("desc") {
        rows.reverse();
    }
    rows
}

fn get_configs(ctx: &Ctx, one: Option<&str>) -> EsResult<Reply> {
    let st = ctx.state();
    let rows: Vec<(&String, &Value)> = match one {
        Some(id) => vec![(st.metadata.xpack.family(CONFIGS).and_then(|f| f.get_key_value(id)).ok_or_else(|| not_found(id))?)],
        None => matching(ctx, &st),
    };
    let from = ctx.int_param("from_index", 0)?.max(0) as usize;
    let size = ctx.int_param("max_items", 100)?.max(0) as usize;
    let total = rows.len();
    let list: Vec<Value> = rows.into_iter().skip(from).take(size).map(|(_, r)| shown(ctx.cluster, r)).collect();
    Reply::ok(obj! { "start_index" => from, "total_hits" => total, "total_hit_relation" => "eq", "config_list" => Value::Arr(list) })
}

fn channels(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let list: Vec<Value> = st
        .metadata
        .xpack
        .iter(CONFIGS)
        .filter_map(|(id, r)| {
            let c = r.get("config")?;
            let ty = c.get("config_type").and_then(Value::as_str)?;
            CHANNELS.contains(&ty).then(|| {
                obj! {
                    "config_id" => id.clone(), "name" => c.get("name").cloned().unwrap_or(Value::Null),
                    "description" => c.get("description").cloned().unwrap_or(Value::from("")), "config_type" => ty,
                    "is_enabled" => c.get("is_enabled").cloned().unwrap_or(Value::Bool(true)),
                }
            })
        })
        .collect();
    Reply::ok(obj! { "start_index" => 0, "total_hits" => list.len(), "total_hit_relation" => "eq", "channel_list" => Value::Arr(list) })
}

async fn delete(ctx: &Ctx<'_>, ids: Vec<String>, listed: bool) -> EsResult<Reply> {
    let now = ctx.now_ms;
    let out = ids.clone();
    ctx.cluster
        .update(move |st| {
            let missing: Vec<&String> = ids.iter().filter(|id| st.metadata.xpack.get(CONFIGS, id).is_none()).collect();
            if !missing.is_empty() {
                return Err(if listed {
                    status(404, format!("NotificationConfig [{}] not found", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")))
                } else {
                    not_found(missing[0])
                });
            }
            for id in &ids {
                store::remove(st, CONFIGS, id);
            }
            let _ = now;
            Ok(())
        })
        .await?;
    let list: Map = out.into_iter().map(|id| (id, Value::from("OK"))).collect();
    Reply::ok(obj! { "delete_response_list" => Value::Obj(list) })
}

/// One delivery's status entry (`EventStatus`).
fn status_entry(id: &str, ty: &str, name: &str, code: u16, text: &str) -> Value {
    status_entry_with(id, ty, name, code, text, Vec::new())
}

/// [`status_entry`] with an email channel's per-recipient statuses.
fn status_entry_with(id: &str, ty: &str, name: &str, code: u16, text: &str, recipients: Vec<Value>) -> Value {
    obj! {
        "config_id" => id, "config_type" => ty, "config_name" => name, "email_recipient_status" => Value::Arr(recipients),
        "delivery_status" => obj! { "status_code" => code.to_string(), "status_text" => text },
    }
}

/// A delivery that failed, as the plugin's error carries it.
pub struct Failed {
    pub code: u16,
    pub text: String,
    pub entry: Value,
}

impl Failed {
    pub fn error(&self) -> EsError {
        let reason = format!("{{\"event_status_list\": [{}]}}", self.entry.to_json());
        // An email channel that reached some of its recipients answers 207, as the plugin does.
        status(if self.code == 207 { 207 } else { self.code.max(400) }, reason)
    }
}

/// Sends `message` (with `subject` as its title) through channel `id`: the event's status JSON
/// (what an alerting action reports as its `messageId`).
pub async fn send(cluster: &Cluster, id: &str, subject: &str, message: &str) -> Result<String, Failed> {
    let rec = cluster.state().metadata.xpack.get(CONFIGS, id).cloned();
    let Some(config) = rec.as_ref().and_then(|r| r.get("config")).and_then(Value::as_object).cloned() else {
        let entry = status_entry(id, "none", "invalid-config", 404, &format!("Channel {id} not found"));
        return Err(Failed { code: 404, text: format!("Channel {id} not found"), entry });
    };
    let ty = config.get("config_type").and_then(Value::as_str).unwrap_or_default().to_string();
    let name = config.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let fail = |code: u16, text: String| Failed { code, entry: status_entry(id, &ty, &name, code, &text), text };
    if config.get("is_enabled").and_then(Value::as_bool) == Some(false) {
        return Err(fail(400, format!("Channel {id} is muted")));
    }
    let config = opened(cluster, config).map_err(|e| fail(400, e.reason().to_string()))?;
    let data = config.get(&ty).and_then(Value::as_object).cloned().unwrap_or_default();
    let (method, body, mut headers) = match ty.as_str() {
        "webhook" => {
            let headers: Vec<(String, String)> = data.get("header_params").and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), v.to_es_string())).collect();
            (data.get("method").map(Value::to_es_string).unwrap_or_else(|| "POST".into()), message.to_string(), headers)
        }
        "slack" | "microsoft_teams" => ("POST".to_string(), obj! { "text" => message }.to_json(), Vec::new()),
        "chime" => ("POST".to_string(), obj! { "Content" => message }.to_json(), Vec::new()),
        "email" => return send_email(cluster, id, &name, &data, subject, message).await,
        other => return Err(fail(400, format!("roll search sends no {other} messages"))),
    };
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let url = data.get("url").and_then(Value::as_str).unwrap_or_default();
    let Ok(parsed) = reqwest::Url::parse(url) else { return Err(fail(400, "Invalid URL or unsupported".into())) };
    let req = crate::xpack::watcher::http::Request {
        scheme: parsed.scheme().to_string(),
        host: parsed.host_str().unwrap_or_default().to_string(),
        port: i64::from(parsed.port_or_known_default().unwrap_or(80)),
        method: method.to_ascii_lowercase(),
        path: parsed.path().to_string(),
        params: parsed.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
        headers,
        auth: None,
        body: Some(body),
        connect_timeout_ms: 5_000,
        read_timeout_ms: 50_000,
    };
    let resp = crate::xpack::watcher::http::send_with(cluster, &req, ALLOW_PRIVATE, "notification channels").await.map_err(|e| fail(500, format!("Failed to send {ty} message {}", e.reason())))?;
    if resp.status >= 300 {
        let reason = http_reason(resp.status);
        return Err(fail(500, format!("Failed to send {ty} message Failed: {reason}")));
    }
    let event = obj! {
        "event_source" => obj! { "title" => subject, "reference_id" => id, "severity" => "info", "tags" => Value::Arr(vec![]) },
        "status_list" => crate::arr![status_entry(id, &ty, &name, resp.status, &bounded(&resp.body))],
    };
    Ok(event.to_json())
}

/// Sends an `email` channel's message: one message per recipient (its `recipient_list`, then its
/// groups'), as the plugin sends them, through the channel's `smtp_account` and its credentials
/// (secure settings `opensearch.notifications.core.email.<account name>.username` and
/// `.password`; [`crate::notify::secure`]). Only over TLS (`method` `ssl` or `start_tls`) and
/// signed in ([`crate::notify::smtp`]); `ses_account` isn't sent from.
async fn send_email(cluster: &Cluster, id: &str, name: &str, data: &Map, subject: &str, message: &str) -> Result<String, Failed> {
    let fail = |code: u16, text: String| Failed { code, entry: status_entry(id, "email", name, code, &text), text };
    let st = cluster.state();
    let config_of = |cid: &str| st.metadata.xpack.get(CONFIGS, cid).and_then(|r| r.get("config")).cloned();
    let account_id = data.get("email_account_id").map(Value::to_es_string).unwrap_or_default();
    let Some(account) = config_of(&account_id) else { return Err(fail(404, format!("Channel {account_id} not found"))) };
    let account_name = account.get("name").map(Value::to_es_string).unwrap_or_default();
    let smtp = match account.get("config_type").and_then(Value::as_str) {
        Some("smtp_account") => account.get("smtp_account").cloned().unwrap_or(Value::Null),
        Some(other) => return Err(fail(400, format!("roll search sends no {other} mail: use an smtp_account"))),
        None => return Err(fail(400, format!("Channel {account_id} isn't an email account"))),
    };
    let mut recipients: Vec<String> = data.get("recipient_list").and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.get("recipient").map(Value::to_es_string)).collect();
    for g in data.get("email_group_id_list").and_then(Value::as_array).into_iter().flatten() {
        let gid = g.to_es_string();
        let Some(group) = config_of(&gid).filter(|c| c.get("config_type").and_then(Value::as_str) == Some("email_group")) else { return Err(fail(404, format!("Channel {gid} not found"))) };
        recipients.extend(group.pointer(&["email_group", "recipient_list"]).and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.get("recipient").map(Value::to_es_string)));
    }
    drop(st);
    if recipients.is_empty() {
        return Err(fail(400, "Email recipient list is empty".into()));
    }
    if recipients.len() > crate::notify::MAX_RECIPIENTS {
        return Err(fail(400, format!("an email channel sends to at most {} recipients; this one has {}", crate::notify::MAX_RECIPIENTS, recipients.len())));
    }
    let tls = match smtp.get("method").map(Value::to_es_string).as_deref() {
        Some("ssl") => crate::notify::smtp::Tls::Implicit,
        Some("start_tls") => crate::notify::smtp::Tls::StartTls,
        _ => return Err(fail(400, format!("roll search sends mail only over TLS: set smtp account {account_id}'s method to ssl or start_tls"))),
    };
    let host = smtp.get("host").map(Value::to_es_string).unwrap_or_default();
    let port = smtp.get("port").and_then(Value::as_i64).and_then(|p| u16::try_from(p).ok()).unwrap_or(587);
    // The credentials open only for the server they were set for (`notify::secure`).
    let target = crate::notify::secure::target(&host, port);
    let key = |k: &str| format!("{}{account_name}.{k}", crate::notify::secure::OS_EMAIL);
    let creds = (crate::notify::secure::open(cluster, &key("username"), Some(&target)), crate::notify::secure::open(cluster, &key("password"), Some(&target)));
    let (user, password) = match creds {
        (Ok(Some(u)), Ok(Some(p))) => (u.expose().to_string(), p),
        (Err(e), _) | (_, Err(e)) => return Err(fail(400, e.reason().to_string())),
        _ => return Err(fail(400, format!("roll search sends mail only through an account that signs in: set the secure settings [{}] and [{}]", key("username"), key("password")))),
    };
    let mut account = crate::notify::smtp::Account { host, port, tls, user, password, timeout: crate::notify::SMTP_SESSION_MAX };
    let from = smtp.get("from_address").map(Value::to_es_string).unwrap_or_default();
    // The envelope takes checked addresses only: a stored value may carry a display name.
    let envelope_from = crate::notify::mail::address(&from).map_err(|e| fail(400, e))?;
    let roots = crate::notify::smtp::roots(cluster.config.node_setting(crate::notify::smtp::EXTRA_ROOTS)).map_err(|e| fail(500, e))?;
    let egress = crate::egress::Egress::of_cluster(cluster, ALLOW_PRIVATE);
    let mut statuses = Vec::new();
    let mut failed = 0;
    // One delivery's whole time is bounded, whatever its servers do: a recipient past it isn't
    // sent to (`notify::EMAIL_BUDGET`).
    let deadline = std::time::Instant::now() + crate::notify::EMAIL_BUDGET;
    for r in &recipients {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            failed += 1;
            let text = format!("sendEmail Error, status:not sent: the channel's delivery took its {} s", crate::notify::EMAIL_BUDGET.as_secs());
            statuses.push(obj! { "recipient" => r.clone(), "delivery_status" => obj! { "status_code" => "502", "status_text" => text } });
            continue;
        }
        account.timeout = left.min(crate::notify::SMTP_SESSION_MAX);
        let mail = crate::notify::mail::Mail { from: from.clone(), to: vec![r.clone()], subject: subject.to_string(), text: Some(message.to_string()), id: crate::meta::names::time_based_id(), ..Default::default() };
        let outcome = match crate::notify::mail::render(&mail).and_then(|data| crate::notify::mail::address(r).map(|to| (data, to))) {
            Err(e) => Err(e),
            Ok((data, to)) => match crate::notify::bounded("email", &data, crate::notify::MAX_EMAIL_BYTES).and_then(|()| cluster.xpack.notify.take(crate::notify::Kind::Email)) {
                Err(e) => Err(e.reason().to_string()),
                Ok(()) => crate::notify::smtp::send(&egress, roots.clone(), &account, &envelope_from, std::slice::from_ref(&to), &data).await.map_err(|e| match e {
                    crate::notify::smtp::Error::Recipient(..) => "Invalid Addresses".to_string(),
                    other => other.to_string(),
                }),
            },
        };
        let (code, text) = match outcome {
            Ok(()) => ("200".to_string(), "Success".to_string()),
            Err(e) => {
                failed += 1;
                ("502".to_string(), format!("sendEmail Error, status:{e}"))
            }
        };
        statuses.push(obj! { "recipient" => r.clone(), "delivery_status" => obj! { "status_code" => code, "status_text" => text } });
    }
    let (code, text) = match (failed, statuses.as_slice()) {
        (0, _) => (200, "Success".to_string()),
        (_, [one]) => (502, one.pointer(&["delivery_status", "status_text"]).map(Value::to_es_string).unwrap_or_default()),
        _ => (207, "Errors".to_string()),
    };
    let entry = status_entry_with(id, "email", name, code, &text, statuses);
    if failed > 0 {
        return Err(Failed { code, text, entry });
    }
    let event = obj! {
        "event_source" => obj! { "title" => subject, "reference_id" => id, "severity" => "info", "tags" => Value::Arr(vec![]) },
        "status_list" => crate::arr![entry],
    };
    Ok(event.to_json())
}

/// A remote's answer as a delivery status keeps it (its first [`MAX_STATUS_TEXT`] bytes).
fn bounded(text: &str) -> String {
    if text.len() <= MAX_STATUS_TEXT {
        return text.to_string();
    }
    let mut end = MAX_STATUS_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn http_reason(code: u16) -> &'static str {
    match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

async fn send_test(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let id = ctx.path_param("config_id").unwrap_or_default();
    let subject = format!("Test Message Title-{id}");
    let message = format!("Test message content body for config id {id}");
    match send(ctx.cluster, id, &subject, &message).await {
        Ok(event) => Ok(Reply::Body(200, crate::json::parse(event.as_bytes()).ok().flatten().unwrap_or(Value::Null))),
        Err(f) => Err(f.error()),
    }
}

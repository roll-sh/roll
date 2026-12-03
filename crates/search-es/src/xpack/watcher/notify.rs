//! Watcher's notification actions (`SlackAction`, `PagerDutyAction`, `EmailAction`), sent
//! through the cluster's accounts as Elasticsearch 9.5.5 sends them, and printed in watch records
//! as it prints them (checked against what it answered and sent to fake receivers).
//!
//! **Accounts.** `xpack.notification.<type>.account.<name>.*` cluster settings (or the node's),
//! with their secrets as secure settings ([`crate::notify::secure`]): Slack's `secure_url`,
//! PagerDuty's `secure_service_api_key`, an email account's `smtp.secure_password`. An action
//! uses the account it names when there's one by that name, else
//! `xpack.notification.<type>.default_account`, else the first by name (as
//! `NotificationService.getAccount` falls back). Its `message_defaults`, `event_defaults` and
//! `email_defaults` fill what the action leaves out.
//!
//! - **slack**: one `POST` of `{channel, username, icon_emoji|icon_url, text, attachments}` to the
//!   account's URL per recipient in `to` (one without a channel when there's none);
//!   `dynamic_attachments` render their template once per element of `list_path`.
//! - **pagerduty**: one Events API v2 event (`routing_key`, `event_action` from `event_type`,
//!   `dedup_key` from `incident_key` or the watch's id, `payload.summary` from `description`, the
//!   watch's id as its `source`, `custom_details.payload` with `attach_payload`, `contexts` as
//!   `links` and `images`).
//! - **email**: through the account's own SMTP server ([`crate::notify::smtp`]: TLS, signed in, a
//!   submission port); HTML bodies sanitized ([`crate::notify::html`]); `attach_data` and `data`
//!   attachments attached, `http` and `reporting` ones refused when sent.
//!
//! Every send goes through the node's egress rules, the cluster's rate limits
//! ([`crate::notify::Limits`]) and the size bounds of [`crate::notify`]. A simulated action renders
//! without sending (with an account's defaults when one exists; email without them, as
//! Elasticsearch simulates it). An action's `proxy` is kept but never used: roll connects
//! directly.

use super::exec::Run;
use super::http;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::notify::{self, Kind};
use crate::obj;

/// `(status, fields, failure reason)`, as [`Run::run_type`] gives it.
pub(super) type Step = (&'static str, Vec<(String, Value)>, Option<String>);

/// The most attachments a Slack message holds (Slack's own limit).
const MAX_ATTACHMENTS: usize = 100;

fn failed(e: EsError) -> Step {
    ("failure", vec![("error".to_string(), e.to_value_with_root(false))], None)
}

/// The error of an action whose type has no account.
pub(super) fn no_accounts(ty: &str) -> EsError {
    EsError::illegal_argument(format!("no accounts of type [{ty}] configured. Please set up an account using the [xpack.notification.{ty}] settings"))
}

/// A secure setting an account needs to send, opened (an SMTP password only for the server it
/// was set for, `target`).
fn secret(run: &Run<'_>, ty: &str, account: &str, key: &str, target: Option<&str>) -> EsResult<crate::secret_refs::Revealed> {
    let name = format!("xpack.notification.{ty}.account.{account}.{key}");
    notify::secure::open(run.cluster, &name, target)?.ok_or_else(|| EsError::illegal_argument(format!("{ty} account [{account}] can't send without its secure setting [{name}]: set it with PUT _cluster/settings (persistent)")))
}

/// The texts of `list`: an array's elements, or a comma-separated string's parts.
fn texts(v: &Value) -> Vec<Value> {
    match v {
        Value::Arr(a) => a.clone(),
        Value::Str(s) => s.split(',').map(|p| Value::from(p.trim())).filter(|p| p.as_str() != Some("")).collect(),
        Value::Null => Vec::new(),
        other => vec![other.clone()],
    }
}

impl Run<'_> {
    /// The account an action of type `ty` uses ([`self`]'s module docs).
    fn account(&self, ty: &str, named: Option<&str>) -> EsResult<String> {
        let st = self.cluster.state();
        let names = notify::account_names(self.cluster, &st, ty);
        if names.is_empty() {
            return Err(no_accounts(ty));
        }
        if let Some(n) = named.filter(|n| names.contains(*n)) {
            return Ok(n.to_string());
        }
        match notify::setting(self.cluster, &st, &format!("xpack.notification.{ty}.default_account")).filter(|d| !d.is_empty()) {
            Some(d) if names.contains(&d) => Ok(d),
            Some(d) => Err(EsError::illegal_argument(format!("could not find default account [{d}]"))),
            None => Ok(names.into_iter().next().unwrap_or_default()),
        }
    }

    /// An account's default (`<defaults>.<key>`), as a template value.
    fn default_of(&self, ty: &str, account: Option<&str>, key: &str) -> Option<Value> {
        let a = account?;
        notify::account_setting(self.cluster, &self.cluster.state(), ty, a, key).map(Value::from)
    }

    fn text(&self, v: Option<&Value>, model: &Value) -> EsResult<Option<String>> {
        v.map(|t| self.render(t, model).map(|r| r.0)).transpose()
    }

    /// Posts `body` (JSON) to `url` through the egress rules, after taking it from the cluster's
    /// `kind` budget: the request and the response.
    async fn post(&self, kind: Kind, url: &str, body: String, headers: Vec<(String, String)>) -> EsResult<(http::Request, http::Response)> {
        let parsed = reqwest::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some()).ok_or_else(|| EsError::illegal_argument(format!("the {} account's URL isn't an http or https URL", kind.name())))?;
        self.cluster.xpack.notify.take(kind)?;
        let req = http::Request {
            scheme: parsed.scheme().to_string(),
            host: parsed.host_str().unwrap_or_default().to_string(),
            port: i64::from(parsed.port_or_known_default().unwrap_or(443)),
            method: "post".into(),
            path: parsed.path().to_string(),
            params: parsed.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
            headers: [("Content-Type".to_string(), "application/json;charset=utf-8".to_string())].into_iter().chain(headers).collect(),
            auth: None,
            body: Some(body),
            connect_timeout_ms: 10_000,
            read_timeout_ms: 10_000,
        };
        let resp = http::send(self.cluster, &req).await?;
        Ok((req, resp))
    }

    // --- slack ------------------------------------------------------------------------------------

    /// A Slack attachment rendered (`Attachment.render`), its fields in Elasticsearch's order, with
    /// the account's `message_defaults.attachment.*` for what it leaves out.
    fn slack_attachment(&self, a: &Map, model: &Value, account: Option<&str>) -> EsResult<Value> {
        const ORDER: [&str; 17] = [
            "fallback", "color", "pretext", "author_name", "author_link", "author_icon", "title", "title_link", "text", "fields", "image_url", "thumb_url", "footer", "footer_icon", "ts", "mrkdwn_in", "actions",
        ];
        let mut out = Map::new();
        for k in ORDER {
            let v = a.get(k).cloned().or_else(|| self.default_of("slack", account, &format!("message_defaults.attachment.{k}")));
            let Some(v) = v else { continue };
            let rendered = match (k, v) {
                ("fields", Value::Arr(fs)) => Value::Arr(
                    fs.iter()
                        .map(|f| {
                            let mut m = Map::new();
                            for (fk, fv) in f.as_object().into_iter().flatten() {
                                m.insert(fk.clone(), if fk == "short" { fv.clone() } else { Value::from(self.render(fv, model)?.0) });
                            }
                            Ok(Value::Obj(m))
                        })
                        .collect::<EsResult<_>>()?,
                ),
                ("mrkdwn_in", v) => Value::Arr(texts(&v).iter().map(|x| self.render(x, model).map(|r| Value::from(r.0))).collect::<EsResult<_>>()?),
                ("actions" | "ts", v) => v,
                (_, v) => Value::from(self.render(&v, model)?.0),
            };
            out.insert(k.into(), rendered);
        }
        Ok(Value::Obj(out))
    }

    /// The message a `slack` action sends (`SlackMessage.Template.render`): `from`, `to`, `icon`,
    /// `text` and `attachments`, with the account's `message_defaults`.
    fn slack_message(&self, m: &Value, model: &Value, account: Option<&str>) -> EsResult<Map> {
        let field = |k: &str| m.get(k).cloned().or_else(|| self.default_of("slack", account, &format!("message_defaults.{k}")));
        let mut out = Map::new();
        if let Some(from) = self.text(field("from").as_ref(), model)? {
            out.insert("from".into(), from.into());
        }
        let to: Vec<Value> = texts(&field("to").unwrap_or(Value::Null)).iter().map(|t| self.render(t, model).map(|r| Value::from(r.0))).collect::<EsResult<_>>()?;
        if !to.is_empty() {
            out.insert("to".into(), Value::Arr(to));
        }
        if let Some(icon) = self.text(field("icon").as_ref(), model)? {
            out.insert("icon".into(), icon.into());
        }
        if let Some(text) = self.text(field("text").as_ref(), model)? {
            out.insert("text".into(), text.into());
        }
        let mut attachments = Vec::new();
        let fixed = m.get("attachments").and_then(Value::as_array).map_or(0, Vec::len);
        if fixed > MAX_ATTACHMENTS {
            return Err(EsError::illegal_argument(format!("a slack message holds at most {MAX_ATTACHMENTS} attachments; this one has {fixed}")));
        }
        for a in m.get("attachments").and_then(Value::as_array).into_iter().flatten() {
            attachments.push(self.slack_attachment(a.as_object().unwrap_or(&Map::new()), model, account)?);
        }
        if let Some(d) = m.get("dynamic_attachments") {
            let path = d.get("list_path").map(Value::to_es_string).unwrap_or_default();
            let template = d.get("attachment_template").and_then(Value::as_object).cloned().unwrap_or_default();
            match super::exec::resolve(model, &path) {
                Some(Value::Arr(items)) => {
                    if attachments.len() + items.len() > MAX_ATTACHMENTS {
                        return Err(EsError::illegal_argument(format!("a slack message holds at most {MAX_ATTACHMENTS} attachments; [{path}] lists {}", items.len())));
                    }
                    for item in items {
                        let Value::Obj(fields) = item else { return Err(EsError::illegal_argument(format!("dynamic attachment could not be resolved. expected context [{path}] to be a list of objects, but found [{}] instead", item.to_json()))) };
                        let mut item_model = fields.clone();
                        item_model.insert("_ctx".into(), model.get("ctx").cloned().unwrap_or(Value::Null));
                        attachments.push(self.slack_attachment(&template, &Value::Obj(item_model), account)?);
                    }
                }
                _ => return Err(EsError::illegal_argument(format!("dynamic attachment could not be resolved. expected context [{path}] to be a list, but found [null] instead"))),
            }
        }
        if !attachments.is_empty() {
            out.insert("attachments".into(), Value::Arr(attachments));
        }
        Ok(out)
    }

    pub(super) async fn slack(&self, body: &Value, model: &Value, simulate: bool) -> Step {
        let account = match self.account("slack", body.get("account").and_then(Value::as_str)) {
            Ok(a) => Some(a),
            Err(_) if simulate => None,
            Err(e) => return failed(e),
        };
        let message = match self.slack_message(body.get("message").unwrap_or(&Value::Null), model, account.as_deref()) {
            Ok(m) => m,
            Err(e) => return failed(e),
        };
        if simulate {
            return ("simulated", vec![("slack".into(), obj! { "message" => Value::Obj(message) })], None);
        }
        let account = account.unwrap_or_default();
        let url = match secret(self, "slack", &account, "secure_url", None) {
            Ok(u) => u,
            Err(e) => return failed(e),
        };
        let mut shown = message.clone();
        let to: Vec<Option<String>> = match shown.shift_remove("to") {
            Some(Value::Arr(a)) => a.iter().map(|t| Some(t.to_es_string())).collect(),
            _ => vec![None],
        };
        if to.len() > notify::MAX_RECIPIENTS {
            return failed(EsError::illegal_argument(format!("a slack message goes to at most {} recipients; this one names {}", notify::MAX_RECIPIENTS, to.len())));
        }
        let (mut ok, mut sent) = (0, Vec::new());
        // Every recipient together within the action's budget, whatever the server does.
        let deadline = tokio::time::Instant::now() + notify::SLACK_BUDGET;
        for r in &to {
            let mut post = Map::new();
            if let Some(r) = r {
                post.insert("channel".into(), r.clone().into());
            }
            if let Some(from) = shown.get("from") {
                post.insert("username".into(), from.clone());
            }
            if let Some(icon) = shown.get("icon").map(Value::to_es_string) {
                post.insert(if icon.starts_with(':') { "icon_emoji" } else { "icon_url" }.into(), icon.into());
            }
            for k in ["text", "attachments"] {
                if let Some(v) = shown.get(k) {
                    post.insert(k.into(), v.clone());
                }
            }
            let json = Value::Obj(post).to_json();
            let outcome = match notify::bounded("slack message", &json, notify::MAX_SLACK_BYTES) {
                Ok(()) => match tokio::time::timeout_at(deadline, self.post(Kind::Slack, url.expose(), json, Vec::new())).await {
                    Ok(r) => r,
                    Err(_) => Err(EsError::java(500, "socket_timeout_exception", format!("not sent: the action's {} s to deliver were spent", notify::SLACK_BUDGET.as_secs()))),
                },
                Err(e) => Err(e),
            };
            let mut entry = Map::new();
            match outcome {
                Ok((_, resp)) if resp.status < 300 => {
                    ok += 1;
                    entry.insert("status".into(), "success".into());
                }
                Ok((req, resp)) => {
                    entry.insert("status".into(), "failure".into());
                    entry.insert("request".into(), slack_record(&req));
                    entry.insert("response".into(), resp.to_record());
                }
                Err(e) => {
                    entry.insert("status".into(), "failure".into());
                    entry.insert("reason".into(), e.reason().to_string().into());
                }
            }
            if let Some(r) = r {
                entry.insert("to".into(), r.clone().into());
            }
            entry.insert("message".into(), Value::Obj(shown.clone()));
            sent.push(Value::Obj(entry));
        }
        let status = match ok {
            0 => "failure",
            n if n == to.len() => "success",
            _ => "partial_failure",
        };
        let reason = (status == "failure").then(|| "failed to send every slack message".to_string());
        (status, vec![("slack".into(), obj! { "account" => account, "sent_messages" => Value::Arr(sent) })], reason)
    }

    // --- pagerduty --------------------------------------------------------------------------------

    /// The event a `pagerduty` action sends (`IncidentEventTemplate.render`), as watch records
    /// print it, with the account's `event_defaults`; and its `event_type`.
    fn pagerduty_event(&self, body: &Value, model: &Value, account: Option<&str>) -> EsResult<(Map, String)> {
        let field = |k: &str| body.get(k).cloned().or_else(|| self.default_of("pagerduty", account, &format!("event_defaults.{k}")));
        let mut out = Map::new();
        out.insert("description".into(), self.text(field("description").as_ref(), model)?.unwrap_or_default().into());
        let event_type = self.text(field("event_type").as_ref(), model)?.unwrap_or_else(|| "trigger".into()).to_ascii_lowercase();
        if !matches!(event_type.as_str(), "trigger" | "resolve" | "acknowledge") {
            return Err(EsError::illegal_argument(format!("unknown pagerduty event type [{event_type}]: trigger, resolve or acknowledge")));
        }
        for k in ["incident_key", "client", "client_url"] {
            if let Some(v) = self.text(field(k).as_ref(), model)? {
                out.insert(k.into(), v.into());
            }
        }
        if let Some(a) = body.get("account") {
            out.insert("account".into(), a.clone());
        }
        if let Some(p) = body.get("proxy") {
            out.insert("proxy".into(), p.clone());
        }
        let attach = field("attach_payload").map(|v| v.as_bool().unwrap_or_else(|| v.to_es_string() == "true")).unwrap_or(false);
        out.insert("attach_payload".into(), attach.into());
        if let Some(Value::Arr(cs)) = body.get("contexts").or_else(|| body.get("context")) {
            let mut contexts = Vec::new();
            for c in cs {
                let mut m = Map::new();
                for k in ["type", "href", "src", "alt", "text"] {
                    if let Some(v) = c.get(k) {
                        m.insert(k.into(), Value::from(self.render(v, model)?.0));
                    }
                }
                contexts.push(Value::Obj(m));
            }
            out.insert("contexts".into(), Value::Arr(contexts));
        }
        Ok((out, event_type))
    }

    pub(super) async fn pagerduty(&self, body: &Value, payload: &Value, model: &Value, simulate: bool) -> Step {
        let account = match self.account("pagerduty", body.get("account").and_then(Value::as_str)) {
            Ok(a) => Some(a),
            Err(_) if simulate => None,
            Err(e) => return failed(e),
        };
        let (event, event_type) = match self.pagerduty_event(body, model, account.as_deref()) {
            Ok(e) => e,
            Err(e) => return failed(e),
        };
        if simulate {
            return ("simulated", vec![("pagerduty".into(), obj! { "event" => Value::Obj(event) })], None);
        }
        let account = account.unwrap_or_default();
        let key = match secret(self, "pagerduty", &account, "secure_service_api_key", None) {
            Ok(k) => k,
            Err(e) => return failed(e),
        };
        let mut details = Map::new();
        details.insert("summary".into(), event.get("description").cloned().unwrap_or_default());
        if event.get("attach_payload").and_then(Value::as_bool) == Some(true) {
            details.insert("custom_details".into(), obj! { "payload" => payload.clone() });
        }
        details.insert("source".into(), self.watch_id.clone().into());
        details.insert("severity".into(), "critical".into());
        let mut send = Map::new();
        send.insert("routing_key".into(), key.expose().into());
        send.insert("event_action".into(), event_type.into());
        send.insert("dedup_key".into(), event.get("incident_key").cloned().unwrap_or_else(|| self.watch_id.clone().into()));
        send.insert("payload".into(), Value::Obj(details));
        for k in ["client", "client_url"] {
            if let Some(v) = event.get(k) {
                send.insert(k.into(), v.clone());
            }
        }
        let contexts = event.get("contexts").and_then(Value::as_array).cloned().unwrap_or_default();
        for (list, ty) in [("links", "link"), ("images", "image")] {
            let of: Vec<Value> = contexts.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some(ty)).cloned().collect();
            if !of.is_empty() {
                send.insert(list.into(), Value::Arr(of));
            }
        }
        let json = Value::Obj(send).to_json();
        let url = self.cluster.config.node_setting(notify::PAGERDUTY_URL_SETTING).unwrap_or(notify::PAGERDUTY_EVENTS).to_string();
        let sent = match notify::bounded("pagerduty event", &json, notify::MAX_PAGERDUTY_BYTES) {
            Ok(()) => self.post(Kind::PagerDuty, &url, json, vec![("Accept".into(), "application/vnd.pagerduty+json;version=2".into())]).await,
            Err(e) => Err(e),
        };
        match sent {
            Ok((_, resp)) if resp.status < 300 => ("success", vec![("pagerduty".into(), obj! { "sent_event" => obj! { "event" => Value::Obj(event) } })], None),
            Ok((req, resp)) => {
                let reason = pagerduty_reason(resp.status).to_string();
                // As `SentEvent` prints it: the request without its body (the routing key).
                let mut request = req.to_record();
                if let Value::Obj(m) = &mut request {
                    m.shift_remove("body");
                }
                let sent_event = obj! { "event" => Value::Obj(event), "reason" => reason.clone(), "request" => request, "response" => resp.to_record() };
                ("failure", vec![("pagerduty".into(), obj! { "sent_event" => sent_event })], Some(reason))
            }
            Err(e) => failed(e),
        }
    }

    // --- email ------------------------------------------------------------------------------------

    /// The message an `email` action renders (`EmailTemplate.render`), as watch records print it.
    pub(super) fn email_message(&self, id: &str, body: &Value, model: &Value) -> EsResult<Map> {
        let mut m = Map::new();
        m.insert("id".into(), format!("{id}_{}_1", self.record_id).into());
        for k in ["from", "reply_to"] {
            if let Some(v) = self.text(body.get(k), model)? {
                m.insert(k.into(), v.into());
            }
        }
        if let Some(p) = body.get("priority") {
            m.insert("priority".into(), p.clone());
        }
        m.insert("sent_date".into(), crate::xpack::entsearch::now_nanos_string().into());
        for k in ["to", "cc", "bcc"] {
            let list: Vec<Value> = match body.get(k) {
                None => continue,
                Some(Value::Arr(a)) => a.iter().map(|x| self.render(x, model).map(|r| Value::from(r.0))).collect::<EsResult<_>>()?,
                Some(v) => self.render(v, model)?.0.split(',').map(|s| Value::from(s.trim())).filter(|s| s.as_str() != Some("")).collect(),
            };
            m.insert(k.into(), Value::Arr(list));
        }
        if let Some(s) = self.text(body.get("subject"), model)? {
            m.insert("subject".into(), s.into());
        }
        match body.get("body") {
            None => {}
            Some(Value::Obj(b)) => {
                let mut out = Map::new();
                if let Some(t) = b.get("text") {
                    out.insert("text".into(), self.render(t, model)?.0.into());
                }
                if let Some(t) = b.get("html") {
                    out.insert("html".into(), notify::html::sanitize(&self.render(t, model)?.0).into());
                }
                m.insert("body".into(), Value::Obj(out));
            }
            Some(t) => {
                m.insert("body".into(), obj! { "text" => self.render(t, model)?.0 });
            }
        }
        Ok(m)
    }

    pub(super) async fn email(&self, id: &str, body: &Value, payload: &Value, model: &Value, simulate: bool) -> Step {
        if simulate {
            return match self.email_message(id, body, model) {
                Ok(m) => ("simulated", vec![("email".into(), obj! { "message" => Value::Obj(m) })], None),
                Err(e) => failed(e),
            };
        }
        let account = match self.account("email", body.get("account").and_then(Value::as_str)) {
            Ok(a) => a,
            Err(e) => return failed(e),
        };
        // The account's `email_defaults` fill what the action leaves out.
        let mut template = body.as_object().cloned().unwrap_or_default();
        for k in ["from", "reply_to", "priority", "to", "cc", "bcc", "subject"] {
            if !template.contains_key(k)
                && let Some(v) = self.default_of("email", Some(&account), &format!("email_defaults.{k}"))
            {
                template.insert(k.into(), v);
            }
        }
        let message = match self.email_message(id, &Value::Obj(template.clone()), model) {
            Ok(m) => m,
            Err(e) => return failed(e),
        };
        let subject = message.get("subject").map(Value::to_es_string).unwrap_or_default();
        let wrap = |e: EsError| EsError::java(500, "messaging_exception", format!("failed to send email with subject [{subject}] via account [{account}]")).caused_by(e);
        match self.send_email(&account, &message, &template, payload).await {
            Ok(()) => ("success", vec![("email".into(), obj! { "account" => account.clone(), "message" => Value::Obj(message) })], None),
            Err(e) => failed(wrap(e)),
        }
    }

    /// Sends a rendered message through `account`'s SMTP server.
    async fn send_email(&self, account: &str, message: &Map, template: &Map, payload: &Value) -> EsResult<()> {
        let st = self.cluster.state();
        let setting = |k: &str| notify::account_setting(self.cluster, &st, "email", account, k);
        let host = setting("smtp.host").filter(|h| !h.is_empty()).ok_or_else(|| EsError::illegal_argument(format!("missing required email account setting for account [{account}]. 'smtp.host' must be configured")))?;
        let implicit = setting("smtp.ssl.enable").is_some_and(|v| v == "true");
        let port = notify::secure::email_port(setting("smtp.port").as_deref(), setting("smtp.ssl.enable").as_deref())?;
        let user = setting("smtp.user").filter(|u| !u.is_empty()).ok_or_else(|| EsError::illegal_argument(format!("email account [{account}] can't send without [smtp.user]: roll sends mail only through an account that signs in")))?;
        // The password opens only for the server it was set for.
        let password = secret(self, "email", account, "smtp.secure_password", Some(&notify::secure::target(&host, port)))?;
        let session_max = notify::SMTP_SESSION_MAX.as_millis() as i64;
        let timeout = match setting("smtp.timeout") {
            Some(t) => crate::units::TimeValue::parse(&t, "smtp.timeout")?.as_millis().clamp(1_000, session_max),
            None => session_max,
        };
        let smtp = notify::smtp::Account {
            host,
            port,
            tls: if implicit || port == 465 { notify::smtp::Tls::Implicit } else { notify::smtp::Tls::StartTls },
            user: user.clone(),
            password,
            timeout: std::time::Duration::from_millis(timeout as u64),
        };
        let list = |k: &str| message.get(k).and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect::<Vec<_>>()).unwrap_or_default();
        let priority = match message.get("priority").map(|p| p.to_es_string().to_ascii_lowercase()).as_deref() {
            None => None,
            Some("highest") => Some(1),
            Some("high") => Some(2),
            Some("normal") => Some(3),
            Some("low") => Some(4),
            Some("lowest") => Some(5),
            Some(other) => return Err(EsError::illegal_argument(format!("unknown email priority [{other}]"))),
        };
        let mut mail = notify::mail::Mail {
            from: message.get("from").map(Value::to_es_string).unwrap_or(user),
            reply_to: message.get("reply_to").map(|r| texts(r).iter().map(Value::to_es_string).collect()).unwrap_or_default(),
            to: list("to"),
            cc: list("cc"),
            bcc: list("bcc"),
            subject: message.get("subject").map(Value::to_es_string).unwrap_or_default(),
            text: message.get("body").and_then(|b| b.get("text")).map(Value::to_es_string),
            html: message.get("body").and_then(|b| b.get("html")).map(Value::to_es_string),
            priority,
            id: message.get("id").map(Value::to_es_string).unwrap_or_default(),
            attachments: Vec::new(),
        };
        mail.attachments = self.email_attachments(template, payload)?;
        let rcpts = notify::mail::recipients(&mail).map_err(EsError::illegal_argument)?;
        if rcpts.is_empty() {
            return Err(EsError::illegal_argument("an email needs at least one recipient in [to], [cc] or [bcc]"));
        }
        if rcpts.len() > notify::MAX_RECIPIENTS {
            return Err(EsError::illegal_argument(format!("an email goes to at most {} recipients; this one names {}", notify::MAX_RECIPIENTS, rcpts.len())));
        }
        self.allowed(&rcpts, &mail.subject)?;
        let from = notify::mail::address(&mail.from).map_err(EsError::illegal_argument)?;
        let data = notify::mail::render(&mail).map_err(EsError::illegal_argument)?;
        notify::bounded("email", &data, notify::MAX_EMAIL_BYTES)?;
        let roots = notify::smtp::roots(self.cluster.config.node_setting(notify::smtp::EXTRA_ROOTS)).map_err(EsError::illegal_state)?;
        let egress = crate::egress::Egress::of_cluster(self.cluster, http::ALLOW_PRIVATE);
        self.cluster.xpack.notify.take(Kind::Email)?;
        notify::smtp::send(&egress, roots, &smtp, &from, &rcpts, &data).await.map_err(|e| match e {
            notify::smtp::Error::Recipient(_, reply) => EsError::java(500, "send_failed_exception", "Invalid Addresses").caused_by(EsError::java(500, "s_m_t_p_address_failed_exception", format!("{reply}\n"))),
            notify::smtp::Error::Refused(m) => EsError::illegal_argument(m),
            other => EsError::java(500, "messaging_exception", other.to_string()),
        })
    }

    /// The allow lists (`xpack.notification.email.account.domain_allowlist` and
    /// `xpack.notification.email.recipient_allowlist`, `*` patterns): a recipient outside either
    /// fails the action before anything is sent.
    fn allowed(&self, rcpts: &[String], subject: &str) -> EsResult<()> {
        let st = self.cluster.state();
        // 9.5.5's keys (`EmailService`): the domain list sits under `account.`, the recipient
        // list doesn't.
        for (setting, part) in [("xpack.notification.email.account.domain_allowlist", true), ("xpack.notification.email.recipient_allowlist", false)] {
            let patterns = notify::list_setting(self.cluster, &st, setting).unwrap_or_else(|| vec!["*".into()]);
            let of = |r: &String| if part { r.rsplit_once('@').map(|(_, d)| d.to_ascii_lowercase()).unwrap_or_default() } else { r.to_ascii_lowercase() };
            if rcpts.iter().any(|r| !patterns.iter().any(|p| crate::xcontent::filter::glob_match(&p.to_ascii_lowercase(), &of(r)))) {
                let what = if part { "recipient domains" } else { "recipients" };
                let named: Vec<String> = rcpts.iter().map(of).collect();
                return Err(EsError::illegal_argument(format!(
                    "failed to send email with subject [{subject}] and {what} [{}], one or more recipients is not specified in the {} allow list setting [{setting}].",
                    named.join(", "),
                    if part { "domain" } else { "recipient" }
                )));
            }
        }
        Ok(())
    }

    /// An email's attachments: `attach_data` and `data` attachments (the payload as JSON or YAML);
    /// `http` and `reporting` ones aren't sent by roll.
    fn email_attachments(&self, template: &Map, payload: &Value) -> EsResult<Vec<(String, String, Vec<u8>)>> {
        // An attachment's bytes before encoding are bounded, so no copy of a large payload is
        // made past what one message may weigh (base64 adds a third).
        let max = notify::MAX_EMAIL_BYTES * 3 / 4;
        let too_big = |n: usize| EsError::illegal_argument(format!("the email's attachments are {n} bytes, over the {max} one message may carry: it isn't sent"));
        let data = |format: Option<&Value>, name: &str| -> EsResult<(String, String, Vec<u8>)> {
            if notify::json_exceeds(payload, max) {
                return Err(too_big(max + 1));
            }
            let (file, ct, bytes) = match format.map(Value::to_es_string).as_deref().unwrap_or("json") {
                "json" => (format!("{name}.json"), "application/json".to_string(), payload.to_json().into_bytes()),
                "yaml" => {
                    let y = serde_yaml_ng::to_string(&crate::scripting::to_serde(payload)).map_err(|e| EsError::illegal_state(e.to_string()))?;
                    (format!("{name}.yml"), "application/yaml".to_string(), y.into_bytes())
                }
                other => return Err(EsError::illegal_argument(format!("unknown data attachment format [{other}]"))),
            };
            if bytes.len() > max {
                return Err(too_big(bytes.len()));
            }
            Ok((file, ct, bytes))
        };
        let mut out = Vec::new();
        match template.get("attach_data") {
            Some(Value::Bool(true)) => out.push(data(None, "data")?),
            Some(Value::Obj(o)) => out.push(data(o.get("format"), "data")?),
            _ => {}
        }
        for (name, a) in template.get("attachments").and_then(Value::as_object).into_iter().flatten() {
            match a.as_object().and_then(|m| m.keys().next()).map(String::as_str) {
                Some("data") => {
                    let (_, ct, bytes) = data(a.pointer(&["data", "format"]), name)?;
                    out.push((name.clone(), ct, bytes));
                }
                Some(other) => return Err(EsError::illegal_argument(format!("roll search doesn't send [{other}] email attachments (attachment [{name}])"))),
                None => {}
            }
            let total: usize = out.iter().map(|(_, _, b)| b.len()).sum();
            if total > max {
                return Err(too_big(total));
            }
        }
        Ok(out)
    }
}

/// Why PagerDuty refused an event, as 9.5.5's `SentEvent.resolveFailureReason` says it by status
/// (it reads a 400's own message when its body parses; roll doesn't).
fn pagerduty_reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized. The account service api key is invalid.",
        403 => "Forbidden. The account doesn't have permission to send this trigger.",
        404 => "The account used invalid HipChat APIs",
        408 => "Request Timeout. The request took too long to process.",
        500 => "PagerDuty Server Error. Internal error occurred while processing request.",
        _ => "Unknown Error",
    }
}

/// A failed Slack request as a sent message prints it: where it went and what it sent, never
/// the URL's path (the webhook's token).
fn slack_record(req: &http::Request) -> Value {
    let mut r = req.to_record();
    if let Value::Obj(m) = &mut r {
        m.shift_remove("path");
        m.shift_remove("params");
    }
    r
}

#[cfg(test)]
mod tests {
    use crate::cluster::{Cluster, ClusterConfig, MemoryStore};
    use crate::json::Value;
    use crate::notify::testing;
    use std::sync::Arc;

    /// What Elasticsearch 9.5.5 recorded and sent for `watches.json`, against fakes that answer
    /// as [`testing`]'s do (`capture.sh` beside them).
    const CAPTURE: &str = include_str!("../../../tests/fixtures/xpack/watcher-notify/capture.json");
    const WATCHES: &str = include_str!("../../../tests/fixtures/xpack/watcher-notify/watches.json");

    async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> (u16, String) {
        let req = if body.is_empty() { crate::rest::EsRequest::new(method, uri) } else { crate::rest::EsRequest::json(method, uri, body.to_string()) };
        let r = crate::rest::handle(c, req).await;
        (r.status, String::from_utf8_lossy(&r.body).into_owned())
    }

    fn json(s: &str) -> Value {
        crate::json::parse(s.as_bytes()).unwrap().unwrap()
    }

    /// The accounts' settings (the capture's), their secrets as secure settings.
    fn accounts(hook: u16, smtp: u16) -> String {
        format!(
            r#"{{"persistent":{{
            "xpack.notification.slack.account.ops.secure_url":"http://127.0.0.1:{hook}/services/T000/B000/slack-token-1",
            "xpack.notification.slack.account.ops.message_defaults.from":"roll-watcher",
            "xpack.notification.pagerduty.account.pd.secure_service_api_key":"routing-key-2",
            "xpack.notification.pagerduty.account.pd.event_defaults.client":"defclient",
            "xpack.notification.email.account.mail.smtp.host":"127.0.0.1","xpack.notification.email.account.mail.smtp.port":{smtp},
            "xpack.notification.email.account.mail.smtp.user":"alice","xpack.notification.email.account.mail.smtp.secure_password":"smtp-pw-3",
            "xpack.notification.email.account.mail.email_defaults.from":"watcher@example.com"}}}}"#
        )
    }

    /// A cluster with a sealing key whose accounts reach the fakes on loopback.
    async fn cluster(hook: u16, smtp: &testing::Smtp, allow_private: bool) -> Cluster {
        let mut cfg = ClusterConfig::new("w");
        cfg.sealer = crate::seal::Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
        if allow_private {
            cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        }
        cfg.node_settings.push((crate::notify::PAGERDUTY_URL_SETTING.into(), format!("http://127.0.0.1:{hook}/v2/enqueue")));
        cfg.node_settings.push((crate::notify::smtp::EXTRA_ROOTS.into(), smtp.ca.clone()));
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let (s, put) = call(&c, "PUT", "/_cluster/settings", &accounts(hook, smtp.port)).await;
        assert_eq!(s, 200, "{put}");
        c
    }

    /// Runs watch `id` of `watches.json`: its actions by id.
    async fn run(c: &Cluster, id: &str) -> (Vec<Value>, String) {
        let w = json(WATCHES).get(id).cloned().unwrap();
        assert_eq!(call(c, "PUT", &format!("/_watcher/watch/{id}?active=false"), &w.to_json()).await.0, 201);
        let (s, ran) = call(c, "POST", &format!("/_watcher/watch/{id}/_execute"), r#"{"record_execution":true}"#).await;
        assert_eq!(s, 200, "{ran}");
        let mut actions = json(&ran).pointer(&["watch_record", "result", "actions"]).and_then(Value::as_array).cloned().unwrap();
        actions.sort_by_key(|a| a.get("id").map(Value::to_es_string));
        (actions, ran)
    }

    /// `v` with every response's headers in name order: 9.5.5 prints them from a map whose order
    /// changes from one JVM to the next (two captures of the same exchange disagreed).
    fn headers_sorted(v: &Value) -> Value {
        match v {
            Value::Obj(m) => Value::Obj(
                m.iter()
                    .map(|(k, x)| match (k.as_str(), x) {
                        ("headers", Value::Obj(h)) => {
                            let mut h: Vec<(String, Value)> = h.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
                            h.sort_by(|a, b| a.0.cmp(&b.0));
                            (k.clone(), Value::Obj(h.into_iter().collect()))
                        }
                        _ => (k.clone(), headers_sorted(x)),
                    })
                    .collect(),
            ),
            Value::Arr(a) => Value::Arr(a.iter().map(headers_sorted).collect()),
            other => other.clone(),
        }
    }

    fn without(v: &Value, keys: &[&str]) -> Value {
        let mut v = v.clone();
        if let Value::Obj(m) = &mut v {
            for k in keys {
                m.shift_remove(*k);
            }
        }
        v
    }

    /// Slack, PagerDuty and email actions, sent and refused, recorded and sent as 9.5.5 did
    /// (`capture.json`); the accounts' secrets printed and stored nowhere in the clear; mail over
    /// STARTTLS, signed in.
    #[tokio::test]
    async fn actions_match_what_elasticsearch_sent_and_recorded() {
        let (hook, mut posts) = testing::http().await;
        let mut smtp = testing::smtp().await;
        let c = cluster(hook, &smtp, true).await;
        let secrets = ["slack-token-1", "routing-key-2", "smtp-pw-3"];
        let (_, got) = call(&c, "GET", "/_cluster/settings?flat_settings=true", "").await;
        assert_eq!(json(&got).pointer(&["persistent", "xpack.notification.email.account.mail.smtp.secure_password"]), Some(&Value::from("::es_redacted::")));
        let capture = json(CAPTURE);
        for id in ["sent", "refused"] {
            let es = capture.get(id).unwrap();
            let (actions, ran) = run(&c, id).await;
            let stored = format!("{:?}", c.state().metadata);
            for text in [&got, &ran, &stored] {
                assert!(!secrets.iter().any(|s| text.contains(s)), "a secret in the clear: {text}");
            }
            for (roll, es) in actions.iter().zip(es.get("actions").and_then(Value::as_array).unwrap()) {
                let what = format!("{id}/{}: {}", es.get("id").unwrap().to_json(), roll.to_json());
                assert_eq!(without(roll, &["slack", "pagerduty", "email", "error"]), without(es, &["slack", "pagerduty", "email", "error"]), "{what}");
                assert_eq!(roll.get("error"), es.get("error"), "{what}");
                match es.get("type").and_then(Value::as_str) {
                    Some("slack") => {
                        // The failed request's port is the fake's.
                        let norm = |v: &Value| headers_sorted(v).to_json().replace(&format!("\"port\":{hook}"), "\"port\":0").replace("\"port\":39280", "\"port\":0");
                        assert_eq!(norm(roll.get("slack").unwrap()), norm(es.get("slack").unwrap()), "{what}");
                    }
                    Some("pagerduty") => {
                        let (r, e) = (roll.pointer(&["pagerduty", "sent_event"]).unwrap(), es.pointer(&["pagerduty", "sent_event"]).unwrap());
                        assert_eq!(r.get("event"), Some(&without(e.get("event").unwrap(), &["proxy"])), "{what}");
                        assert_eq!((r.get("reason"), r.get("response").map(headers_sorted)), (e.get("reason"), e.get("response").map(headers_sorted)), "{what}");
                        assert!(r.pointer(&["request", "body"]).is_none(), "{what}");
                    }
                    _ => {
                        let m = |v: &Value| v.get("email").map(|e| without(e.get("message").unwrap(), &["id", "sent_date"]));
                        assert_eq!(m(roll), m(es), "{what}");
                    }
                }
            }
            // What the receivers got: 9.5.5's bodies, byte for byte.
            let mut bodies = Vec::new();
            while let Ok(p) = posts.try_recv() {
                bodies.push((p.line, p.body));
            }
            bodies.sort();
            let received = es.get("received").and_then(Value::as_array).unwrap();
            let mut want: Vec<(String, String)> = received.iter().filter(|r| r.get("kind").and_then(Value::as_str) != Some("smtp")).map(|r| (r.get("line").unwrap().to_es_string(), r.get("body").unwrap().to_es_string())).collect();
            want.sort();
            assert_eq!(bodies, want, "{id}");
            let transcript: Vec<String> = received.iter().find_map(|r| r.get("transcript")).and_then(Value::as_array).unwrap().iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
            let session = smtp.rx.try_recv().unwrap();
            assert!(session.tls && session.auth.as_deref() == Some("\0alice\0smtp-pw-3"), "{session:?}");
            assert!(transcript.contains(&format!("MAIL FROM:<{}>", session.from)), "{transcript:?}");
            let accepted: Vec<String> = transcript.iter().filter_map(|l| l.strip_prefix("RCPT TO:<")).map(|r| r.trim_end_matches('>').to_string()).filter(|r| !r.contains("reject")).collect();
            assert_eq!(session.rcpts, accepted);
        }
        // The records kept in `.watcher-history-*` (a hidden index) hold none of the secrets.
        assert_eq!(call(&c, "POST", "/.watcher-history-*/_refresh?expand_wildcards=all", "").await.0, 200);
        let (_, history) = call(&c, "GET", "/.watcher-history-*/_search?expand_wildcards=all&size=10", "").await;
        assert_eq!(json(&history).pointer(&["hits", "total", "value"]), Some(&Value::from(2)), "{history}");
        assert!(!secrets.iter().any(|s| history.contains(s)), "a secret in the history: {history}");
    }

    /// What a person relies on beyond the shapes: the allow lists and the rate limit hold, an
    /// action's own password and a `roll://` value are refused, and a password set for one SMTP
    /// server isn't sent to another the account is pointed at later.
    #[tokio::test]
    async fn allowlists_limits_and_refusals_hold() {
        let (hook, _posts) = testing::http().await;
        let mut smtp = testing::smtp().await;
        let c = cluster(hook, &smtp, true).await;
        let mail = |to: &str| format!(r#"{{"watch":{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{}}}},"actions":{{"m":{{"email":{{"to":"{to}","subject":"s","body":"b"}}}}}}}}}}"#);
        let status = |ran: &str| json(ran).pointer(&["watch_record", "result", "actions"]).and_then(Value::as_array).and_then(|a| a.first().cloned()).unwrap();
        for (setting, to) in [("xpack.notification.email.recipient_allowlist", "outsider@evil.example"), ("xpack.notification.email.account.domain_allowlist", "x@evil.example")] {
            assert_eq!(call(&c, "PUT", "/_cluster/settings", &format!(r#"{{"persistent":{{"{setting}":["ops@example.com","example.com"]}}}}"#)).await.0, 200);
            let a = status(&call(&c, "POST", "/_watcher/watch/_execute", &mail(&format!("ops@example.com,{to}"))).await.1);
            assert_eq!(a.get("status").and_then(Value::as_str), Some("failure"), "{setting}: {}", a.to_json());
            assert!(a.to_json().contains(setting), "{}", a.to_json());
            assert!(smtp.rx.try_recv().is_err(), "{setting}: sent");
            assert_eq!(call(&c, "PUT", "/_cluster/settings", &format!(r#"{{"persistent":{{"{setting}":null}}}}"#)).await.0, 200);
        }
        // An action's own password isn't stored; a reference isn't taken as a value.
        let own = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"simple":{}},"actions":{"m":{"email":{"to":"a@example.com","user":"u","password":"act-pw-8"}}}}"#;
        let (s, body) = call(&c, "PUT", "/_watcher/watch/own", own).await;
        assert!(s == 400 && body.contains("smtp.secure_password"), "{s} {body}");
        let reference = r#"{"persistent":{"xpack.notification.email.account.mail.smtp.secure_password":"roll://proj/prod/SMTP_PASSWORD"}}"#;
        assert_eq!(call(&c, "PUT", "/_cluster/settings", reference).await.0, 400);
        // The rate limit: a burst of 20, the 21st refused before it's sent.
        let many: Vec<String> = (0..21).map(|i| format!(r#"{{"to":"r{i}@example.com"}}"#)).collect();
        let burst = format!(
            r#"{{"watch":{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{"to":[{}]}}}},"actions":{{"m":{{"foreach":"ctx.payload.to","max_iterations":30,"email":{{"to":"{{{{ctx.payload.to}}}}","subject":"s","body":"b"}}}}}}}}}}"#,
            many.join(",")
        );
        let a = status(&call(&c, "POST", "/_watcher/watch/_execute", &burst).await.1);
        let each = a.get("foreach").and_then(Value::as_array).cloned().unwrap();
        assert_eq!(each.iter().filter(|e| e.get("status").and_then(Value::as_str) == Some("success")).count(), 20, "{}", a.to_json());
        assert!(each[20].to_json().contains("es_rejected_execution_exception"), "{}", each[20].to_json());
        let mut sent = 0;
        while smtp.rx.try_recv().is_ok() {
            sent += 1;
        }
        assert_eq!(sent, 20);
        // An action password stored before it was refused isn't kept once the cluster settles
        // its secrets (as it does when it opens).
        let stored = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"simple":{}},"actions":{"m":{"email":{"to":"a@example.com"}}}}"#;
        assert_eq!(call(&c, "PUT", "/_watcher/watch/old?active=false", stored).await.0, 201);
        c.update(|st| {
            let mut rec = st.metadata.xpack.get(super::super::WATCHES, "old").cloned().unwrap();
            if let Some(Value::Obj(e)) = rec.as_object_mut().and_then(|r| r.get_mut("watch")).and_then(|w| w.as_object_mut()).and_then(|w| w.get_mut("actions")).and_then(|a| a.as_object_mut()).and_then(|a| a.get_mut("m")).and_then(|m| m.as_object_mut()).and_then(|m| m.get_mut("email")) {
                e.insert("password".into(), "act-pw-8".into());
            }
            crate::xpack::store::put(st, super::super::WATCHES, "old", rec, 1).map(|_| ())
        })
        .await
        .unwrap();
        assert!(!call(&c, "GET", "/_watcher/watch/old", "").await.1.contains("act-pw-8"), "printed");
        crate::seal::seal_leftovers(&c).await.unwrap();
        assert!(!format!("{:?}", c.state().metadata).contains("act-pw-8"), "still stored");
        // Pointed at another server, the account's password stays with the one it was set for;
        // set again, the answer names the server it's now bound to.
        let c = cluster(hook, &smtp, true).await;
        assert_eq!(call(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.email.account.mail.smtp.host":"localhost"}}"#).await.0, 200);
        let a = status(&call(&c, "POST", "/_watcher/watch/_execute", &mail("ops@example.com")).await.1);
        assert!(a.to_json().contains("set it again"), "{}", a.to_json());
        assert!(smtp.rx.try_recv().is_err(), "sent to the new server");
        let (_, again) = call(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.email.account.mail.smtp.secure_password":"smtp-pw-3"}}"#).await;
        let key = "xpack.notification.email.account.mail.smtp.secure_password";
        assert_eq!(json(&again).get("bound_to").and_then(|b| b.get(key)), Some(&Value::from(format!("localhost:{}", smtp.port))), "{again}");
    }

    /// A scheduled run is bounded whatever its watch asks for (`read_timeout: 3650d` is held to
    /// roll's ceiling), and an unload ends it at once: the run lets go of the cluster, and the
    /// cluster isn't kept by it.
    #[tokio::test]
    async fn an_unload_ends_a_running_watch() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(tokio::sync::Notify::new());
        tokio::spawn({
            let accepted = accepted.clone();
            async move {
                let mut held = Vec::new();
                while let Ok((sock, _)) = listener.accept().await {
                    held.push(sock);
                    accepted.notify_one();
                }
            }
        });
        let mut cfg = ClusterConfig::new("u");
        cfg.unsealed_secrets = true;
        cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
        c.enable_background_tasks();
        let w = format!(r#"{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{}}}},"actions":{{"h":{{"webhook":{{"method":"post","url":"http://127.0.0.1:{port}/x","connection_timeout":"30d","read_timeout":"3650d","body":"b"}}}}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_watcher/watch/slow", &w).await.0, 201);
        let now = crate::time::now_millis();
        super::super::run_due(&c, now).await;
        assert_eq!(super::super::run_due(&c, now + 2 * 3_600_000).await, 1);
        accepted.notified().await;
        assert!(c.xpack.watcher_runs.busy());
        assert_eq!(crate::xpack::abort_runs(&c).await, 1);
        assert!(!c.xpack.watcher_runs.busy());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&c) > 1 && std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert_eq!(Arc::strong_count(&c), 1, "the run still holds the cluster");
    }

    /// Once an unload ended a cluster's runs, the job loop (which runs until the cluster drops)
    /// starts no more: a due watch stays due, and nothing escapes the unload.
    #[tokio::test]
    async fn no_run_starts_after_abort_runs() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });
        let mut cfg = ClusterConfig::new("u");
        cfg.unsealed_secrets = true;
        cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
        c.enable_background_tasks();
        let w = format!(r#"{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{}}}},"actions":{{"h":{{"webhook":{{"method":"post","url":"http://127.0.0.1:{port}/x","body":"b"}}}}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_watcher/watch/late", &w).await.0, 201);
        let now = crate::time::now_millis();
        super::super::run_due(&c, now).await;
        assert_eq!(crate::xpack::abort_runs(&c).await, 0);
        assert_eq!(super::super::run_due(&c, now + 2 * 3_600_000).await, 0, "a run started after the unload ended them");
    }

    /// Past its deadline an execution starts no more actions or `foreach` iterations: nothing is
    /// sent, and the record says why, so the execution is saved with what it did.
    #[tokio::test]
    async fn past_its_deadline_an_execution_sends_nothing_more() {
        let (hook, mut posts) = testing::http().await;
        let mut cfg = ClusterConfig::new("d");
        cfg.unsealed_secrets = true;
        cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let w = json(&format!(
            r#"{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{"items":[1,2]}}}},"actions":{{
            "one":{{"webhook":{{"method":"post","url":"http://127.0.0.1:{hook}/a","body":"b"}}}},
            "each":{{"foreach":"ctx.payload.items","webhook":{{"method":"post","url":"http://127.0.0.1:{hook}/b","body":"b"}}}}}}}}"#
        ));
        let run = super::super::exec::Run {
            cluster: &c,
            watch_id: "late".into(),
            record_id: "late_1".into(),
            execution: crate::time::Instant::from_millis(crate::time::now_millis()),
            triggered_ms: 0,
            scheduled_ms: 0,
            metadata: None,
            modes: crate::json::Map::new(),
            throttle_ms: 0,
            deadline: std::time::Instant::now(),
        };
        let status = json(r#"{"actions":{"one":{},"each":{}}}"#).as_object().cloned().unwrap();
        let out = run.execute(&w, status, None, false).await;
        assert_eq!(out.actions.len(), 2);
        for (id, a) in &out.actions {
            assert_eq!(a.get("status").and_then(Value::as_str), Some("failure"), "{id}: {}", a.to_json());
            assert!(a.to_json().contains("were spent"), "{id}: {}", a.to_json());
        }
        assert!(posts.try_recv().is_err(), "sent past the deadline");
        assert!(out.status.get("actions").is_some_and(|a| a.to_json().contains("were spent")), "not recorded: {:?}", out.status.get("actions"));
    }

    /// Without the private-address setting, accounts pointing at loopback aren't reached, and a
    /// node without a sealing key keeps no secure setting in the clear.
    #[tokio::test]
    async fn private_targets_are_refused() {
        let (hook, mut posts) = testing::http().await;
        let mut smtp = testing::smtp().await;
        let c = cluster(hook, &smtp, false).await;
        let w = json(WATCHES).get("sent").cloned().unwrap();
        let (_, ran) = call(&c, "POST", "/_watcher/watch/_execute", &format!(r#"{{"watch":{}}}"#, w.to_json())).await;
        let actions = json(&ran).pointer(&["watch_record", "result", "actions"]).and_then(Value::as_array).cloned().unwrap();
        for a in &actions {
            assert_eq!(a.get("status").and_then(Value::as_str), Some("failure"), "{}", a.to_json());
            assert!(a.to_json().contains("private address"), "{}", a.to_json());
        }
        assert!(posts.try_recv().is_err() && smtp.rx.try_recv().is_err(), "something was sent");
        let mut keyless = ClusterConfig::new("k");
        keyless.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        let k = Cluster::open(keyless, Arc::new(MemoryStore::new())).await.unwrap();
        let (s, body) = call(&k, "PUT", "/_cluster/settings", &accounts(hook, smtp.port)).await;
        assert_eq!(s, 400, "{body}");
        assert!(body.contains("ROLL_SECRET_KEY"), "{body}");
    }

    /// A server that answers a byte at a time never trips a read timeout: the request's whole
    /// exchange is cut at its connect and read timeouts together.
    #[tokio::test]
    async fn a_dripping_server_is_cut_at_the_requests_deadline() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n").await;
                    for _ in 0..100 {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if sock.write_all(b"x").await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let mut cfg = ClusterConfig::new("d");
        cfg.unsealed_secrets = true;
        cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let hook = format!(r#"{{"watch":{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"simple":{{}}}},"actions":{{"h":{{"webhook":{{"method":"post","url":"http://127.0.0.1:{port}/x","connection_timeout":"1s","read_timeout":"1s","body":"b"}}}}}}}}}}"#);
        let started = std::time::Instant::now();
        let (_, ran) = call(&c, "POST", "/_watcher/watch/_execute", &hook).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "took {:?}", started.elapsed());
        assert!(ran.contains("socket_timeout_exception"), "{ran}");
    }
}

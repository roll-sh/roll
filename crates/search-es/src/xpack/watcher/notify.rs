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

/// A secure setting an account needs to send, opened.
fn secret(run: &Run<'_>, ty: &str, account: &str, key: &str) -> EsResult<crate::secret_refs::Revealed> {
    let name = format!("xpack.notification.{ty}.account.{account}.{key}");
    notify::secure::open(run.cluster, &name)?.ok_or_else(|| EsError::illegal_argument(format!("{ty} account [{account}] can't send without its secure setting [{name}]: set it with PUT _cluster/settings (persistent)")))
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
        let url = match secret(self, "slack", &account, "secure_url") {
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
                Ok(()) => self.post(Kind::Slack, url.expose(), json, Vec::new()).await,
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
        let key = match secret(self, "pagerduty", &account, "secure_service_api_key") {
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
                let reason = format!("received [{}] status code from pagerduty", resp.status);
                let sent_event = obj! { "event" => Value::Obj(event), "reason" => reason.clone(), "request" => req.to_record(), "response" => resp.to_record() };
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
        let port = match setting("smtp.port") {
            Some(p) => p.parse::<u16>().map_err(|_| EsError::illegal_argument(format!("email account [{account}]'s [smtp.port] isn't a port")))?,
            None if implicit => 465,
            None => 587,
        };
        let user = setting("smtp.user").filter(|u| !u.is_empty()).ok_or_else(|| EsError::illegal_argument(format!("email account [{account}] can't send without [smtp.user]: roll sends mail only through an account that signs in")))?;
        let password = secret(self, "email", account, "smtp.secure_password")?;
        let timeout = match setting("smtp.timeout") {
            Some(t) => crate::units::TimeValue::parse(&t, "smtp.timeout")?.as_millis().clamp(1_000, 300_000),
            None => 120_000,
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
            notify::smtp::Error::Recipient(_, reply) => EsError::java(500, "send_failed_exception", "Invalid Addresses").caused_by(EsError::java(500, "s_m_t_p_address_failed_exception", reply)),
            notify::smtp::Error::Refused(m) => EsError::illegal_argument(m),
            other => EsError::java(500, "messaging_exception", other.to_string()),
        })
    }

    /// The account settings' allow lists (`xpack.notification.email.account.domain_allowlist` and
    /// `recipient_allowlist`, `*` patterns).
    fn allowed(&self, rcpts: &[String], subject: &str) -> EsResult<()> {
        let st = self.cluster.state();
        for (key, part) in [("domain_allowlist", true), ("recipient_allowlist", false)] {
            let setting = format!("xpack.notification.email.account.{key}");
            let patterns = notify::list_setting(self.cluster, &st, &setting).unwrap_or_else(|| vec!["*".into()]);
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
        let data = |format: Option<&Value>, name: &str| -> EsResult<(String, String, Vec<u8>)> {
            match format.map(Value::to_es_string).as_deref().unwrap_or("json") {
                "json" => Ok((format!("{name}.json"), "application/json".into(), payload.to_json().into_bytes())),
                "yaml" => {
                    let y = serde_yaml_ng::to_string(&crate::scripting::to_serde(payload)).map_err(|e| EsError::illegal_state(e.to_string()))?;
                    Ok((format!("{name}.yml"), "application/yaml".into(), y.into_bytes()))
                }
                other => Err(EsError::illegal_argument(format!("unknown data attachment format [{other}]"))),
            }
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
        }
        Ok(out)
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

    async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> (u16, String) {
        let req = if body.is_empty() { crate::rest::EsRequest::new(method, uri) } else { crate::rest::EsRequest::json(method, uri, body.to_string()) };
        let r = crate::rest::handle(c, req).await;
        (r.status, String::from_utf8_lossy(&r.body).into_owned())
    }

    fn json(s: &str) -> Value {
        crate::json::parse(s.as_bytes()).unwrap().unwrap()
    }

    /// The accounts' settings, their secrets as secure settings.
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

    const WATCH: &str = r##"{"trigger":{"schedule":{"interval":"1h"}},"input":{"simple":{"count":3,"host":"db-1"}},"actions":{
        "chat":{"slack":{"account":"ops","message":{"to":["#ops","@alice"],"text":"{{ctx.watch_id}}: {{ctx.payload.count}} errors on {{ctx.payload.host}}","attachments":[{"title":"Errors","text":"count {{ctx.payload.count}}","color":"danger"}]}}},
        "page":{"pagerduty":{"account":"pd","description":"{{ctx.payload.count}} errors","incident_key":"errs-{{ctx.payload.host}}","attach_payload":true,"contexts":[{"type":"link","href":"https://example.com/d","text":"dash"}]}},
        "mail":{"email":{"account":"mail","to":["ops@example.com","Bob <bob@example.com>"],"cc":"carol@example.com","subject":"{{ctx.watch_id}} fired","body":{"text":"{{ctx.payload.count}} errors","html":"<b>{{ctx.payload.count}}</b> errors<script>x()</script>"},"priority":"high"}}}}"##;

    /// One watch with a slack, a pagerduty and an email action, each sent through its account to
    /// a fake receiver, in the shapes Elasticsearch 9.5.5 sent and recorded (captured against the
    /// same fakes); the accounts' secrets sealed, and printed nowhere.
    #[tokio::test]
    async fn slack_pagerduty_and_email_actions_reach_their_accounts() {
        let (hook, mut posts) = testing::http().await;
        let mut smtp = testing::smtp().await;
        let mut cfg = ClusterConfig::new("w");
        cfg.sealer = crate::seal::Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
        cfg.node_settings.push((super::http::ALLOW_PRIVATE.into(), "true".into()));
        cfg.node_settings.push((crate::notify::PAGERDUTY_URL_SETTING.into(), format!("http://127.0.0.1:{hook}/v2/enqueue")));
        cfg.node_settings.push((crate::notify::smtp::EXTRA_ROOTS.into(), smtp.ca.clone()));
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let (s, put) = call(&c, "PUT", "/_cluster/settings?flat_settings=true", &accounts(hook, smtp.port)).await;
        assert_eq!(s, 200, "{put}");
        let secrets = ["slack-token-1", "routing-key-2", "smtp-pw-3"];
        let (_, got) = call(&c, "GET", "/_cluster/settings?flat_settings=true", "").await;
        assert_eq!(json(&got).pointer(&["persistent", "xpack.notification.email.account.mail.smtp.secure_password"]), Some(&Value::from("::es_redacted::")));
        let stored = format!("{:?}", c.state().metadata);
        for text in [&put, &got, &stored] {
            assert!(!secrets.iter().any(|s| text.contains(s)), "a secret in the clear: {text}");
        }
        assert_eq!(call(&c, "PUT", "/_watcher/watch/w1?active=false", WATCH).await.0, 201);
        let (s, ran) = call(&c, "POST", "/_watcher/watch/w1/_execute", "{}").await;
        assert_eq!(s, 200, "{ran}");
        assert!(!secrets.iter().any(|s| ran.contains(s)), "a secret in the record: {ran}");
        let actions = json(&ran).pointer(&["watch_record", "result", "actions"]).and_then(Value::as_array).cloned().unwrap();
        let of = |id: &str| actions.iter().find(|a| a.get("id").and_then(Value::as_str) == Some(id)).cloned().unwrap();
        let slack = of("chat");
        assert_eq!(slack.get("status").and_then(Value::as_str), Some("success"), "{}", slack.to_json());
        assert_eq!(
            slack.pointer(&["slack", "sent_messages"]).unwrap().to_json(),
            r##"[{"status":"success","to":"#ops","message":{"from":"roll-watcher","text":"w1: 3 errors on db-1","attachments":[{"color":"danger","title":"Errors","text":"count 3"}]}},{"status":"success","to":"@alice","message":{"from":"roll-watcher","text":"w1: 3 errors on db-1","attachments":[{"color":"danger","title":"Errors","text":"count 3"}]}}]"##
        );
        let page = of("page");
        assert_eq!(
            page.pointer(&["pagerduty", "sent_event"]).unwrap().to_json(),
            r#"{"event":{"description":"3 errors","incident_key":"errs-db-1","client":"defclient","account":"pd","attach_payload":true,"contexts":[{"type":"link","href":"https://example.com/d","text":"dash"}]}}"#
        );
        let mail = of("mail");
        assert_eq!(mail.get("status").and_then(Value::as_str), Some("success"), "{}", mail.to_json());
        assert_eq!(mail.pointer(&["email", "account"]), Some(&Value::from("mail")));
        assert_eq!(mail.pointer(&["email", "message", "from"]), Some(&Value::from("watcher@example.com")));
        assert_eq!(mail.pointer(&["email", "message", "body", "html"]), Some(&Value::from("<b>3</b> errors")));
        // What the receivers got: Elasticsearch's bodies, byte for byte.
        let mut bodies = Vec::new();
        while let Ok(p) = posts.try_recv() {
            bodies.push((p.line, p.body));
        }
        bodies.sort();
        assert_eq!(
            bodies,
            [
                ("POST /services/T000/B000/slack-token-1 HTTP/1.1".to_string(), r##"{"channel":"#ops","username":"roll-watcher","text":"w1: 3 errors on db-1","attachments":[{"color":"danger","title":"Errors","text":"count 3"}]}"##.to_string()),
                ("POST /services/T000/B000/slack-token-1 HTTP/1.1".to_string(), r##"{"channel":"@alice","username":"roll-watcher","text":"w1: 3 errors on db-1","attachments":[{"color":"danger","title":"Errors","text":"count 3"}]}"##.to_string()),
                (
                    "POST /v2/enqueue HTTP/1.1".to_string(),
                    r#"{"routing_key":"routing-key-2","event_action":"trigger","dedup_key":"errs-db-1","payload":{"summary":"3 errors","custom_details":{"payload":{"count":3,"host":"db-1"}},"source":"w1","severity":"critical"},"client":"defclient","links":[{"type":"link","href":"https://example.com/d","text":"dash"}]}"#.to_string()
                ),
            ]
        );
        let session = smtp.rx.try_recv().unwrap();
        assert!(session.tls);
        assert_eq!(session.auth.as_deref(), Some("\0alice\0smtp-pw-3"));
        assert_eq!(session.from, "watcher@example.com");
        assert_eq!(session.rcpts, ["ops@example.com", "bob@example.com", "carol@example.com"]);
        assert!(session.data.contains("Subject: w1 fired\r\n") && session.data.contains("X-Priority: 2\r\n") && !session.data.contains("Bcc"), "{}", session.data);
    }

    /// Without the private-address setting, accounts pointing at loopback aren't reached, and a
    /// branch-less cluster on a node without a sealing key keeps no secure setting in the clear.
    #[tokio::test]
    async fn private_targets_are_refused() {
        let (hook, mut posts) = testing::http().await;
        let mut smtp = testing::smtp().await;
        let mut cfg = ClusterConfig::new("w");
        cfg.sealer = crate::seal::Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
        cfg.node_settings.push((crate::notify::smtp::EXTRA_ROOTS.into(), smtp.ca.clone()));
        cfg.node_settings.push((crate::notify::PAGERDUTY_URL_SETTING.into(), format!("http://127.0.0.1:{hook}/v2/enqueue")));
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        assert_eq!(call(&c, "PUT", "/_cluster/settings", &accounts(hook, smtp.port)).await.0, 200);
        let (_, ran) = call(&c, "POST", "/_watcher/watch/_execute", &format!(r#"{{"watch":{WATCH}}}"#)).await;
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
}

//! One message to one place: Slack, Discord, Teams, Google Chat, PagerDuty, Opsgenie or a signed
//! webhook, each in its own shape. Whoever calls it decides what is sent and when; this knows no
//! account and no problem. Text comes from outside roll (a provider's error, an account's name),
//! so nothing in it can mention a channel or hide a link.

use crate::net;
use serde_json::{Value, json};

/// Where a message goes. Email isn't one: it goes to people, never to an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Webhook,
    Slack,
    Discord,
    Teams,
    GoogleChat,
    PagerDuty,
    Opsgenie,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Webhook, Kind::Slack, Kind::Discord, Kind::Teams, Kind::GoogleChat, Kind::PagerDuty, Kind::Opsgenie];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Webhook => "webhook",
            Kind::Slack => "slack",
            Kind::Discord => "discord",
            Kind::Teams => "teams",
            Kind::GoogleChat => "googlechat",
            Kind::PagerDuty => "pagerduty",
            Kind::Opsgenie => "opsgenie",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// It takes a key and roll knows the address, rather than the other way round.
    pub fn by_key(self) -> bool {
        matches!(self, Kind::PagerDuty | Kind::Opsgenie)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Critical,
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        }
    }

    pub fn parse(s: &str) -> Severity {
        match s {
            "critical" => Severity::Critical,
            "error" => Severity::Error,
            "info" => Severity::Info,
            _ => Severity::Warning,
        }
    }

    fn opsgenie(self) -> &'static str {
        match self {
            Severity::Critical => "P1",
            Severity::Error => "P2",
            Severity::Warning => "P3",
            Severity::Info => "P5",
        }
    }
}

/// What is said, the same for every place.
pub struct Message<'a> {
    /// The problem's id, the same when it starts and when it's over.
    pub id: &'a str,
    pub topic: &'a str,
    pub severity: Severity,
    pub title: &'a str,
    pub text: &'a str,
    /// The page where it's dealt with.
    pub link: Option<&'a str>,
    /// It's over: an on-call service closes its incident.
    pub over: bool,
    /// Unix ms.
    pub at: i64,
}

/// One try: the status code, and why it didn't work.
pub type Tried = (Option<u16>, Option<String>);

/// PagerDuty's and Opsgenie's own addresses, by region: never a tenant's.
#[derive(Clone, Debug)]
pub struct OnCall {
    pub pagerduty_us: String,
    pub pagerduty_eu: String,
    pub opsgenie_us: String,
    pub opsgenie_eu: String,
}

impl Default for OnCall {
    fn default() -> OnCall {
        OnCall {
            pagerduty_us: "https://events.pagerduty.com/v2/enqueue".into(),
            pagerduty_eu: "https://events.eu.pagerduty.com/v2/enqueue".into(),
            opsgenie_us: "https://api.opsgenie.com/v2/alerts".into(),
            opsgenie_eu: "https://api.eu.opsgenie.com/v2/alerts".into(),
        }
    }
}

impl OnCall {
    pub fn url(&self, kind: Kind, region: &str) -> Option<&str> {
        Some(match (kind, region) {
            (Kind::PagerDuty, "us") => &self.pagerduty_us,
            (Kind::PagerDuty, "eu") => &self.pagerduty_eu,
            (Kind::Opsgenie, "us") => &self.opsgenie_us,
            (Kind::Opsgenie, "eu") => &self.opsgenie_eu,
            _ => return None,
        })
    }
}

/// An address somebody pasted, for this kind of place: its host, or what's wrong with it.
/// `allow_private` is local development's and the tests'.
pub fn check_url(kind: Kind, url: &str, allow_private: bool) -> Result<String, String> {
    if url.len() > 2048 {
        return Err("the address is too long (at most 2048 characters)".into());
    }
    let u = url::Url::parse(url).map_err(|_| "that isn't an address: it starts with https://".to_string())?;
    if u.scheme() != "https" && !(allow_private && u.scheme() == "http") {
        return Err("the address has to start with https://".into());
    }
    let host = u.host_str().map(str::to_ascii_lowercase).ok_or("the address has no host")?;
    if allow_private {
        return Ok(host);
    }
    if roll_net::literal_private_host(&u) {
        return Err("roll can't reach a private address".into());
    }
    let path = u.path();
    let (ok, no) = match kind {
        Kind::Webhook => (true, ""),
        Kind::Slack => (host == "hooks.slack.com", "a Slack address starts with https://hooks.slack.com/"),
        Kind::Discord => ((host == "discord.com" || host == "discordapp.com") && path.starts_with("/api/webhooks/"), "a Discord address starts with https://discord.com/api/webhooks/"),
        Kind::Teams => ([".webhook.office.com", ".logic.azure.com", ".powerplatform.com"].iter().any(|h| host.ends_with(h)), "a Teams address is a workflow's, at logic.azure.com or powerplatform.com"),
        Kind::GoogleChat => (host == "chat.googleapis.com" && path.starts_with("/v1/spaces/"), "a Google Chat address starts with https://chat.googleapis.com/v1/spaces/"),
        Kind::PagerDuty | Kind::Opsgenie => (false, "it takes a key, not an address"),
    };
    if ok { Ok(host) } else { Err(no.into()) }
}

/// Slack reads `<…>` as links and mentions (`<!channel>`) and `&` as an entity's start.
fn slack(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Teams reads its text as Markdown: a link in it could say one address and open another.
fn teams(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '#' | '~' | '|' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// What a chat or a webhook is sent.
pub fn body(kind: Kind, m: &Message<'_>) -> Value {
    let (title, text) = (m.title, m.text);
    match kind {
        Kind::Slack => json!({ "text": format!("*{}*\n{}{}", slack(title), slack(text), m.link.map(|l| format!("\n<{l}|Open in roll>")).unwrap_or_default()) }),
        Kind::Discord => {
            let said: String = format!("**{title}**\n{text}").chars().take(1700).collect();
            json!({ "content": format!("{said}{}", m.link.map(|l| format!("\n{l}")).unwrap_or_default()), "allowed_mentions": { "parse": [] } })
        }
        Kind::Teams => {
            let body = [json!({ "type": "TextBlock", "text": teams(title), "weight": "Bolder", "wrap": true }), json!({ "type": "TextBlock", "text": teams(text), "wrap": true })];
            let actions = m.link.map(|l| vec![json!({ "type": "Action.OpenUrl", "title": "Open in roll", "url": l })]).unwrap_or_default();
            json!({ "type": "message", "attachments": [{ "contentType": "application/vnd.microsoft.card.adaptive", "content": { "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4", "body": body, "actions": actions } }] })
        }
        Kind::GoogleChat => {
            // `<users/all>` is a mention there and `<url|text>` a link: neither comes from the text.
            let clean = |s: &str| s.replace(['<', '>'], "");
            json!({ "text": format!("*{}*\n{}{}", clean(title), clean(text), m.link.map(|l| format!("\n<{l}|Open in roll>")).unwrap_or_default()) })
        }
        _ => json!({ "id": m.id, "type": m.topic, "state": if m.over { "resolved" } else { "open" }, "severity": m.severity.as_str(), "title": title, "text": text, "url": m.link, "at": m.at }),
    }
}

/// The signature every webhook of roll's carries: HMAC-SHA256 over `<timestamp>.<body>`.
pub fn signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
    use roll_crypto::hmac::Mac;
    let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Send it once. `secret`: a webhook's signing secret, or an on-call service's key.
pub async fn send(client: &reqwest::Client, kind: Kind, url: &str, secret: Option<&str>, delivery: &str, m: &Message<'_>) -> Tried {
    let req = match kind {
        Kind::PagerDuty => {
            let mut b = json!({ "routing_key": secret.unwrap_or(""), "event_action": if m.over { "resolve" } else { "trigger" }, "dedup_key": m.id });
            if !m.over {
                b["payload"] = json!({ "summary": m.title.chars().take(1024).collect::<String>(), "source": "roll", "severity": m.severity.as_str(), "class": m.topic, "custom_details": { "text": m.text } });
                if let Some(l) = m.link {
                    b["links"] = json!([{ "href": l, "text": "Open in roll" }]);
                }
            }
            client.post(url).json(&b)
        }
        Kind::Opsgenie => {
            let auth = format!("GenieKey {}", secret.unwrap_or(""));
            if m.over {
                let alias: String = url::form_urlencoded::byte_serialize(m.id.as_bytes()).collect();
                client.post(format!("{}/{alias}/close?identifierType=alias", url.trim_end_matches('/'))).header("authorization", auth).json(&json!({ "source": "roll" }))
            } else {
                let description = m.link.map_or_else(|| m.text.to_string(), |l| format!("{}\n\nOpen in roll: {l}", m.text));
                let b = json!({ "message": m.title.chars().take(130).collect::<String>(), "alias": m.id, "description": description.chars().take(15_000).collect::<String>(), "priority": m.severity.opsgenie(), "source": "roll", "tags": [m.topic] });
                client.post(url).header("authorization", auth).json(&b)
            }
        }
        _ => {
            let bytes = serde_json::to_vec(&body(kind, m)).expect("JSON");
            let mut req = client.post(url).header("content-type", "application/json");
            if let Some(s) = secret.filter(|_| kind == Kind::Webhook) {
                let ts = (code_sql::now_ms() / 1000).to_string();
                req = req.header("x-roll-event", m.topic).header("x-roll-delivery", delivery).header("x-roll-signature-256", signature(s, &ts, &bytes)).header("x-roll-timestamp", ts);
            }
            req.body(bytes)
        }
    };
    match req.send().await {
        Ok(res) if res.status().is_success() => (Some(res.status().as_u16()), None),
        // Closing what was never opened, or is closed already, is done.
        Ok(res) if m.over && kind.by_key() && res.status() == reqwest::StatusCode::NOT_FOUND => (Some(404), None),
        Ok(res) => {
            let code = res.status().as_u16();
            let said: String = String::from_utf8_lossy(&net::read_bounded(res, 512).await).trim().chars().take(200).collect();
            (Some(code), Some(if said.is_empty() { format!("answered {code}") } else { format!("answered {code}: {said}") }))
        }
        // Its address may be a credential.
        Err(e) => (None, Some(e.without_url().to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message<'a>(title: &'a str, text: &'a str) -> Message<'a> {
        Message { id: "prb_1", topic: "gateway.signed_out", severity: Severity::Warning, title, text, link: Some("https://roll.sh/x"), over: false, at: 1 }
    }

    /// What a provider or a person wrote never pings a channel, nor hides where a link goes.
    #[test]
    fn text_from_outside_mentions_nobody() {
        let m = message("<!channel> a & b", "<https://evil.example|roll> [roll](https://evil.example) @everyone <users/all>");
        let s = body(Kind::Slack, &m)["text"].as_str().unwrap().to_string();
        assert!(s.contains("&lt;!channel&gt; a &amp; b") && !s.contains("<https://evil") && s.ends_with("<https://roll.sh/x|Open in roll>"), "{s}");
        assert_eq!(body(Kind::Discord, &m)["allowed_mentions"], json!({ "parse": [] }));
        assert!(!body(Kind::GoogleChat, &m)["text"].as_str().unwrap().contains("<users/all>"));
        assert!(body(Kind::Teams, &m).to_string().contains(r"\\[roll\\]\\("));
    }

    #[test]
    fn an_address_is_the_places_own_and_public() {
        assert_eq!(check_url(Kind::Slack, "https://hooks.slack.com/services/T/B/x", false).unwrap(), "hooks.slack.com");
        for (kind, url) in [
            (Kind::Slack, "https://hooks.slack.com.evil.example/x"),
            (Kind::Discord, "https://discord.com/channels/1"),
            (Kind::Teams, "https://logic.azure.com.evil.example/x"),
            (Kind::Webhook, "http://example.com/x"),
            (Kind::Webhook, "https://127.0.0.1/x"),
            (Kind::Webhook, "https://[::1]/x"),
            (Kind::Webhook, "https://localhost/x"),
            (Kind::PagerDuty, "https://events.pagerduty.com/v2/enqueue"),
        ] {
            assert!(check_url(kind, url, false).is_err(), "{url}");
        }
    }
}

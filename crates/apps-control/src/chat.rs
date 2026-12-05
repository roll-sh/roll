//! Answering from Slack or Discord (docs/apps/README.md, "Answering from Slack or Discord"): a
//! project's `chat` notification target posts its events as cards through one of roll code's chat
//! installs ([`crate::integrations::ChatOps`]), with buttons on the ones a person can act on, and
//! a press becomes the route the dashboard's button calls, made as the person who pressed.
//!
//! - **The target** is made only by `POST …/projects/{project}/chat`, by a person who administers
//!   the install too (never a token). It names the install and the channel; the rest is a
//!   target's own (events, filters, the delivery log).
//! - **A card** is kept per target and event (`chat_cards`), so a delivery tried again posts
//!   nothing twice and a press finds what it answers. Removing the target removes its cards.
//! - **A press** comes from roll code's chat ops, which verified it, recorded it once, and took it
//!   only from a member of the install whose chat identity they linked to their roll account
//!   themselves. It's a request through the host's gated API ([`Apps::set_gated`]) with
//!   [`roll_auth::ActAsPerson`]: the gate decides it as that person's session, now. Nothing here
//!   checks who may.
//! - **One press at a time, for what the card showed.** A press takes its card in one write
//!   before it calls (`chat_cards.state`: `open` → `answering`), so two presses make one call; a
//!   refusal gives the card back, an answer keeps it. And the call carries what the card showed,
//!   so the route does nothing when that's no longer so: a build goes live only while it's still
//!   what's next ([`Apps::rollback`]'s check for one at `ready`), a crash loop rolls back only
//!   from the deployment that was live then (`from`), a rollout moves only from the step it was
//!   held at (`share`). A call whose end isn't known (502–504: a hop to the service's owner may
//!   have run it) is never made again: the card stays taken for [`HOLD_MS`].

use crate::integrations::{ChatBinder, ChatButton, ChatCard, ChatError, ChatPress};
use crate::model::{Event, NotifyTarget};
use crate::store::ChatCardRow;
use crate::{Apps, Audit, Code, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

/// Where a `chat` target posts: what its sealed URL holds.
#[derive(Serialize, Deserialize)]
struct Place {
    install: String,
    channel: String,
}

/// The most a press reads of the API's answer.
const MAX_ANSWER: usize = 64 << 10;

/// How long one press holds its card. A press that never said how it ended (its node died, or a
/// hop to the service's owner didn't answer) gives the card back only after this.
const HOLD_MS: i64 = 5 * 60_000;

/// What a button does: its name in a value, its label, and how it's styled.
const ACTIONS: [(&str, &str, &str, bool); 6] = [
    // (event, action, label, danger)
    ("deploy.ready", "approve", "Approve", false),
    ("deploy.ready", "live", "Put live", false),
    ("rollout.waiting", "advance", "Next step", false),
    ("rollout.waiting", "all", "Put it all live", false),
    ("rollout.waiting", "abort", "Roll back", true),
    ("crash_loop", "rollback", "Roll back", true),
];

fn id_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Apps {
    /// `POST …/projects/{project}/chat {install, channel, …}`: a `chat` target, by a person who
    /// administers the install (`by`: none for a token, which may not).
    pub async fn bind_chat(self: &Arc<Self>, project: &str, by: Option<ChatBinder>, body: Value, actor: Option<String>) -> Result<NotifyTarget> {
        let by = by.ok_or_else(|| Error::Forbidden("connecting a chat install to a project is a person's call: signed in, or the operator, never a token".into()))?;
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["install", "channel", "events", "environments", "services", "previews", "escalate"])?;
        let field = |k: &str| o.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        let (install, channel) = (field("install"), field("channel"));
        if !id_ok(&install, 64) {
            return Err(Error::BadRequest("install is one of roll code's chat installs (chi_…: the agents settings' Integrations)".into()));
        }
        if !id_ok(&channel, 64) {
            return Err(Error::BadRequest("channel is the channel's id there (Slack: C…, Discord: its number)".into()));
        }
        let Some(chat) = self.chat_ops() else { return Err(Error::BadRequest("chat isn't set up on this deployment (roll code's chat ops)".into())) };
        let Some(found) = chat.install(&install, &by).await? else {
            return Err(Error::BadRequest(format!("install: no chat install {install} that you administer (the roll code owner that connected it does)")));
        };
        let (events, filters) = self.target_fields(project, &o, None).await?;
        let p = project.to_string();
        {
            let (this, p) = (self.clone(), p.clone());
            tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??;
        }
        let pp = p.clone();
        if self.db(move |s| s.targets(&pp)).await?.len() >= crate::notify::MAX_TARGETS {
            return Err(Error::Refused(Code::LimitReached, format!("a project has at most {} notification targets", crate::notify::MAX_TARGETS)));
        }
        let host = format!("{}: {}", found.platform, found.team);
        let place = serde_json::to_string(&Place { install, channel }).expect("JSON");
        let id = crate::model::new_id("ntf");
        let entry = Audit::project("chat.bound", project, actor, json!({ "target": id, "to": host }));
        self.audited([entry], move |s| s.add_target(&id, &p, "chat", &host, &place, None, &events, &filters, None)).await
    }

    /// The buttons an event's card gets: what a person can do about it from chat.
    async fn chat_buttons(self: &Arc<Self>, card: &str, e: &Event) -> Vec<ChatButton> {
        // An environment that asks for approvals goes live by them; any other waiting build by a
        // person putting it live.
        let approvals = if e.kind == "deploy.ready" {
            let (sid, en) = (e.service.clone(), e.environment.clone());
            self.db(move |s| s.environment(&sid, &en)).await.map(|r| r.approvals > 0).unwrap_or(false)
        } else {
            false
        };
        ACTIONS
            .iter()
            .filter(|(kind, action, ..)| *kind == e.kind && (e.kind != "deploy.ready" || (*action == "approve") == approvals))
            .enumerate()
            .map(|(i, (_, action, label, danger))| ChatButton { label: label.to_string(), value: format!("{card}.{action}"), primary: i == 0 && !danger, danger: *danger })
            .collect()
    }

    /// One try at a `chat` target: the event's card, posted once (a later try finds it posted).
    pub(crate) async fn send_chat(self: &Arc<Self>, t: &NotifyTarget, place: &str, e: &Event, title: &str, text: &str, links: &[(&str, &str)]) -> (Option<u16>, Option<String>) {
        let Ok(place) = serde_json::from_str::<Place>(place) else { return (None, Some("the target's install can't be read".into())) };
        let Some(chat) = self.chat_ops() else { return (None, Some("chat isn't set up on this node".into())) };
        let mut detail = text.to_string();
        for (label, url) in links {
            detail.push_str(&format!("\n{label}: {url}"));
        }
        // A test is no event: a card with no buttons, never kept.
        if e.seq == 0 {
            let card = ChatCard { title: title.to_string(), detail, buttons: Vec::new(), decided: None };
            return match chat.post(&place.install, &place.channel, &card).await {
                Ok(_) => (Some(200), None),
                Err(err) => (None, Some(err.message)),
            };
        }
        let (tid, seq, kind, sid, en, dep, ti, de) = (t.id.clone(), e.seq, e.kind.clone(), e.service.clone(), e.environment.clone(), e.deployment.clone(), title.to_string(), detail);
        // The step a held rollout's card is about: its buttons answer that one only.
        let share = e.data["share"].as_i64().filter(|_| e.kind == "rollout.waiting");
        let row = match self.db(move |s| s.chat_card_for(&tid, seq, &kind, &sid, &en, dep.as_deref(), share, &ti, &de)).await {
            Ok(r) => r,
            Err(err) => return (None, Some(format!("keeping the card: {err}"))),
        };
        if !row.message.is_empty() {
            return (Some(200), None);
        }
        let card = ChatCard { title: row.title.clone(), detail: row.detail.clone(), buttons: self.chat_buttons(&row.id, e).await, decided: None };
        match chat.post(&place.install, &place.channel, &card).await {
            Ok(message) => {
                let id = row.id.clone();
                if let Err(err) = self.db(move |s| s.set_chat_card_message(&id, &message)).await {
                    return (None, Some(format!("keeping the card's message: {err}")));
                }
                (Some(200), None)
            }
            Err(err) => (None, Some(err.message)),
        }
    }

    /// A press on a card's button (roll code's chat ops verified it and named the person): the
    /// route it stands for, called through the gated API as that person, once, for what the card
    /// showed. `Ok(Some(text))` is told to them alone (a refusal changes nothing); an error is
    /// tried again only when `transient`, which nothing is once the call was made.
    pub async fn chat_press(self: &Arc<Self>, press: ChatPress) -> std::result::Result<Option<String>, ChatError> {
        let later = |message: String| ChatError { transient: true, message };
        let Some((card, action)) = press.value.rsplit_once('.') else { return Ok(Some("roll doesn't know this button.".into())) };
        let id = card.to_string();
        let Some(row) = self.db(move |s| s.chat_card(&id)).await.map_err(|e| later(e.to_string()))? else {
            return Ok(Some("This card isn't connected to roll any more (its notification target was removed, or it's more than two weeks old).".into()));
        };
        let tid = row.target.clone();
        let target = self.db(move |s| s.target_secrets(&tid)).await.map_err(|e| later(e.to_string()))?;
        let Some((_, place, _)) = target else { return Ok(Some("This card's notification target was removed.".into())) };
        let Ok(place) = serde_json::from_str::<Place>(&place) else { return Ok(Some("This card's notification target can't be read.".into())) };
        // A card is answered only from the install it was posted through.
        if place.install != press.install {
            return Ok(Some("This card wasn't posted from here.".into()));
        }
        if row.done {
            return Ok(Some("That was already answered.".into()));
        }
        let Some((_, _, label, _)) = ACTIONS.iter().find(|(kind, a, ..)| *kind == row.kind && *a == action) else { return Ok(Some("roll doesn't know this button.".into())) };
        let env = format!("/v1/apps/services/{}/environments/{}", row.service, row.env);
        let dep = row.deployment.clone().unwrap_or_default();
        // What the card showed goes with the call: the route does nothing when it's no longer so.
        let (path, body) = match action {
            "approve" => (format!("{env}/deploys/{dep}/approve"), json!({})),
            // Only while it's still what's next: the route's own check for a build at `ready`.
            "live" => (format!("{env}/deploys/{dep}/rollback"), json!({})),
            // Back from the deployment that was crashing, not from whatever is live by now.
            "rollback" => (format!("{env}/rollback"), json!({ "from": dep })),
            a => (format!("{env}/deploys/{dep}/rollout"), json!({ "action": a, "share": row.share })),
        };
        let Some(api) = self.gated() else { return Err(later("the API isn't wired on this node".into())) };
        // Taken before the call, in one write: of two presses on a card, one calls.
        let cid = row.id.clone();
        let Some(claim) = self.db(move |s| s.claim_chat_card(&cid, HOLD_MS)).await.map_err(|e| later(e.to_string()))? else {
            return Ok(Some("Another press on this card is being answered: look at it again in a moment.".into()));
        };
        let release = |done: bool| {
            let (this, cid, claim) = (self.clone(), row.id.clone(), claim.clone());
            async move {
                if let Err(e) = this.db(move |s| s.release_chat_card(&cid, &claim, done)).await {
                    tracing::warn!(error = %e, "apps: a chat card's state wasn't kept");
                }
            }
        };
        let mut req = match axum::http::Request::builder().method("POST").uri(&path).header("content-type", "application/json").body(axum::body::Body::from(serde_json::to_vec(&body).expect("JSON"))) {
            Ok(r) => r,
            Err(e) => {
                release(false).await;
                return Err(ChatError { transient: false, message: e.to_string() });
            }
        };
        // Who pressed, for the gate (as their session would be, looked up now) and for the hop to
        // the service's owner on a fleet, which signs it and looks them up again there.
        let person = roll_auth::ActAsPerson(press.person.as_str().into());
        req.extensions_mut().insert(roll_cluster::Acting(person.hop()));
        req.extensions_mut().insert(person);
        let res = match tower::ServiceExt::oneshot(api, req).await {
            Ok(r) => r,
            Err(e) => match e {},
        };
        let status = res.status().as_u16();
        let answer: Value = axum::body::to_bytes(res.into_body(), MAX_ANSWER).await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Who pressed, from where: the route's own entry (an approval, a rollback) names the
        // person; this one ties it to the chat user and install it came through.
        let pressed = json!({ "card": row.id, "action": action, "deployment": row.deployment, "install": press.install, "platform": press.platform, "chat_user": press.user, "status": status });
        self.audit("chat.pressed", &row.service, &row.env, Some(press.person.clone()), pressed).await;
        // A hop that didn't answer may have run it on the service's owner: never called again.
        // The card stays taken (two calls at once could both pass the route's checks) and takes
        // a press again after `HOLD_MS`, when the route's checks decide what's left to do.
        if matches!(status, 502..=504) {
            tracing::warn!(card = %row.id, status, "apps: a chat press's call didn't say how it ended");
            return Ok(Some(format!("roll can't tell whether \"{label}\" went through (the API answered {status}). Look in roll before pressing again; this card takes another press in five minutes.")));
        }
        if !(200..300).contains(&status) {
            release(false).await;
            let why = answer["error"].as_str().unwrap_or("it gave no reason");
            return Ok(Some(format!("roll didn't {}: {why}", label.to_lowercase())));
        }
        let (decided, note) = outcome(action, &answer);
        // Answered for good, or (an approval that isn't the last) open for the next person.
        release(decided.is_some()).await;
        self.chat_decided(&row, &place, decided.map(|what| (press.mention.clone(), what)), note).await;
        Ok(None)
    }

    /// The card after a press that worked: answered (no buttons), or its words with what's still
    /// needed (`note`). A card that can't be edited is only logged: the press did what it did.
    async fn chat_decided(self: &Arc<Self>, row: &ChatCardRow, place: &Place, decided: Option<(String, String)>, note: Option<String>) {
        let Some(chat) = self.chat_ops() else { return };
        let detail = match note {
            Some(n) => format!("{}
{n}", row.detail),
            None => row.detail.clone(),
        };
        // An approval that isn't the last keeps its button for the next person.
        let buttons = match &decided {
            Some(_) => Vec::new(),
            None => vec![ChatButton { label: "Approve".into(), value: format!("{}.approve", row.id), primary: true, danger: false }],
        };
        let card = ChatCard { title: row.title.clone(), detail, buttons, decided };
        if let Err(e) = chat.update(&place.install, &place.channel, &row.message, &card).await {
            tracing::warn!(card = %row.id, error = %e.message, "apps: a chat card wasn't edited");
        }
    }
}

/// What a press that worked did to its card: answered with these words, or (an approval that
/// isn't the last) a line under its words while it still waits.
fn outcome(action: &str, answer: &Value) -> (Option<String>, Option<String>) {
    match action {
        "approve" => {
            let (have, needed) = (answer["approved_by"].as_array().map_or(0, Vec::len), answer["needed"].as_u64().unwrap_or(1));
            match (answer["live"].as_str(), answer["waiting"].as_str()) {
                (Some(_), _) => (Some(format!("approved ({have} of {needed}) and put live")), None),
                (None, Some(why)) => (Some(format!("approved ({have} of {needed}), not live yet: {why}")), None),
                (None, None) => (None, Some(format!("{have} of {needed} approvals so far."))),
            }
        }
        "live" => (Some("put live".into()), None),
        "advance" => (Some("moved to the next step".into()), None),
        "all" => (Some("put all live".into()), None),
        "abort" => (Some("rolled back".into()), None),
        _ => (Some("rolled back to the deployment before".into()), None),
    }
}

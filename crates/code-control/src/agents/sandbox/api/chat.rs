//! A signed-in manager's chat can inspect this owner's sandboxes and propose a change.
//! Only a concrete operation is kept, never the incoming JSON, credentials or a route to replay.

use agent_proto::MachineLifetime;
use super::{Body, Desired, find, lifecycle, requested_size, size_json};
use crate::agents::api::manageable;
use crate::bots::{BotCaller, BotRow, credential, requests};
use crate::db::now;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result, hash_token};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

const APPROVAL_SECONDS: i64 = 10 * 60;

pub(super) fn owner(code: &Code, caller: &Caller, name: &str) -> Result<Owner> {
    let Some(bot) = caller.bot() else { return manageable(code, caller, name) };
    let owner = code.owner_or_404(name)?;
    if owner.id != bot.bot.owner_id || !bot.chat.as_ref().is_some_and(|chat| chat.manages) {
        return Err(Error::Forbidden(format!("A bot can inspect {name}'s sandboxes only in a signed-in chat with someone who manages {name}.")));
    }
    Ok(owner)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Create {
        name: String,
        size: String,
        /// When it's deleted by itself; unset: it's kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lifetime: Option<MachineLifetime>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_minutes: Option<u32>,
    },
    Start { id: String },
    Stop { id: String },
    Update { id: String },
    Disk { id: String, gb: Option<u32>, max_gb: Option<u32> },
    Delete { id: String },
}

impl Action {
    /// Resolve the offer again on approval. The card binds the size, price and target seen by
    /// the person, including the precise image for an update. Internal identifiers stay private.
    fn card(&self, code: &Code, o: &Owner) -> Result<Value> {
        let backend = code.sandboxes.backend.as_deref().ok_or_else(|| Error::Unavailable("Sandboxes aren't set up on this server.".into()))?;
        let (verb, warning) = match self {
            Self::Create { .. } => ("Create", "The new sandbox starts immediately."),
            Self::Start { .. } => ("Start", "Running charges resume when it starts."),
            Self::Stop { .. } => ("Stop", "This interrupts running work. A new command can start it again."),
            Self::Update { .. } => ("Update", "The new image discards running processes or the sleep checkpoint. Files on disk are kept."),
            Self::Disk { .. } => ("Change the disk of", "Nothing on it stops. A disk that got larger can't be made smaller again."),
            Self::Delete { .. } => ("Delete", "This permanently deletes the sandbox, its machine and all files on its disk."),
        };
        let (target, size, state) = match self {
            Self::Create { name, size, .. } => (name.clone(), requested_size(code, Some(&json!(size)))?.clone(), Value::Null),
            Self::Start { id } | Self::Stop { id } | Self::Update { id } | Self::Disk { id, .. } | Self::Delete { id } => {
                let mut s = find(code, &o.id, id)?;
                if s.desired == Desired::Deleted {
                    return Err(Error::Conflict(format!("Sandbox {id} is being deleted.")));
                }
                if matches!(self, Self::Update { .. }) && !s.update_available(backend) {
                    return Err(Error::Conflict("No new image is available for this sandbox.".into()));
                }
                if let Self::Disk { gb, max_gb, .. } = self {
                    super::check_disk(code, &o.id, id, *gb, *max_gb)?;
                    s.size.disk_gb = gb.unwrap_or(s.size.disk_gb);
                }
                let state = json!([s.machine_id, s.backend_id, s.account, s.desired, s.image]);
                (format!("{} ({id})", s.name), s.size, state)
            }
        };
        let price = code.sandboxes.rates(&size).info();
        let facts = json!([o.id, o.name, target, size_json(code, &size), backend.name(), backend.image(), state]);
        let stopped = match code.asleep_free_gb(&o.id) {
            Some(gb) => format!("asleep free up to the plan's {gb} GB of disk, then ${}/hour", price.stopped.price_usd),
            None => format!("${}/hour stopped", price.stopped.price_usd),
        };
        let body = format!(
            "{} · {} · {} vCPU · {} GB memory · {} GB disk\n${}/hour running · {stopped}\n{warning}",
            o.name, size.name, size.cpu, size.memory_gb, size.disk_gb, price.running.price_usd
        );
        let body = match self {
            Self::Disk { max_gb: Some(max), .. } => format!("{body}\nIt grows by itself up to {max} GB, at the same price a GB."),
            Self::Create { lifetime: Some(MachineLifetime::IdleMinutes(m)), .. } => format!("{body}\nTemporary: it's deleted after {m} idle minutes."),
            Self::Create { lifetime: Some(MachineLifetime::IdleHours(h)), .. } => {
                let unused = if h % 24 == 0 { format!("{} days", h / 24) } else { format!("{h} hours") };
                format!("{body}\nIt's deleted once nobody has used it for {}.", if *h == 24 { "a day" } else { &unused })
            }
            Self::Create { .. } => format!("{body}\nIt stays until someone deletes it."),
            _ => body,
        };
        Ok(json!({
            "title": format!("{verb} sandbox {target}?"),
            "body": body,
            "options": [{ "id": "approve", "label": verb }, { "id": "decline", "label": "Decline" }],
            "data": { "for": "sandbox", "operation": self, "offer": hash_token(&facts.to_string()) }
        }))
    }
}

pub(super) fn propose(code: &Code, bot: &BotCaller, o: &Owner, action: Action) -> Result<(StatusCode, Json<Value>)> {
    let (Some(chat), Some(turn), Some(person)) = (&bot.chat, &bot.turn, &bot.principal) else { return Err(Error::Unauthorized) };
    let card = action.card(code, o)?;
    let key = format!("sandbox:{turn}:{}", hash_token(&card["data"]["operation"].to_string()));
    requests::approval(code, &chat.session, turn, person, &card, Some(now() + APPROVAL_SECONDS), &key)
}

/// Only the signed-in person who received the card may act on it. Check their authority
/// again even if the original turn has already finished and its token is gone.
pub(crate) fn check(code: &Code, caller: &Caller, o: &Owner, bot: &BotRow) -> Result<()> {
    if o.id != bot.owner_id || !Code::manages(caller, &o.id) {
        return Err(Error::Forbidden("Managing these sandboxes requires the owner's permission.".into()));
    }
    if let Some(person) = &bot.owner_user && !code.person_caller(person)?.is_some_and(|p| Code::manages(&p, &o.id)) {
        return Err(Error::Forbidden("The bot's owner no longer manages these sandboxes.".into()));
    }
    if bot.estop || bot.state != "active" || credential::owner_settings(code.db.sql(), &o.id)?.estop {
        return Err(Error::Conflict("This bot is paused or stopped.".into()));
    }
    Ok(())
}

/// After the atomic claim in requests::answer. The ordinary operations still enforce the
/// machine limit, billing, lifecycle and the backend's own checks.
pub(crate) async fn apply(code: &Arc<Code>, caller: &Caller, o: &Owner, data: &Value) -> Result<Value> {
    let action: Action = serde_json::from_value(data["operation"].clone()).map_err(|_| Error::Invalid("Invalid sandbox request.".into()))?;
    let target_image = code.sandboxes.backend.as_deref().and_then(|b| b.image());
    if action.card(code, o)?["data"]["offer"] != data["offer"] {
        return Err(Error::Conflict("The sandbox, image or price changed. Ask the bot for a new request.".into()));
    }
    let sandbox = match action {
        Action::Create { name, size, lifetime, idle_minutes } => {
            let body = Body(json!({ "name": name, "size": size, "temporary": lifetime, "idle_minutes": idle_minutes }));
            let (_, Json(v)) = super::create(State(code.clone()), caller.clone(), Default::default(), Default::default(), Path(o.name.clone()), body).await?;
            v["sandbox"].clone()
        }
        Action::Start { id } => lifecycle(code, &o.id, &id, Desired::Running).await?.0,
        Action::Stop { id } => lifecycle(code, &o.id, &id, Desired::Stopped).await?.0,
        Action::Disk { id, gb, max_gb } => super::resize_disk(code, &o.id, &id, gb, max_gb).await?.0,
        Action::Update { id } => super::update_image(code, &o.id, &id, target_image.as_deref(), Some(&code.bot_actor(caller))).await?.0,
        Action::Delete { id } => {
            let deleted = super::remove(State(code.clone()), caller.clone(), Path((o.name.clone(), id.clone()))).await?.status() == StatusCode::NO_CONTENT;
            return Ok(json!({ "id": id, "status": if deleted { "deleted" } else { "deleting" } }));
        }
    };
    Ok(json!({ "id": sandbox["id"], "status": sandbox["status"], "error": sandbox["error"], "image_pending": sandbox["image_pending"] }))
}

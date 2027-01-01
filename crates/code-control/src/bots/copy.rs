//! A bot copied to another owner its person manages (docs/code/bots.md §2.4): between their
//! personal space and an org, or two orgs. The copy is a new bot of the other owner, on that owner's
//! computers, model access and repos; the original stays as it is, with its chats.

use super::api::{admin_owner, bot_json, bot_or_404, make_with};
use super::{BotRow, audit, parse_json};
use crate::api::{Body, Via};
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use code_sql::{Conn, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new().route("/v1/code/agents/{owner}/bots/{handle}/copy", post(copy))
}

/// `POST …/bots/{handle}/copy` (`{to, handle?}` → the new `Bot`): who manages both owners, in their
/// session, as what it remembered goes to other people. Along go its looks, role, model where the
/// other owner's computer has it, instructions, what it remembers that isn't about one repo, and its
/// repeating routines, turned off. Its repos, chats, computer, credential and manager stay: they're
/// this owner's.
async fn copy(State(code): State<Arc<Code>>, caller: Caller, via: Via, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let from = admin_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &from, &handle)?;
    code.person_decides(&caller, via, "Copying a bot to another owner", &format!("/dashboard/bots/{}/{}", from.name, bot.handle))?;
    let to = b.get("to").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("to (the owner it's copied to) is required".into()))?;
    let to = admin_owner(&code, &caller, to)?;
    if to.id == from.id {
        return Err(Error::Invalid(format!("@{} is {}'s already", bot.handle, from.name)));
    }
    let person = super::schedules::maker(&code, &caller, None).map_err(|_| Error::Forbidden("a person copies a bot, signed in with their own account".into()))?;
    let (rev, text): (i64, String) =
        code.db.sql().query_row("SELECT rev, text FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT 1", [bot.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut input = json!({
        "handle": b.get("handle").and_then(Value::as_str).unwrap_or(&bot.handle), "display_name": bot.display_name, "role": super::prompt::current_role(&bot),
        "visibility": bot.visibility, "can_lead": bot.can_lead, "provider": bot.provider, "model": bot.model, "effort": bot.effort, "teammates": bot.teammates,
        "github_signin": bot.github_signin, "instructions": super::prompt::current_instructions(&bot, rev, text),
    });
    let avatar = parse_json(&bot.avatar, Value::Null);
    if avatar["kind"] == "generated" {
        // (A face drawn from its name is the same under another owner.)
        input["avatar"] = json!({ "kind": "generated", "seed": avatar["seed"].as_str().unwrap_or(&bot.handle), "color": avatar["color"] });
    }
    // The other owner's computer may not have its model, or its provider at all: what it has then.
    for fields in [&["model", "effort"][..], &["provider"]] {
        match make_with(&code, &caller, &to, None, input.clone(), true, &|_, _| Ok(())) {
            Err(Error::Coded(_, "no_model", _)) => fields.iter().for_each(|f| drop(input.as_object_mut().and_then(|o| o.remove(*f)))),
            Err(e) => return Err(e),
            Ok(_) => break,
        }
    }
    let actor = code.bot_actor(&caller);
    let along = |c: &Conn<'_>, id: &str| -> Result<()> {
        remembered(c, &bot, id, &person)?;
        super::schedules::copy_on(c, &bot, &from.name, (id, &to.id, input["handle"].as_str().unwrap_or_default()), &person)?;
        audit(c, &to.id, Some(id), &actor, "copied", &json!({ "from": format!("{}/{}", from.name, bot.handle) }))?;
        audit(c, &from.id, Some(&bot.id), &actor, "copied_to", &json!({ "to": to.name }))?;
        Ok(())
    };
    let made = make_with(&code, &caller, &to, None, input.clone(), false, &along)?.ok_or_else(|| Error::Internal(anyhow::anyhow!("a made bot is gone")))?;
    Ok((StatusCode::CREATED, Json(bot_json(&code, &made)?)))
}

/// What `bot` remembers that isn't about one repo, in the new bot `to`: as private and as trusted
/// as it was. The turns it learned it in aren't the new one's: `person` brought it.
fn remembered(c: &Conn<'_>, bot: &BotRow, to: &str, person: &str) -> Result<()> {
    let notes: Vec<(String, i64, i64, Option<String>, i64, i64)> = c.query(
        "SELECT text, private, untrusted, confirmed_by, created_at, updated_at FROM bot_memory WHERE bot_id = ? AND repo_id IS NULL ORDER BY created_at, id",
        [bot.id.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    let source = json!({ "kind": "person", "user": person }).to_string();
    for (text, private, untrusted, confirmed, created, updated) in notes {
        c.execute(
            "INSERT INTO bot_memory (id, bot_id, repo_id, text, private, source, created_at, updated_at, edited_by, untrusted, confirmed_by) VALUES (?, ?, NULL, ?, ?, ?, ?, ?, NULL, ?, ?)",
            params![new_id("bmm"), to, text, private, source, created, updated, untrusted, confirmed],
        )?;
    }
    Ok(())
}

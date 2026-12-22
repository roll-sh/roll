//! Where what a bot makes goes (docs/code/bots.md §4.5). Every turn has a **space**: the person's
//! own (their roll code owner) or an org. It's worked out on every request from the turn, never
//! stored on it:
//!
//! 1. a turn on a change or an issue: the subject's repo's owner;
//! 2. a chat: where its person said this chat's things go (`bot_sessions.space`, set by their
//!    answer to a "where" card); else a personal bot's chat is its person's own space; an org
//!    bot's unattended work is the org's; an org bot's attended chat where both places are allowed
//!    is the one case that's really two places, so nothing is guessed: the first thing it makes
//!    asks. A chat's repo never decides its space: it's picked within the space
//!    (`sessions::chat_repo`, none when the space has none), or pinned for one turn.
//!
//! Something made in the turn's space goes ahead, within the person's rights. Anything made in the
//! other space (the person named it, or the bot did) is a card to the person, done as them on their
//! yes ([`approved`]): text in a turn never moves anything across the line. Who pays across it is
//! the org's: a member's own bot in the org's space only while the org takes members' bots
//! (`personal_bots`, as for its repos), and the org's bot in a person's own space only while the
//! org lets its bots do members' own work (`personal_work`, off by default). The person's profile
//! (`profile.rs`) is always theirs and never placed.

use super::{BotCaller, BotRow, OPERATOR};
use crate::model::{OwnerKind, RepoRow};
use crate::{Caller, Code, Error, Result};
use axum::Json;
use axum::http::StatusCode;
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// A turn's space, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The owner new things go to (`own_…`); `None`: the person is asked.
    pub space: Option<String>,
    /// Why, in a word: `subject`, `chosen`, `operator`, `personal_bot`, `unattended`,
    /// `only_place`, `ask`.
    pub why: &'static str,
    /// The person the turn acts for (`own_…`).
    pub person: String,
    /// The places a person may pick between when asked: their own, and the bot's org.
    pub choices: Vec<String>,
}

/// A turn's principal, whether attended, and its session's subject kind, repo and chosen space.
type TurnPlaceRow = (String, bool, String, Option<String>, Option<String>);

/// The turn's space (above), read now.
pub(crate) fn of_turn(code: &Code, bot: &BotRow, turn: &str) -> Result<Place> {
    let row: Option<TurnPlaceRow> = code
        .db
        .sql()
        .query_row(
            "SELECT t.principal, t.attended, s.subject_kind, s.repo_id, s.space FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ? AND s.bot_id = ?",
            params![turn, bot.id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (person, attended, kind, repo, chosen) = row.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
    let repo_owner = |id: &str| code.db.repo_by_id(id).ok().flatten().map(|r| r.owner_id);
    // Where the person may be asked to choose: their own space and the bot's org, each only while
    // the bot may work there (`may_work_in`); with one left there's nothing to ask.
    let mut choices = vec![person.clone()];
    if !bot.personal() && person != OPERATOR {
        choices.push(bot.owner_id.clone());
    }
    choices.retain(|c| may_work_in(code, bot, c).is_ok());
    let at = |space: String, why| Place { space: Some(space), why, person: person.clone(), choices: choices.clone() };
    let repo_owner = repo.as_deref().and_then(repo_owner);
    // A subject decides first. A chat's space never comes from its repo (picked within its space,
    // `sessions::chat_repo`, or pinned for one turn): the person's own choice, then a personal
    // bot's chat is its person's own space, an org bot's work no one waits on is its org's.
    Ok(match (kind.as_str(), repo_owner, chosen) {
        ("change" | "work", Some(o), _) => at(o, "subject"),
        (_, _, Some(c)) => at(c, "chosen"),
        _ if person == OPERATOR => at(bot.owner_id.clone(), "operator"),
        _ if bot.personal() => at(person.clone(), "personal_bot"),
        _ if !attended => at(bot.owner_id.clone(), "unattended"),
        _ if choices.len() == 1 => at(choices[0].clone(), "only_place"),
        _ => Place { space: None, why: "ask", person: person.clone(), choices },
    })
}

/// Where a chat's checkout is picked before its person chose a place: a personal bot's person's
/// own space, an org's bot's own org (its home, whether or not the chat has a place yet: new
/// things still go by [`of_turn`]).
pub(crate) fn chat_home(bot: &BotRow, principal: &str) -> String {
    if bot.personal() && principal != OPERATOR { principal.to_string() } else { bot.owner_id.clone() }
}

/// A space as a person reads it: `{kind: "personal" | "org", owner}` (the owner's name).
pub(crate) fn space_json(code: &Code, owner_id: &str) -> Value {
    let kind = match code.db.owner_by_id(owner_id).ok().flatten().map(|o| o.kind) {
        Some(OwnerKind::Org) => "org",
        _ => "personal",
    };
    json!({ "kind": kind, "owner": code.owner_name_of(owner_id) })
}

/// Whether `owner_id` is an org. A failure to look is an error, never "not an org": the rules that
/// read it would let a bot through where an org's would keep it out.
fn is_org(code: &Code, owner_id: &str) -> Result<bool> {
    Ok(code.db.owner_by_id(owner_id)?.is_some_and(|o| o.kind == OwnerKind::Org))
}

/// Whether the bot may make things in `target` at all, whoever says so: who pays across the line
/// is the org's (§4.5). A refusal the bot reads, never a card the person can't make work.
pub(crate) fn may_work_in(code: &Code, bot: &BotRow, target: &str) -> Result<()> {
    let org_name = |id: &str| code.owner_name_of(id);
    if bot.personal() && target != bot.owner_id && is_org(code, target)? && !super::credential::owner_settings(code.db.sql(), target)?.personal_bots {
        let o = org_name(target);
        return Err(Error::Coded(403, "personal_bots_off", format!("{o} doesn't let members' own bots work in its space. Ask a @{o} bot instead.")));
    }
    if !bot.personal() && !is_org(code, target)? && !super::credential::owner_settings(code.db.sql(), &bot.owner_id)?.personal_work {
        let o = org_name(&bot.owner_id);
        return Err(Error::Coded(
            403,
            "personal_work_off",
            format!("@{} is {o}'s bot and works in {o}'s space: {o} doesn't use its bots for members' own work. Your own bot can do it.", bot.handle),
        ));
    }
    Ok(())
}

/// What a make in `target` comes to.
pub(crate) enum Decision {
    /// The turn's space: go ahead, within the person's rights.
    Here,
    /// The other side of the line, or no place yet: the person's card.
    Ask,
}

/// Whether `target` is one of the places this turn's bot may make anything in, whoever says so: the
/// person's own space, an org's bot's own org, or for a personal bot an org its person is in now.
/// Never another org: 403 `not_your_space`.
fn allowed(code: &Code, bot: &BotRow, person: &str, target: &str) -> Result<()> {
    let members_org = || -> Result<bool> { Ok(is_org(code, target)? && code.person_caller(person)?.is_some_and(|c| matches!(&c, Caller::Owner { orgs, .. } if orgs.get(target).is_some()))) };
    let ok = target == person || target == bot.owner_id || (bot.personal() && members_org()?);
    if ok {
        return Ok(());
    }
    let mut places = vec![format!("@{}'s own space", code.owner_name_of(person))];
    if !bot.personal() {
        places.push(format!("{}'s", code.owner_name_of(&bot.owner_id)));
    }
    Err(Error::Coded(403, "not_your_space", format!("@{} makes things only in {}: never in another org's space.", bot.handle, places.join(" or "))))
}

/// Whether a turn of `bot` for `person` may make anything in `target` at all, whoever says yes:
/// the places it may ever make things ([`allowed`]: never another org's) and the space's own rules
/// ([`may_work_in`]). The gate asks it at every crossing (`Code::turn_may_work_in`).
pub(crate) fn may_place(code: &Code, bot: &BotRow, person: &str, target: &str) -> Result<()> {
    allowed(code, bot, person, target)?;
    may_work_in(code, bot, target)
}

/// Whether a make in `target` (none: "wherever the turn is") is the turn's own, or the person's
/// to decide; and the target it comes to. A turn that holds outside text (`untrusted`) asks for
/// everything. 403 when the bot may not work there at all.
pub(crate) fn decide(code: &Code, bot: &BotRow, place: &Place, target: Option<&str>, untrusted: bool) -> Result<(Decision, Option<String>)> {
    let target = target.map(str::to_string).or_else(|| place.space.clone());
    let Some(t) = target else { return Ok((Decision::Ask, None)) };
    allowed(code, bot, &place.person, &t)?;
    may_work_in(code, bot, &t)?;
    let here = place.space.as_deref() == Some(t.as_str()) && !untrusted;
    Ok((if here { Decision::Here } else { Decision::Ask }, Some(t)))
}

/// Whether a bot keeps standing access to a repo it made in `target`: an org's bot only in its own
/// org's repos, as `PUT …/access` allows (`api::access_input`); a personal bot anywhere its person
/// can write, each request still at the least of its rights (§4.1).
fn keeps_access(bot: &BotRow, target: &str) -> bool {
    bot.personal() || target == bot.owner_id
}

/// The card that asks where (`target` `None`) or asks to cross (`target` the other space), in the
/// turn's session for its person: options `space:<owner name>` and `decline`. `what` says what's
/// made ("the repo notes"), `data` how to make it ([`approved`] reads it).
pub(crate) fn card(code: &Code, me: &BotCaller, place: &Place, target: Option<&str>, what: &str, data: Value) -> Result<(StatusCode, Json<Value>)> {
    let turn = me.turn.as_deref().ok_or_else(|| Error::Coded(403, "not_a_turn", format!("@{} makes things only from one of its turns.", me.bot.handle)))?;
    let session: String = code.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    let label = |id: &str| match id == place.person {
        true => "In your own space".to_string(),
        false => format!("In {}", code.owner_name_of(id)),
    };
    let shown = |o: &str| {
        let who = match data["input"]["visibility"].as_str() {
            Some("public") => "Anyone can read it: it's public.",
            Some("members") => "Only its owner's people see it.",
            _ => "It's private.",
        };
        format!("{o} {who}{}", data["about"].as_str().unwrap_or_default())
    };
    let (title, body, options) = match target {
        None => {
            let mut options: Vec<Value> = place.choices.iter().filter(|c| may_work_in(code, &me.bot, c).is_ok()).map(|c| json!({ "id": format!("space:{}", code.owner_name_of(c)), "label": label(c) })).collect();
            options.push(json!({ "id": "decline", "label": "Don't make it" }));
            (format!("Where should @{} make {what}?", me.bot.handle), shown("Your answer is where this chat's things go from now on."), options)
        }
        Some(t) => {
            let from = place.space.as_deref().map_or_else(|| "this chat".to_string(), |s| match s == place.person {
                true => "your own space".to_string(),
                false => code.owner_name_of(s),
            });
            let to = match t == place.person {
                true => "your own space".to_string(),
                false => code.owner_name_of(t),
            };
            (
                format!("@{} wants to make {what} in {to}", me.bot.handle),
                shown(&format!("This turn works in {from}. Nothing goes into {to} unless you say so.")),
                vec![json!({ "id": format!("space:{}", code.owner_name_of(t)), "label": label(t), "primary": true }), json!({ "id": "decline", "label": "Don't" })],
            )
        }
    };
    // The card's turn: a "where" answered after a fresh start that came after it doesn't set a place.
    let seq: i64 = code.db.sql().query_row("SELECT seq FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    let payload = json!({ "title": title, "body": body, "options": options, "data": { "for": "place", "ask": target.is_none(), "data": data, "by": me.bot.id, "seq": seq } });
    let key = format!("place:{turn}:{}", super::exchanges::hash_of(&payload.to_string()));
    super::requests::approval(code, &session, turn, &place.person, &payload, None, &key)
}

/// `BotRequest.place`: what a placement card asks (`{what, ask, visibility}`), for whoever reads it.
pub(crate) fn place_json(data: &Value) -> Value {
    if data["for"] != "place" {
        return Value::Null;
    }
    json!({ "what": data["data"]["what"], "ask": data["ask"], "visibility": data["data"]["input"]["visibility"] })
}

/// The turn the chat's last fresh start came after (its marker's `after`; 0 for none).
fn fresh_after(code: &Code, session: &str) -> i64 {
    let fresh: Option<String> = code.db.sql().query_row("SELECT fresh FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional().ok().flatten();
    fresh.and_then(|f| serde_json::from_str::<Vec<Value>>(&f).ok()).and_then(|l| l.last().and_then(|m| m["after"].as_i64())).unwrap_or(0)
}

/// A bot's turn makes a repo (`POST /v1/code/repos`; docs/code/bots.md §4.5): private unless it
/// says otherwise, in the turn's space by default (`owner` left out), within its person's rights
/// now, and the bot keeps write access where `PUT …/access` would allow it; anywhere else, with no
/// place yet, or from a turn holding outside text, the person's card (202 `{approval}`). Only an
/// empty repo: connecting or importing one is the person's call.
pub(crate) async fn create_repo(code: &Arc<Code>, caller: &Caller, headers: &axum::http::HeaderMap, input: &Value) -> Result<(StatusCode, Json<Value>)> {
    let me = caller.bot().ok_or(Error::Unauthorized)?;
    let turn = me.turn.as_deref().ok_or_else(|| Error::Coded(403, "not_a_turn", format!("@{} makes repos only from one of its turns.", me.bot.handle)))?;
    if input.get("source").is_some_and(|s| !s.is_null() && s != "native") {
        return Err(Error::Forbidden(format!("@{} makes empty repos: connecting or importing one is a person's call.", me.bot.handle)));
    }
    let place = of_turn(code, &me.bot, turn)?;
    let named = match input.get("owner") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) => Some(code.owner_or_404(n)?.id),
        Some(_) => return Err(Error::Invalid("owner is an owner's name, or left out for the turn's own space".into())),
    };
    let name = input.get("name").and_then(Value::as_str).unwrap_or_default();
    crate::names::repo(name).map_err(Error::Unprocessable)?;
    // Private unless it says public: anything that isn't one of the two is a 400, so what the card
    // shows is what's made.
    let mut input = input.clone();
    match input.get("visibility") {
        None | Some(Value::Null) => input["visibility"] = json!("private"),
        Some(Value::String(v)) if v == "private" || v == "public" => {}
        Some(v) => return Err(Error::Invalid(format!("visibility is \"private\" (the default) or \"public\", not {v}"))),
    }
    let untrusted = super::profile::turn_untrusted(code, me, headers)?.is_some();
    let (decision, target) = decide(code, &me.bot, &place, named.as_deref(), untrusted)?;
    match (decision, target) {
        (Decision::Here, Some(t)) => {
            let repo = make_repo(code, &place.person, &t, &input).await?;
            let acting = super::manage::turn_acting(code, &me.bot, turn)?;
            let keeps = keeps_access(&me.bot, &t);
            code.db.sql().write(|c| -> Result<()> {
                if keeps {
                    c.execute(
                        "INSERT INTO bot_access (bot_id, repo_id, level, granted_by, created_at) VALUES (?, ?, 'write', ?, ?) ON CONFLICT DO NOTHING",
                        params![me.bot.id, repo.id, place.person, crate::db::now()],
                    )?;
                }
                if let Some(a) = &acting {
                    super::manage::receipt(c, a, "repo.created", &repo.id, &format!("Made {} in {}", repo.full_name(), if t == place.person { "your own space" } else { &repo.owner }), &json!({}))?;
                }
                Ok(())
            })?;
            if let Ok(Some(t)) = super::turn::turn_by_id(code.db.sql(), turn) {
                code.push_bot_session(&t.session);
            }
            let view = code.repo_view(caller, &repo).await?;
            Ok((StatusCode::CREATED, Json(serde_json::to_value(view).map_err(|e| Error::Internal(e.into()))?)))
        }
        (_, target) => {
            let what = format!("the repo {name}");
            let mut body = input;
            if let Some(o) = body.as_object_mut() {
                o.remove("owner");
            }
            card(code, me, &place, target.as_deref(), &what, json!({ "make": "repo", "what": what, "input": body }))
        }
    }
}

/// The repo, made as `person` under `target` (`Code::owns` decides, as it would for them).
async fn make_repo(code: &Arc<Code>, person: &str, target: &str, input: &Value) -> Result<RepoRow> {
    let caller = match person {
        OPERATOR => Caller::Admin,
        p => code.person_caller(p)?.ok_or_else(|| Error::Forbidden("The person this turn works for is gone.".into()))?,
    };
    let mut body = input.clone();
    body["owner"] = json!(code.owner_name_of(target));
    code.create_repo(&caller, &body).await.map_err(|e| match e {
        Error::Forbidden(_) => Error::Coded(403, "beyond_your_rights", format!("@{} can't make repos in {}.", code.owner_name_of(person), code.owner_name_of(target))),
        e => e,
    })
}

/// After a person answered a placement card with `space:<owner>`: the thing, made there as them
/// (their rights now, through the same route a person uses), what was made in the answer; and,
/// only when it was made, for a "where" card in a chat that hasn't started fresh since, that place
/// kept as the chat's. Any refusal is the card's outcome (`requests::answer` keeps it on the card).
pub(crate) async fn approved(code: &Arc<Code>, caller: &Caller, session: &str, payload: &Value, option: &str) -> Result<Value> {
    let Some(owner) = option.strip_prefix("space:") else { return Ok(Value::Null) };
    let target = code.owner_or_404(owner)?;
    let data = &payload["data"];
    let by = data["by"].as_str().and_then(|b| super::bot_by_id(code.db.sql(), b).ok().flatten());
    let person = code.bot_actor(caller);
    if let Some(bot) = &by {
        allowed(code, bot, &person, &target.id)?;
        may_work_in(code, bot, &target.id)?;
    }
    let mut made = Value::Null;
    if data["data"]["make"] == "repo" {
        let mut body = data["data"]["input"].clone();
        body["owner"] = json!(target.name);
        let repo = code.create_repo(caller, &body).await?;
        if let Some(bot) = by.as_ref().filter(|b| keeps_access(b, &target.id)) {
            code.db.sql().execute(
                "INSERT INTO bot_access (bot_id, repo_id, level, granted_by, created_at) VALUES (?, ?, 'write', ?, ?) ON CONFLICT DO NOTHING",
                params![bot.id, repo.id, person, crate::db::now()],
            )?;
        }
        made = json!({ "repo": repo.full_name() });
    } else if data["data"]["make"] == "bot" {
        made = json!({ "bot": super::api::make_approved(code, caller, &target, data["data"]["input"].clone())? });
    }
    // Only a card from after the chat's last fresh start sets its place (a fresh start marks the
    // newest turn that had started: the card's own, or a later one).
    let seq = data["seq"].as_i64().unwrap_or(0);
    if data["ask"] == true && fresh_after(code, session) < seq {
        code.db.sql().execute("UPDATE bot_sessions SET space = ? WHERE id = ? AND subject_kind = 'chat'", params![target.id, session])?;
    }
    Ok(made)
}

/// The prompt's part (§4.5): where this turn is, where new things go, and that anything else is
/// the person's yes. `None` for a turn with no place (no token's turn).
pub(crate) fn prompt_part(code: &Code, bot: &BotRow, turn: &str) -> Option<String> {
    let place = of_turn(code, bot, turn).ok()?;
    let person = format!("@{}", code.owner_name_of(&place.person));
    let name = |id: &str| match id == place.person {
        true => format!("{person}'s own space"),
        false => format!("{}'s space (an org)", code.owner_name_of(id)),
    };
    let here = match &place.space {
        Some(s) => format!(
            "You're working in {}: new things you make (repos, bots, projects, databases, secrets, routines) go there by default.",
            name(s)
        ),
        None => {
            let options: Vec<String> = place.choices.iter().map(|c| name(c)).collect();
            format!("This chat has no place yet: it could be {}. Don't guess: the first time you make something, roll asks {person} where, in one short card.", options.join(" or "))
        }
    };
    Some(format!(
        "## Where you are\n\n{here} To make something anywhere else, name its owner: roll asks {person} first with a card, and nothing moves between {person}'s own space and an \
         org's without their yes. A make that answers with an approval is waiting on them: say so in your report, don't retry it."
    ))
}

/// Whose a stored space is, for a session's JSON.
pub(crate) fn session_space(code: &Code, raw: Option<&str>) -> Value {
    raw.map_or(Value::Null, |s| space_json(code, s))
}

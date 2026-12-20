//! A bot uses its owner's GitHub connection (docs/code/bots.md §4.6): it lists the repositories
//! roll's GitHub App reaches through the installation bound to an owner (`github::bindings`: an
//! org bot's org, a personal bot's person's own space, or another place the turn may work in), and
//! asks to import one there. Nobody's own GitHub sign-in is used: the installation's token is read
//! inside roll on each call, and the bot never holds it.
//!
//! - Only the bot's own turn token, for a turn with a person (`principal`), within the bot's switch
//!   (`github_signin`) and its person's roll rights on that owner (reads to list, write to import).
//!   Any turn may list, attended or not: the list is the owner's own data, which its members see.
//! - No installation bound to the owner is a status, not an error: `{status: "install_app"}`, and
//!   one ask per owner for its admins (`github_install_waits`), shown wherever the owner's GitHub
//!   is ([`crate::github::bindings::show`]'s `waiting`). Binding one wakes every waiting bot
//!   ([`installed`]).
//! - An installation the owner hasn't bound (another owner's, or nobody's) answers exactly as a
//!   repository it doesn't reach: `{status: "not_in_connection"}`. Nothing probes across tenants.
//! - Importing is the person's one yes (`place.rs`, §4.5): into the turn's own space an `approval`
//!   card ("Import acme/shop as acme/shop and give @bot write"), otherwise the placement card. The
//!   yes, in their signed-in session, reads everything again, imports through
//!   [`Code::create_repo`] as them, gives the bot access at most their own, records a receipt
//!   (`repo.imported`) and an audit row naming both, and queues the bot's next turn ([`approved`]).

use super::manage::{Acting, receipt};
use super::requests::{self, RequestRow};
use super::sessions::{ChatAsk, queue_chat_turn};
use super::turn::{TurnRow, turn_by_id};
use super::ways::{Queue, queue_turn};
use super::{BotRow, OPERATOR, bot_by_id, level, level_name};
use crate::api::Body;
use crate::bots::comments::Kept;
use crate::db::now;
use crate::github::bindings;
use crate::model::{Owner, RepoRow};
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, RepoPermission, Result, names};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/{handle}/github/repos", get(list))
        .route("/v1/code/agents/{owner}/bots/{handle}/github/import", post(import))
}

/// `bot_requests.payload.data.for` of an import's approval.
const IMPORT: &str = "github_import";

fn refuse(code: &'static str, text: String) -> Error {
    Error::Coded(403, code, text)
}

/// A bot's turn using its owner's GitHub connection: the bot, its turn, the person (`own_…`) as a
/// caller.
struct Using {
    bot: BotRow,
    turn: TurnRow,
    person: String,
    as_person: Caller,
}

/// The caller's own turn, when it may use GitHub now (read on this request).
fn using(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<Using> {
    if code.github_hub().is_none() {
        return Err(Error::NotFound("GitHub (roll's App isn't configured)".into()));
    }
    let Some(me) = caller.bot() else {
        return Err(refuse("not_a_bot", "These are a bot's: a person lists an owner's GitHub repositories with GET /v1/code/owners/{owner}/github/repos.".into()));
    };
    let o = super::api::member_owner(code, caller, owner)?;
    let bot = super::api::bot_or_404(code, &o, handle)?;
    if bot.id != me.bot.id {
        return Err(refuse("not_yours", format!("@{} uses GitHub only for its own turns, not @{}'s.", me.bot.handle, bot.handle)));
    }
    let Some(turn) = me.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()) else {
        return Err(refuse("not_a_turn", format!("@{} uses GitHub only from one of its turns.", bot.handle)));
    };
    if !bot.github_signin {
        let fixer = code.fixer(&bot.owner_id, true);
        return Err(refuse("github_off", format!("@{} doesn't use GitHub. {fixer} can turn it on in its settings.", bot.handle)));
    }
    if turn.principal == OPERATOR {
        return Err(refuse("no_person", format!("@{}'s turn acts for roll's operator: a person asks it, and says yes to an import.", bot.handle)));
    }
    let name = code.owner_name_of(&turn.principal);
    let Some(as_person) = code.person_caller(&turn.principal)? else {
        return Err(refuse("beyond_your_rights", format!("@{} acts for @{name}, who isn't here any more.", bot.handle)));
    };
    let person = turn.principal.clone();
    Ok(Using { bot, turn, person, as_person })
}

#[derive(serde::Deserialize)]
struct ListQuery {
    q: Option<String>,
    into: Option<String>,
}

/// `owner/name` as GitHub spells a repository: two parts of letters, digits, `.`, `-` and `_`.
fn full_name(s: &str) -> Option<String> {
    let (o, n) = s.trim().split_once('/')?;
    let ok = |p: &str| !p.is_empty() && p.len() <= 100 && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    (ok(o) && ok(n)).then(|| format!("{o}/{n}"))
}

/// Where a list or an import goes when the bot doesn't name it: the turn's space, else an org
/// bot's org, else the person's own.
fn default_target(code: &Code, u: &Using) -> Result<String> {
    let place = super::place::of_turn(code, &u.bot, &u.turn.id)?;
    Ok(place.space.unwrap_or_else(|| if u.bot.personal() { u.person.clone() } else { u.bot.owner_id.clone() }))
}

/// The owner `into` names, or [`default_target`]: one the person reads now, and for an org's bot
/// its own org only.
fn target_of(code: &Code, u: &Using, into: Option<&str>) -> Result<Owner> {
    let id = match into.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => code.owner_or_404(n)?.id,
        None => default_target(code, u)?,
    };
    let o = code.db.owner_by_id(&id)?.ok_or_else(|| Error::NotFound("owner".into()))?;
    if !u.bot.personal() && o.id != u.bot.owner_id {
        let org = code.owner_name_of(&u.bot.owner_id);
        return Err(refuse("outside_its_org", format!("@{} is {org}'s bot: it uses {org}'s GitHub, and imports only into {org}.", u.bot.handle)));
    }
    if Code::repo_permission(&u.as_person, &o.id).is_none() {
        let person = code.owner_name_of(&u.person);
        return Err(refuse("beyond_your_rights", format!("@{} acts within @{person}'s rights, and @{person} isn't in {}.", u.bot.handle, o.name)));
    }
    // Whether the bot may work in that space at all (an org that keeps members' own bots out).
    super::place::may_work_in(code, &u.bot, &o.id)?;
    Ok(o)
}

/// `GET /v1/code/agents/{owner}/bots/{handle}/github/repos?q=&into=` (§4.6, "Listing"): what the
/// installations bound to the owner reach, any turn. `{status: "ok", owner, installations,
/// repos, truncated}`; none bound: `{status: "install_app", reason: "not_installed", owner}` (and
/// the owner's one ask for its admins).
async fn list(State(code): State<Arc<Code>>, caller: Caller, Path((owner, handle)): Path<(String, String)>, Query(q): Query<ListQuery>) -> Result<Json<Value>> {
    let u = using(&code, &caller, &owner, &handle)?;
    let target = target_of(&code, &u, q.into.as_deref())?;
    if bindings::of_owner(&code, &target.id)?.is_empty() {
        return Ok(Json(ask_install(&code, &u, &target)?));
    }
    let mut v = match bindings::list(&code, &target.id, q.q.as_deref(), &u.as_person).await {
        Ok(v) => v,
        Err(e) => return Ok(Json(unavailable(&u, e))),
    };
    v["status"] = json!("ok");
    v["owner"] = json!(target.name);
    Ok(Json(v))
}

/// GitHub or roll failing is a status with nothing of the cause (the log has it).
fn unavailable(u: &Using, e: Error) -> Value {
    tracing::warn!(bot = %u.bot.id, error = %e, "a bot's GitHub call failed");
    json!({ "status": "unavailable", "reason": "Couldn't reach GitHub just now. Try again in a while." })
}

/// No installation bound to `target`: the owner's one ask for its admins (kept per owner and chat,
/// woken by [`installed`]). `{status: "install_app", reason: "not_installed", owner}`.
fn ask_install(code: &Code, u: &Using, target: &Owner) -> Result<Value> {
    code.db.write(|c| {
        c.execute(
            "INSERT INTO github_install_waits (owner_id, session_id, bot_id, person, asked_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (owner_id, session_id) DO NOTHING",
            params![target.id, u.turn.session, u.bot.id, u.person, now()],
        )?;
        Ok(())
    })?;
    code.lookups_changed(&target.id, "github");
    let fixer = code.fixer(&target.id, false);
    Ok(json!({
        "status": "install_app",
        "reason": "not_installed",
        "owner": target.name,
        "text": format!("{} hasn't connected GitHub yet: {fixer} installs roll's GitHub App from {}'s settings, and you're woken then.", target.name, target.name),
    }))
}

/// An installation was bound to `owner_id` (`github::bindings::bind`): every bot waiting on it is
/// woken with a turn in the chat or session it asked from, and the waits go.
pub(crate) fn installed(code: &Arc<Code>, owner_id: &str, account: &str) {
    let waits: Vec<(String, String, String)> = code
        .db
        .sql()
        .query("SELECT session_id, bot_id, person FROM github_install_waits WHERE owner_id = ?", [owner_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap_or_default();
    let name = code.owner_name_of(owner_id);
    let at = now();
    for (session, bot_id, person) in waits {
        let Some(bot) = bot_by_id(code.db.sql(), &bot_id).ok().flatten() else { continue };
        let repo = session_repo(code, &session).ok().flatten();
        let message = format!("{name}'s GitHub is connected now (roll's GitHub App on {account}). Carry on: list or import what you needed.");
        let key = format!("github-bound:{owner_id}:{session}:{at}");
        let woke = code.in_write(|c, p| {
            if c.execute("DELETE FROM github_install_waits WHERE owner_id = ? AND session_id = ?", params![owner_id, session])? != 1 {
                return Ok(vec![]);
            }
            carry_on(code, c, p, &session, &key, &bot, &person, repo.as_ref(), None, &message, false)
        });
        if let Err(e) = woke {
            tracing::warn!(owner = owner_id, session = %session, error = %e, "GitHub bound: waking a waiting bot");
        }
        code.push_bot_session(&session);
        code.wake_automations(&bot.owner_id);
    }
}

/// `POST /v1/code/agents/{owner}/bots/{handle}/github/import {repo, installation_id?, into?, name?,
/// level?, visibility?: "private"}` → 202 `{status: "awaiting_approval", request}` (the person's
/// card), 200 `{status: "install_app" | "not_in_connection" | "already_imported" |
/// "unavailable", …}`. Refusals: 403 `beyond_your_rights`, `outside_its_org`, `not_your_space`,
/// `personal_bots_off`, `personal_work_off` (§4.5); 400 `bad_visibility`; 409 `name_taken`.
async fn import(State(code): State<Arc<Code>>, caller: Caller, headers: axum::http::HeaderMap, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let u = using(&code, &caller, &owner, &handle)?;
    let full = b.get("repo").and_then(Value::as_str).and_then(full_name).ok_or_else(|| Error::Invalid("repo is the GitHub repository, \"owner/name\"".into()))?;
    let (gh_owner, gh_repo) = full.split_once('/').unwrap_or_default();
    // A bot may keep it private, or leave it as GitHub has it; making it public is the person's.
    let keep_private = match b.get("visibility") {
        None | Some(Value::Null) => false,
        Some(Value::String(v)) if v == "private" => true,
        Some(_) => {
            return Err(Error::Coded(400, "bad_visibility", "A bot imports a repository private, or as it is on GitHub (leave visibility out): making it public is the person's call.".into()));
        }
    };
    let not_here = || (StatusCode::OK, Json(json!({ "status": "not_in_connection", "repo": full })));
    // Where it goes: the owner whose GitHub connection has it. An installation names that owner
    // (it's bound to one); without one, the owner `into` names or the turn's.
    let into_named = b.get("into").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let (target, installation) = match b.get("installation_id").and_then(Value::as_u64) {
        Some(inst) => {
            let Some(bound) = bindings::bound_to(&code, inst)? else { return Ok(not_here()) };
            // Another owner's connection reads as a repository it doesn't reach, unless the person
            // is in that owner too.
            if Code::repo_permission(&u.as_person, &bound).is_none() {
                return Ok(not_here());
            }
            let o = code.db.owner_by_id(&bound)?.ok_or_else(|| Error::NotFound("owner".into()))?;
            if into_named.is_some_and(|n| !n.eq_ignore_ascii_case(&o.name)) {
                return Ok(not_here());
            }
            (target_of(&code, &u, Some(&o.name))?, inst)
        }
        None => {
            let t = target_of(&code, &u, into_named)?;
            let bound = bindings::of_owner(&code, &t.id)?;
            if bound.is_empty() {
                return Ok((StatusCode::OK, Json(ask_install(&code, &u, &t)?)));
            }
            let pick = bound.iter().find(|x| x.account.eq_ignore_ascii_case(gh_owner)).unwrap_or(&bound[0]).installation_id;
            (t, pick)
        }
    };
    let place = super::place::of_turn(&code, &u.bot, &u.turn.id)?;
    let me = caller.bot().ok_or(Error::Unauthorized)?;
    let untrusted = super::profile::turn_untrusted(&code, me, &headers)?.is_some();
    let (decision, _) = super::place::decide(&code, &u.bot, &place, Some(&target.id), untrusted)?;
    may_import_into(&code, &u, &target)?;
    let name = names::repo(b.get("name").and_then(Value::as_str).unwrap_or(gh_repo)).map_err(Error::Unprocessable)?;
    let asked = match b.get("level") {
        None | Some(Value::Null) => RepoPermission::Write,
        Some(Value::String(l)) => level(l).ok_or_else(|| Error::Invalid("level is read or write".into()))?,
        Some(_) => return Err(Error::Invalid("level is read or write".into())),
    };
    // The installation's own token: nothing about a repository is answered before it shows it.
    let private = match bindings::reach(&code, installation, gh_owner, gh_repo).await {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(not_here()),
        Err(e) => return Ok((StatusCode::OK, Json(unavailable(&u, e)))),
    };
    // Imported already: the bot asks for access to it instead (set_bot_access, the person's yes).
    if let Some(r) = crate::github::linked_repos(&code)?.into_iter().find(|r| crate::github::link_of(r).is_some_and(|l| l.connected && l.matches(&full))) {
        let shown = Code::can_read(&u.as_person, &r).then(|| r.full_name());
        return Ok((StatusCode::OK, Json(json!({ "status": "already_imported", "repo": shown }))));
    }
    if code.db.repo(&target.id, &name)?.is_some() {
        return Err(Error::Coded(409, "name_taken", format!("{}/{name} exists already: pass another name.", target.name)));
    }
    let visibility = if keep_private || private { "private" } else { "public" };
    let shown = if visibility == "public" { "It will be public: anyone can read it, as on GitHub." } else { "It will be private." };
    let lvl = level_name(asked);
    let data = json!({
        "repo": full, "installation_id": installation, "name": name, "level": lvl, "visibility": visibility, "bot": u.bot.id, "person": u.person,
    });
    // Into the other space: the placement card is the person's one yes.
    if !matches!(decision, super::place::Decision::Here) {
        let what = format!("{name} ({visibility}), imported from {full} on GitHub");
        let mut made = data.clone();
        made["make"] = json!("github_import");
        made["what"] = json!(what);
        made["input"] = json!({ "visibility": visibility });
        let (_, Json(v)) = super::place::card(&code, me, &place, Some(&target.id), &what, made)?;
        return Ok((StatusCode::ACCEPTED, Json(json!({ "status": "awaiting_approval", "request": v["approval"] }))));
    }
    let dest = format!("{}/{name}", target.name);
    // A bot with Full access reaches every repo of its owner within its person's rights already.
    let title = if u.bot.full_access {
        format!("Import {full} as {dest} ({visibility}) for @{} (it has Full access)", u.bot.handle)
    } else {
        format!("Import {full} as {dest} ({visibility}) and give @{} {lvl}", u.bot.handle)
    };
    let mut data = data;
    data["for"] = json!(IMPORT);
    data["into"] = json!(target.id);
    let payload = json!({
        "title": title,
        "body": format!("@{} asks to import it through {}'s GitHub connection, then work in it. {shown} Nothing happens unless you approve.", u.bot.handle, target.name),
        "options": [{ "id": "approve", "label": "Import", "primary": true }, { "id": "decline", "label": "Decline" }],
        "data": data,
    });
    let request = card(&code, &u, "approval", &payload)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "awaiting_approval", "request": request }))))
}

/// The turn's open card of `kind` asking what `payload.data` says, or a new one, in one write: its
/// key starts `github:{session}:{turn}:{hash of data}` (as `place::card` keys its own), so asking
/// again in the turn shows the same open card, and once that one's answered or withdrawn, a new one.
/// Its `BotRequest`.
fn card(code: &Code, u: &Using, kind: &str, payload: &Value) -> Result<Value> {
    let base = format!("github:{}:{}:{}", u.turn.session, u.turn.id, super::exchanges::hash_of(&payload["data"].to_string()));
    let fresh = format!("{base}:{}", crate::new_id("k"));
    const OPEN: &str = "SELECT id FROM bot_requests WHERE substr(key, 1, length(?1)) = ?1 AND state = 'open' ORDER BY created_at DESC, id DESC LIMIT 1";
    code.in_write(|c, p| {
        if c.query_row(OPEN, [base.as_str()], |r| r.get::<_, String>(0)).optional()?.is_some() {
            return Ok(vec![]);
        }
        requests::open(c, p, &u.turn.session, Some(&u.turn.id), kind, Some(&u.person), payload, None, None, &fresh)
    })?;
    code.push_bot_session(&u.turn.session);
    let id: String = code.db.sql().query_row(OPEN, [base.as_str()], |r| r.get(0))?;
    let r = requests::by_id(code, &id)?.ok_or_else(|| Error::NotFound(format!("request {id}")))?;
    Ok(requests::request_json(code, &r))
}

/// Whether the turn may import into `into`: an org's bot only into its own org, the bot may work
/// in that space at all (who pays across the line is the org's: `place::may_work_in`, §4.5), and
/// the person may import there now (write on its repos).
fn may_import_into(code: &Code, u: &Using, into: &Owner) -> Result<()> {
    let handle = &u.bot.handle;
    let person = code.owner_name_of(&u.person);
    if !u.bot.personal() && into.id != u.bot.owner_id {
        let org = code.owner_name_of(&u.bot.owner_id);
        return Err(refuse("outside_its_org", format!("@{handle} is {org}'s bot: it imports only into {org}.")));
    }
    super::place::may_work_in(code, &u.bot, &into.id)?;
    if !bindings::may_import(&u.as_person, &into.id) {
        return Err(refuse("beyond_your_rights", format!("@{handle} acts within @{person}'s rights, and @{person} can't write in {}, so it can't import there.", into.name)));
    }
    Ok(())
}

// ── the person's answers ──

/// The import a card asks for: an import card's data, or a placement card's (§4.5) whose make is a
/// GitHub import. `None` for any other card.
pub(crate) fn import_data(data: &Value) -> Option<&Value> {
    match data["for"].as_str() {
        Some(IMPORT) => Some(data),
        Some("place") if data["data"]["make"] == "github_import" => Some(&data["data"]),
        _ => None,
    }
}

/// Before an answer to an import card is kept: only the person the bot asked answers it (the
/// import is in their rights, and their yes; not an admin's for them).
pub(crate) fn check_answer(code: &Code, caller: &Caller, r: &RequestRow, _option: Option<&str>, _text: Option<&str>) -> Result<()> {
    let Some(data) = import_data(&r.payload["data"]) else { return Ok(()) };
    let person = data["person"].as_str().unwrap_or_default();
    // The person as themselves: their own session, or a signed-in roll admin's own (`acting_person`).
    if super::acting_person(caller).as_deref() != Some(person) {
        return Err(refuse("not_your_card", format!("Only @{} answers this: the bot asked them, and imports within their rights.", code.owner_name_of(person))));
    }
    Ok(())
}

/// Inside the answer's write: a declined import is the bot's next turn (an approved import's is
/// queued once it's done: [`approved`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn answered_on(code: &Code, c: &Conn<'_>, promised: &mut Promises, r: &RequestRow, repo: Option<&RepoRow>, option: Option<&str>, _text: Option<&str>) -> code_sql::Result<Vec<Kept>> {
    let Some(data) = import_data(&r.payload["data"]) else { return Ok(vec![]) };
    if option.is_some_and(|o| o == "approve" || o.starts_with("space:")) {
        return Ok(vec![]);
    }
    let person = data["person"].as_str().unwrap_or_default();
    let message = format!("@{} declined importing {}. Say so in your report, and carry on without it.", code.owner_name_of(person), data["repo"].as_str().unwrap_or("the repository"));
    let Some(bot) = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()) else { return Ok(vec![]) };
    carry_on(code, c, promised, &r.session, &format!("answer:{}", r.id), &bot, person, repo, None, &message, true)
}

/// A session's repo, read before a write that queues its next turn.
pub(crate) fn session_repo(code: &Code, session: &str) -> Result<Option<RepoRow>> {
    let id: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional()?.flatten();
    Ok(id.and_then(|id| code.db.repo_by_id(&id).ok().flatten()))
}

/// Inside a write: the bot's next turn in `session`, as its person's (`key`, once): in a chat, a
/// turn of the person's chat (in `works_in` when given, while the bot reaches it); in a change's
/// or an issue's session, a turn there while it's open. Nothing otherwise. `own`: the person's own
/// answer in their signed-in session (their direct, attended chat turn); else a wake-up roll made
/// (an installation bound: [`installed`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn carry_on(code: &Code, c: &Conn<'_>, promised: &mut Promises, session: &str, key: &str, bot: &BotRow, person: &str, repo: Option<&RepoRow>, works_in: Option<&str>, message: &str, own: bool) -> code_sql::Result<Vec<Kept>> {
    if c.query_row("SELECT 1 FROM bot_turns WHERE key = ?", [key], |_| Ok(())).optional()?.is_some() {
        return Ok(vec![]);
    }
    let Some((kind, subject, open)): Option<(String, String, bool)> =
        c.query_row("SELECT subject_kind, subject_id, open FROM bot_sessions WHERE id = ?", [session], |x| Ok((x.get(0)?, x.get(1)?, x.get::<_, i64>(2)? != 0))).optional()?
    else {
        return Ok(vec![]);
    };
    if !open {
        return Ok(vec![]);
    }
    if kind == "chat" {
        if subject != person {
            return Ok(vec![]);
        }
        // The person's own answer in their signed-in session (`check_answer`, `person_decides`) is
        // their direct chat turn, as an answer's words are (`requests::answer`); a wake-up isn't.
        let ask = ChatAsk { bot, person, asked_by: Some(person), principal: person, attended: own, direct: own, origin: "chat", message, model: bot.model.clone(), key, routine: None, carries: None };
        let (turn, event) = queue_chat_turn(c, promised, session, false, &ask)?;
        if let Some(repo) = works_in {
            c.execute("UPDATE bot_turns SET repo_id = ? WHERE id = ?", params![repo, turn])?;
        }
        return Ok(event.into_iter().collect());
    }
    let Some(repo) = repo else { return Ok(vec![]) };
    let origin: String = c
        .query_row("SELECT origin FROM bot_turns WHERE session_id = ? AND origin != ? ORDER BY seq DESC LIMIT 1", params![session, super::turn::CARRY_ON_ORIGIN], |x| x.get(0))
        .optional()?
        .unwrap_or_else(|| "chat".to_string());
    let q = Queue { bot, kind: &kind, subject: &subject, repo, origin: &origin, asked_by: Some(person), principal: person, attended: own, message, key };
    Ok(queue_turn(code, c, promised, &q)?.kept)
}

/// After a person approved an import card (`answer`, in their session): the import through the
/// owner's GitHub connection, everything read again now, as them; then the bot's access to the new repo (at
/// most theirs), the receipt and audit row, and the bot's next turn in the new repo. What happened
/// is the card's `answer.github`: `{repo, level}` or `{error}`. The turn is queued either way, so
/// the bot reports.
pub(crate) async fn approved(code: &Arc<Code>, caller: &Caller, r: &RequestRow, into: Option<&str>) -> Value {
    let Some(data) = import_data(&r.payload["data"]).cloned() else { return json!({ "error": "not an import" }) };
    let person = data["person"].as_str().unwrap_or_default().to_string();
    let outcome = match import_now(code, caller, r, &data, into).await {
        Ok((repo, lvl)) => {
            // A "where" card answered with this import: the chat's place from now on, as
            // `place::approved` keeps it for what it makes.
            if r.payload["data"]["for"] == "place" && r.payload["data"]["ask"] == true {
                let kept = code.db.sql().execute("UPDATE bot_sessions SET space = ? WHERE id = ? AND subject_kind = 'chat'", params![repo.owner_id, r.session]);
                if let Err(e) = kept {
                    tracing::warn!(request = %r.id, error = %e, "a bot's import: keeping the chat's place");
                }
            }
            json!({ "repo": repo.full_name(), "level": lvl })
        }
        // roll's own failures are never shown as they are (they can say anything): the log has them.
        Err(e @ (Error::Internal(_) | Error::Unavailable(_))) => {
            tracing::warn!(request = %r.id, error = %e, "a bot's import failed");
            json!({ "error": "Couldn't import it just now. Ask again in a while." })
        }
        Err(e) => json!({ "error": e.to_string(), "code": match &e { Error::Coded(_, c, _) => Some(*c), _ => None } }),
    };
    let who = code.owner_name_of(&person);
    let gh = data["repo"].as_str().unwrap_or("the repository");
    let (message, works_in) = match (outcome["repo"].as_str(), outcome["level"].as_str()) {
        (Some(full), Some(lvl)) => {
            let id = code.find_repo_following(full.split_once('/').map_or(full, |p| p.0), full.split_once('/').map_or("", |p| p.1)).ok().map(|r| r.id);
            (format!("@{who} approved: {gh} is imported as {full}, and you may {lvl} it (its history may still be coming in). Carry on with what you were asked, in {full}."), id)
        }
        _ => (format!("Importing {gh} failed: {}. Say so in your report.", outcome["error"].as_str().unwrap_or("unknown")), None),
    };
    let bot = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten());
    if let Some(bot) = bot {
        let repo = session_repo(code, &r.session).ok().flatten();
        let queued = code.in_write(|c, p| carry_on(code, c, p, &r.session, &format!("answer:{}", r.id), &bot, &person, repo.as_ref(), works_in.as_deref(), &message, true));
        if let Err(e) = queued {
            tracing::warn!(request = %r.id, error = %e, "a bot's import: queueing its next turn");
        }
        code.push_bot_session(&r.session);
        code.wake_automations(&bot.owner_id);
    }
    outcome
}

/// The import itself (see [`approved`]): the new repo and the level the bot was given.
async fn import_now(code: &Arc<Code>, caller: &Caller, r: &RequestRow, data: &Value, into: Option<&str>) -> Result<(RepoRow, &'static str)> {
    let person = data["person"].as_str().unwrap_or_default();
    let bot = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()).ok_or_else(|| Error::NotFound("the bot is gone".into()))?;
    // What the card's turn could ask is read again now: the switch, whose bot, where it imports.
    if !bot.github_signin {
        return Err(refuse("github_off", format!("@{} no longer uses GitHub.", bot.handle)));
    }
    let into = into.or(data["into"].as_str()).unwrap_or_default();
    let into = code.db.owner_by_id(into)?.ok_or_else(|| Error::NotFound("the owner to import into is gone".into()))?;
    let turn = r.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()).ok_or_else(|| Error::NotFound("the turn that asked is gone".into()))?;
    let as_person = code.person_caller(person)?.ok_or_else(|| Error::NotFound("the person is gone".into()))?;
    let u = Using { bot: bot.clone(), turn, person: person.to_string(), as_person };
    may_import_into(code, &u, &into)?;
    let (gh_owner, gh_repo) = data["repo"].as_str().and_then(|f| f.split_once('/')).ok_or_else(|| Error::Invalid("the card names no repository".into()))?;
    let source = json!({ "installation_id": data["installation_id"], "owner": gh_owner, "repo": gh_repo });
    // The owner's connection now, as the card asked it: unbound since, or no longer reaching it.
    let installation = data["installation_id"].as_u64().unwrap_or_default();
    if bindings::bound_to(code, installation)?.as_deref() != Some(into.id.as_str()) {
        return Err(Error::Coded(409, "not_connected", format!("{}'s GitHub connection changed since: nothing was imported. Ask again.", into.name)));
    }
    let private_now = match bindings::reach(code, installation, gh_owner, gh_repo).await? {
        Some(p) => p,
        None => return Err(Error::Coded(409, "not_in_connection", format!("{}'s GitHub connection doesn't reach it any more: nothing was imported.", into.name))),
    };
    let mut input = json!({ "owner": into.name, "name": data["name"], "source": { "github": source } });
    // Never more open than the card showed, nor than GitHub has it now: public only when both say so.
    input["visibility"] = json!(if data["visibility"] == "public" && !private_now { "public" } else { "private" });
    let repo = code.create_repo(caller, &input).await?;
    // At most the person's own level on it now (a bot never administers).
    let asked = data["level"].as_str().and_then(level).unwrap_or(RepoPermission::Write);
    let lvl = level_name(asked.min(Code::permission_on(&u.as_person, &repo).unwrap_or(RepoPermission::Read)));
    let text = format!("Imported {} as {} ({lvl})", data["repo"].as_str().unwrap_or_default(), repo.full_name());
    // Read now: an admin may have switched it since the card was opened.
    let full = bot_by_id(code.db.sql(), &bot.id)?.is_some_and(|b| b.full_access);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        // A bot with Full access reaches it already; a row would come back if it's ever switched
        // to a selection, so none is written.
        if !full {
            c.execute(
                "INSERT INTO bot_access (bot_id, repo_id, level, granted_by, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (bot_id, repo_id) DO UPDATE SET level = excluded.level, granted_by = excluded.granted_by",
                params![bot.id, repo.id, lvl, person, now()],
            )?;
        }
        let root = super::exchanges::chain_of(c, &u.turn.id)?.0;
        let acting = Acting { bot: bot.clone(), turn: u.turn.clone(), root };
        receipt(c, &acting, "repo.imported", &repo.id, &text, &json!({}))?;
        Ok(())
    })?;
    Ok((repo, lvl))
}

/// A repo's import as a bot's card and receipt show it: `{state: "importing" | "done" | "error",
/// commits, total, error}`, read now; null once nothing is importing (a native repo).
pub(crate) fn import_of(code: &Code, repo_id: &str) -> Value {
    code.db.repo_by_id(repo_id).ok().flatten().and_then(|r| r.import).unwrap_or(Value::Null)
}

/// A repo's import started or ended: the sessions of the turns that imported it (their receipt
/// and their card show its state) are sent again on the owner's agents stream.
pub(crate) fn import_moved(code: &Code, repo_id: &str) {
    let sessions: Vec<String> = code
        .db
        .sql()
        .query("SELECT DISTINCT t.session_id FROM bot_actions a JOIN bot_turns t ON t.id = a.turn_id WHERE a.kind = 'repo.imported' AND a.target = ?", [repo_id], |r| r.get(0))
        .unwrap_or_default();
    for s in sessions {
        code.push_bot_session(&s);
    }
}

/// `BotRequest.github` (docs/code/bots.md §10.6): what a card of this module asks, for the
/// dashboard's buttons; null for any other request.
pub(crate) fn request_github(code: &Code, data: &Value) -> Value {
    let person = || data["person"].as_str().map(|p| code.owner_name_of(p));
    let into = || data["into"].as_str().map(|o| code.owner_name_of(o));
    if data["for"] == "place"
        && let Some(d) = import_data(data)
    {
        return json!({
            "action": "import", "reason": null, "owner": d["person"].as_str().map(|p| code.owner_name_of(p)), "repo": d["repo"], "into": null, "name": d["name"], "level": d["level"],
            "visibility": d["visibility"],
        });
    }
    match data["for"].as_str() {
        Some(IMPORT) => json!({
            "action": "import", "reason": null, "owner": person(), "repo": data["repo"],
            "into": into(), "name": data["name"], "level": data["level"], "visibility": data["visibility"],
        }),
        _ => Value::Null,
    }
}

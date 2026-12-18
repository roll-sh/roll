//! A bot uses its person's GitHub sign-in (docs/code/bots.md §4.6): it lists the repositories the
//! person's own authorization of roll's GitHub App reaches, and asks to import one into a roll
//! code owner the person manages. The authorization is the person's (`github::people`, kept
//! sealed under their own owner) and is opened only inside roll, on each call, exactly as for the
//! person: the bot never holds it, and nothing about it is cached.
//!
//! - Only the bot's own turn token, for a turn with a person (`principal`): a personal bot only for
//!   its own person; an org bot for whoever the turn acts for. The bot's `github_signin` switch must
//!   be on.
//! - Listing is a read: it answers at once. No sign-in, or a dead one, is a status, not an error:
//!   a `github` card in the turn's session ("Connect GitHub so @bot can import repos") that sends
//!   the person through the browser flow (`POST /v1/code/github/me/authorize {request}`); coming
//!   back answers the card and queues the bot's next turn ([`resume`]).
//! - Where it goes is the turn's space (`place.rs`, §4.5): into the turn's own space, importing is
//!   the person's yes on one `approval` card ("Import acme/shop as ana/shop and give @bot write");
//!   into the other space, or with no place yet, it's the placement card itself, whose `space:` yes
//!   imports there. Either yes, in their signed-in session, imports the repository through
//!   [`Code::create_repo_with`] with their authorization (read again then), gives the bot access at
//!   most their own level, records a receipt (`repo.imported`) and an audit row naming both, and
//!   queues the bot's next turn in the new repo ([`approved`]).

use super::manage::{Acting, receipt};
use super::requests::{self, RequestRow};
use super::sessions::{ChatAsk, queue_chat_turn};
use super::turn::{TurnRow, turn_by_id};
use super::ways::{Queue, queue_turn};
use super::{BotRow, OPERATOR, bot_by_id, level, level_name};
use crate::api::Body;
use crate::bots::comments::Kept;
use crate::db::now;
use crate::github::people::{self, Reach, Signin};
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

/// `bot_requests.payload.data.for` of a connect or install card, and of an import's approval.
const CARD: &str = "github";
const IMPORT: &str = "github_import";

fn refuse(code: &'static str, text: String) -> Error {
    Error::Coded(403, code, text)
}

/// A bot's turn using its person's sign-in: the bot, its turn, the person (`own_…`) as a caller.
struct Using {
    bot: BotRow,
    turn: TurnRow,
    person: String,
    as_person: Caller,
}

/// The caller's own turn, when it may use its person's GitHub sign-in now (read on this request).
fn using(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<Using> {
    let Some(me) = caller.bot() else {
        return Err(refuse("not_a_bot", "These are a bot's: a person lists their own GitHub repositories with GET /v1/code/github/me/repos.".into()));
    };
    let o = super::api::member_owner(code, caller, owner)?;
    let bot = super::api::bot_or_404(code, &o, handle)?;
    if bot.id != me.bot.id {
        return Err(refuse("not_yours", format!("@{} uses its own person's GitHub sign-in, not @{}'s.", me.bot.handle, bot.handle)));
    }
    let Some(turn) = me.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()) else {
        return Err(refuse("not_a_turn", format!("@{} uses its person's GitHub sign-in only from one of its turns.", bot.handle)));
    };
    if !bot.github_signin {
        let fixer = code.fixer(&bot.owner_id, true);
        return Err(refuse("github_off", format!("@{} doesn't use its person's GitHub sign-in. {fixer} can turn it on in its settings.", bot.handle)));
    }
    if turn.principal == OPERATOR {
        return Err(refuse("no_person", format!("@{}'s turn acts for roll's operator, who has no GitHub sign-in: a person asks it.", bot.handle)));
    }
    let name = code.owner_name_of(&turn.principal);
    if let Some(u) = &bot.owner_user
        && *u != turn.principal
    {
        let theirs = code.owner_name_of(u);
        return Err(refuse("not_your_signin", format!("@{} is @{theirs}'s own bot: it uses @{theirs}'s GitHub sign-in only for @{theirs}, not for @{name}.", bot.handle)));
    }
    let Some(as_person) = code.person_caller(&turn.principal)? else {
        return Err(refuse("beyond_your_rights", format!("@{} acts for @{name}, who isn't here any more.", bot.handle)));
    };
    let person = turn.principal.clone();
    Ok(Using { bot, turn, person, as_person })
}

#[derive(serde::Deserialize)]
struct ListQuery {
    q: Option<String>,
}

/// `owner/name` as GitHub spells a repository: two parts of letters, digits, `.`, `-` and `_`.
fn full_name(s: &str) -> Option<String> {
    let (o, n) = s.trim().split_once('/')?;
    let ok = |p: &str| !p.is_empty() && p.len() <= 100 && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    (ok(o) && ok(n)).then(|| format!("{o}/{n}"))
}

/// `GET /v1/code/agents/{owner}/bots/{handle}/github/repos?q=` (§4.6, "Listing"). The person's
/// whole list (the repositories they can push to) only reaches their own bot in their own
/// attended chat, from a turn that holds nothing untrusted; an org's bot there gets a picker card
/// instead (`{status: "pick_in_chat", request}`: the person picks in the dashboard and the bot sees
/// only the pick). Anywhere else (a routine, a goal, a change's or an issue's session, outside
/// text), `q` must name one exact `owner/name`, answered only when the person can push to it;
/// otherwise `{status: "ask_in_chat", reason}`. No sign-in, or a dead one: `{status:
/// "connect_github", reason, request}`.
async fn list(State(code): State<Arc<Code>>, caller: Caller, headers: axum::http::HeaderMap, Path((owner, handle)): Path<(String, String)>, Query(q): Query<ListQuery>) -> Result<Json<Value>> {
    let u = using(&code, &caller, &owner, &handle)?;
    let me = caller.bot().ok_or(Error::Unauthorized)?;
    let untrusted = super::profile::turn_untrusted(&code, me, &headers)?.is_some();
    let in_chat = me.chat.is_some() && !untrusted;
    let exact = q.q.as_deref().and_then(full_name).map(|n| n.to_ascii_lowercase());
    if exact.is_none() {
        if !in_chat {
            let reason = if untrusted { "untrusted" } else { "not_in_chat" };
            return Ok(Json(json!({ "status": "ask_in_chat", "reason": reason })));
        }
        if !u.bot.personal() {
            return Ok(Json(pick(&code, &u)?));
        }
    }
    let filter = exact.as_deref().or(q.q.as_deref());
    let mut v = match people::list_for(&code, &u.person, filter).await? {
        Signin::Ready(v) => v,
        Signin::Missing => return Ok(Json(connect(&code, &u, "not_connected", None)?)),
        Signin::Expired => return Ok(Json(connect(&code, &u, "expired", None)?)),
    };
    withdraw_connect(&code, &u)?;
    let rows: Vec<Value> = v["repos"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        // Only what the person can push to: a read-only row can't be imported, and is theirs alone.
        .filter(|r| r["can_import"] == true)
        .filter(|r| exact.as_deref().is_none_or(|e| r["full_name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(e))))
        .map(|mut r| {
            let readable = r["connected_repo"].as_str().and_then(|n| n.split_once('/')).and_then(|(o, n)| code.find_repo(o, n).ok()).is_some_and(|repo| Code::can_read(&u.as_person, &repo));
            if !readable {
                r["connected_repo"] = Value::Null;
            }
            r
        })
        .collect();
    if exact.is_some() && rows.is_empty() {
        return Ok(Json(json!({ "status": "ask_in_chat", "reason": "not_reachable" })));
    }
    // The installations shown are only those of the rows shown.
    let shown: Vec<Value> = v["installations"].as_array().cloned().unwrap_or_default().into_iter().filter(|i| rows.iter().any(|r| r["installation_id"] == i["id"])).collect();
    v["repos"] = json!(rows);
    v["installations"] = json!(shown);
    v["status"] = json!("ok");
    Ok(Json(v))
}

/// An org's bot in its person's chat: the person picks one of their own repositories in the
/// dashboard (`GithubCard.action` `pick`, answered `{option: "pick", text: "owner/name"}`), so the
/// org's machine never reads their list. `{status: "pick_in_chat", request}`.
fn pick(code: &Code, u: &Using) -> Result<Value> {
    let handle = &u.bot.handle;
    let payload = json!({
        "title": format!("Pick a GitHub repository for @{handle}"),
        "body": format!("@{handle} is {}'s bot: it sees only the repository you pick, never your list.", code.owner_name_of(&u.bot.owner_id)),
        "options": [{ "id": "pick", "label": "Pick a repository", "primary": true }, { "id": "decline", "label": "Not now" }],
        "data": { "for": CARD, "action": "pick", "reason": null, "repo": null, "bot": u.bot.id, "person": u.person },
    });
    let request = card(code, u, "github", &payload)?;
    Ok(json!({ "status": "pick_in_chat", "request": request }))
}

/// The person's card asking them to connect GitHub (`not_connected`, `expired`) or to install
/// roll's App where the repository is (`install`, with `repo`): `{status, reason, request}`.
fn connect(code: &Code, u: &Using, reason: &str, repo: Option<&str>) -> Result<Value> {
    let handle = &u.bot.handle;
    let (status, action, title, body) = match reason {
        "install" => (
            "install_app",
            "install",
            format!("Install roll's GitHub app on {} so @{handle} can import it", repo.unwrap_or("the repository")),
            format!("Your GitHub sign-in doesn't reach {} through roll's GitHub app. Install the app there (or give it that repository), then @{handle} carries on.", repo.unwrap_or("it")),
        ),
        "expired" => ("connect_github", "connect", format!("Connect GitHub again so @{handle} can import repos"), format!("Your GitHub sign-in expired. Connect GitHub again, then @{handle} carries on.")),
        _ => ("connect_github", "connect", format!("Connect GitHub so @{handle} can import repos"), format!("@{handle} uses your own GitHub sign-in to find and import your repositories. Connect GitHub, then it carries on.")),
    };
    let payload = json!({
        "title": title,
        "body": body,
        "options": [{ "id": "done", "label": "Done, carry on", "primary": true }, { "id": "decline", "label": "Not now" }],
        "data": { "for": CARD, "action": action, "reason": reason, "repo": repo, "bot": u.bot.id, "person": u.person },
    });
    let request = card(code, u, "github", &payload)?;
    Ok(json!({ "status": status, "reason": reason, "request": request }))
}

/// The person's sign-in works: a connect card it left open in the turn's session (connected
/// elsewhere, not through the card) is withdrawn.
fn withdraw_connect(code: &Code, u: &Using) -> Result<()> {
    let open: Vec<String> = requests::of_session(code, &u.turn.session)?
        .into_iter()
        .filter(|r| r.kind == "github" && r.state == "open" && r.payload["data"]["action"] == "connect" && r.payload["data"]["person"].as_str() == Some(u.person.as_str()))
        .map(|r| r.id)
        .collect();
    if open.is_empty() {
        return Ok(());
    }
    code.in_write(|c, p| {
        let kept = super::events::requests(c, p, &open, "withdrawn")?;
        for id in &open {
            c.execute("UPDATE bot_requests SET state = 'withdrawn' WHERE id = ? AND state = 'open'", [id.as_str()])?;
        }
        Ok(kept)
    })?;
    code.push_bot_session(&u.turn.session);
    Ok(())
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

/// `POST /v1/code/agents/{owner}/bots/{handle}/github/import {repo, installation_id, into?, name?,
/// level?, visibility?: "private"}` → 202 `{status: "awaiting_approval", request}` (the person's
/// card), 202 `{status: "connect_github" | "install_app", reason, request}`, or 200 `{status:
/// "already_imported", repo}` (only once the person's sign-in showed it pushable). Refusals: 403
/// `beyond_your_rights`, `outside_its_org`, `not_your_space`, `personal_bots_off`,
/// `personal_work_off` (§4.5), `no_push`; 400 `bad_visibility`; 409 `name_taken`.
async fn import(State(code): State<Arc<Code>>, caller: Caller, headers: axum::http::HeaderMap, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let u = using(&code, &caller, &owner, &handle)?;
    let full = b.get("repo").and_then(Value::as_str).and_then(full_name).ok_or_else(|| Error::Invalid("repo is the GitHub repository, \"owner/name\"".into()))?;
    let (gh_owner, gh_repo) = full.split_once('/').unwrap_or_default();
    let installation_id = b.get("installation_id").and_then(Value::as_u64).ok_or_else(|| Error::Invalid("installation_id is required: the one list_github_repos gives the repository".into()))?;
    // A bot may keep it private, or leave it as GitHub has it; making it public is the person's.
    let keep_private = match b.get("visibility") {
        None | Some(Value::Null) => false,
        Some(Value::String(v)) if v == "private" => true,
        Some(_) => {
            return Err(Error::Coded(400, "bad_visibility", "A bot imports a repository private, or as it is on GitHub (leave visibility out): making it public is the person's call.".into()));
        }
    };
    // Where it goes: the turn's space unless `into` names another (§4.5); an org's bot only ever
    // into its own org, where it keeps the access it's given.
    let mut named = match b.get("into").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => Some(code.owner_or_404(n)?.id),
        None => None,
    };
    if !u.bot.personal() {
        if named.as_deref().is_some_and(|n| n != u.bot.owner_id) {
            let org = code.owner_name_of(&u.bot.owner_id);
            return Err(refuse("outside_its_org", format!("@{} is {org}'s bot: it imports only into {org}. Your own bot imports into your own space.", u.bot.handle)));
        }
        named = Some(u.bot.owner_id.clone());
    }
    let place = super::place::of_turn(&code, &u.bot, &u.turn.id)?;
    let me = caller.bot().ok_or(Error::Unauthorized)?;
    let untrusted = super::profile::turn_untrusted(&code, me, &headers)?.is_some();
    let (decision, target) = super::place::decide(&code, &u.bot, &place, named.as_deref(), untrusted)?;
    let into = match &target {
        Some(t) => {
            let o = code.db.owner_by_id(t)?.ok_or_else(|| Error::NotFound("owner".into()))?;
            may_import_into(&code, &u, &o)?;
            Some(o)
        }
        None => None,
    };
    let name = names::repo(b.get("name").and_then(Value::as_str).unwrap_or(gh_repo)).map_err(Error::Unprocessable)?;
    let asked = match b.get("level") {
        None | Some(Value::Null) => RepoPermission::Write,
        Some(Value::String(l)) => level(l).ok_or_else(|| Error::Invalid("level is read or write".into()))?,
        Some(_) => return Err(Error::Invalid("level is read or write".into())),
    };
    let spec = crate::github::spec(&json!({ "installation_id": installation_id, "owner": gh_owner, "repo": gh_repo }))?;
    let person = code.owner_name_of(&u.person);
    // The person's sign-in first: nothing about a repository is answered before it shows it to them.
    let private = match people::reach(&code, &u.person, &spec).await? {
        Signin::Missing => return Ok((StatusCode::ACCEPTED, Json(connect(&code, &u, "not_connected", None)?))),
        Signin::Expired => return Ok((StatusCode::ACCEPTED, Json(connect(&code, &u, "expired", None)?))),
        Signin::Ready(Reach::Unseen | Reach::NotInstalled) => return Ok((StatusCode::ACCEPTED, Json(connect(&code, &u, "install", Some(&full))?))),
        // What the person can only read is theirs to know: a turn holding outside text, or an org's
        // bot, hears the same as for a repository they can't see at all.
        Signin::Ready(Reach::ReadOnly) if untrusted || !u.bot.personal() => {
            return Ok((StatusCode::ACCEPTED, Json(connect(&code, &u, "install", Some(&full))?)));
        }
        Signin::Ready(Reach::ReadOnly) => {
            return Err(refuse("no_push", format!("@{person} can't push to {full} on GitHub: importing it makes roll its landing authority, so it needs write access.")));
        }
        Signin::Ready(Reach::Pushable { private }) => private,
    };
    withdraw_connect(&code, &u)?;
    // Imported already: the bot asks for access to it instead (set_bot_access, the person's yes).
    if let Some(r) = crate::github::linked_repos(&code)?.into_iter().find(|r| crate::github::link_of(r).is_some_and(|l| l.connected && l.matches(&full))) {
        let shown = Code::can_read(&u.as_person, &r).then(|| r.full_name());
        return Ok((StatusCode::OK, Json(json!({ "status": "already_imported", "repo": shown }))));
    }
    if let Some(into) = &into
        && code.db.repo(&into.id, &name)?.is_some()
    {
        return Err(Error::Coded(409, "name_taken", format!("{}/{name} exists already: pass another name.", into.name)));
    }
    let visibility = if keep_private || private { "private" } else { "public" };
    let shown = if visibility == "public" { "It will be public: anyone can read it, as on GitHub." } else { "It will be private." };
    let lvl = level_name(asked);
    let data = json!({
        "repo": full, "installation_id": installation_id, "name": name, "level": lvl, "visibility": visibility, "bot": u.bot.id, "person": u.person,
    });
    // Into the other space, or with no place yet: the placement card is the person's one yes.
    let into = match (decision, into) {
        (super::place::Decision::Here, Some(into)) => into,
        (_, into) => {
            let what = format!("{name} ({visibility}), imported from {full} on GitHub");
            let mut made = data.clone();
            made["make"] = json!("github_import");
            made["what"] = json!(what);
            made["input"] = json!({ "visibility": visibility });
            let (_, Json(v)) = super::place::card(&code, me, &place, into.as_ref().map(|o| o.id.as_str()), &what, made)?;
            return Ok((StatusCode::ACCEPTED, Json(json!({ "status": "awaiting_approval", "request": v["approval"] }))));
        }
    };
    let target = format!("{}/{name}", into.name);
    // A bot with Full access reaches every repo of its owner within its person's rights already.
    let title = if u.bot.full_access {
        format!("Import {full} as {target} ({visibility}) for @{} (it has Full access)", u.bot.handle)
    } else {
        format!("Import {full} as {target} ({visibility}) and give @{} {lvl}", u.bot.handle)
    };
    let mut data = data;
    data["for"] = json!(IMPORT);
    data["into"] = json!(into.id);
    let payload = json!({
        "title": title,
        "body": format!("@{} asks to import it with your GitHub sign-in, then work in it. {shown} Nothing happens unless you approve.", u.bot.handle),
        "options": [{ "id": "approve", "label": "Import", "primary": true }, { "id": "decline", "label": "Decline" }],
        "data": data,
    });
    let request = card(&code, &u, "approval", &payload)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "awaiting_approval", "request": request }))))
}

/// Whether the turn may import into `into`: an org's bot only into its own org, the bot may work
/// in that space at all (who pays across the line is the org's: `place::may_work_in`, §4.5), and
/// the person manages it now.
fn may_import_into(code: &Code, u: &Using, into: &Owner) -> Result<()> {
    let handle = &u.bot.handle;
    let person = code.owner_name_of(&u.person);
    if !u.bot.personal() && into.id != u.bot.owner_id {
        let org = code.owner_name_of(&u.bot.owner_id);
        return Err(refuse("outside_its_org", format!("@{handle} is {org}'s bot: it imports only into {org}.")));
    }
    super::place::may_work_in(code, &u.bot, &into.id)?;
    if !Code::manages(&u.as_person, &into.id) {
        return Err(refuse("beyond_your_rights", format!("@{handle} acts within @{person}'s rights, and @{person} doesn't manage {}, so it can't import there.", into.name)));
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

/// Before an answer to a card of this module is kept: only the person whose sign-in it is
/// answers it (not an admin for them: their GitHub authorization is theirs to use).
/// A picker card's `pick` names one repository in `text` (`owner/name`).
pub(crate) fn check_answer(code: &Code, caller: &Caller, r: &RequestRow, option: Option<&str>, text: Option<&str>) -> Result<()> {
    let data = &r.payload["data"];
    let Some(data) = import_data(data).or((data["for"] == CARD).then_some(data)) else { return Ok(()) };
    let person = data["person"].as_str().unwrap_or_default();
    if !matches!(caller, Caller::Owner { id, bot: None, .. } if id == person) {
        return Err(refuse("not_your_signin", format!("Only @{} answers this: it's their GitHub sign-in.", code.owner_name_of(person))));
    }
    if data["action"] == "pick" && option == Some("pick") && text.and_then(full_name).is_none() {
        return Err(Error::Coded(400, "bad_pick", "Pick one repository: its text is \"owner/name\".".into()));
    }
    Ok(())
}

/// Inside the answer's write: a connect or install card's answer, or a declined import, is the
/// bot's next turn (an approved import's is queued once it's done: [`approved`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn answered_on(code: &Code, c: &Conn<'_>, promised: &mut Promises, r: &RequestRow, repo: Option<&RepoRow>, option: Option<&str>, text: Option<&str>) -> code_sql::Result<Vec<Kept>> {
    let (data, import) = match import_data(&r.payload["data"]) {
        Some(d) => (d, true),
        None => (&r.payload["data"], false),
    };
    let person = data["person"].as_str().unwrap_or_default();
    let who = code.owner_name_of(person);
    let yes = option.is_some_and(|o| o == "approve" || o.starts_with("space:"));
    let message = match (import, data["for"].as_str(), option) {
        (true, ..) if yes => return Ok(vec![]),
        (true, ..) => format!("@{who} declined importing {}. Say so in your report, and carry on without it.", data["repo"].as_str().unwrap_or("the repository")),
        (false, Some(CARD), Some("pick")) if data["action"] == "pick" => match text.and_then(full_name) {
            Some(n) => format!("@{who} picked {n} from their GitHub repositories. Look it up with list_github_repos (query \"{n}\") and import it with import_github_repo."),
            None => return Ok(vec![]),
        },
        (false, Some(CARD), Some("decline")) if data["action"] == "pick" => format!("@{who} chose not to pick a repository now. Report what's waiting on it."),
        (false, Some(CARD), Some("decline")) => format!("@{who} chose not to connect GitHub now. Report what you couldn't do without it."),
        (false, Some(CARD), _) => format!("@{who} says GitHub is ready. Carry on: list or import what you needed."),
        _ => return Ok(vec![]),
    };
    let Some(bot) = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()) else { return Ok(vec![]) };
    carry_on(code, c, promised, r, &bot, person, repo, None, &message)
}

/// `POST /v1/code/github/me/authorize {request}` (and `/install`): the card a trip answers, for the
/// owner the trip is for. 404 unless it's an open card of this module for that owner's person.
pub(crate) fn trip_request(code: &Code, owner_id: &str, id: &str) -> Result<String> {
    let not_found = || Error::NotFound(format!("request {id}"));
    let r = requests::by_id(code, id)?.ok_or_else(not_found)?;
    if r.kind != "github" || r.state != "open" || r.for_user.as_deref() != Some(owner_id) || r.payload["data"]["person"].as_str() != Some(owner_id) {
        return Err(not_found());
    }
    Ok(r.id)
}

/// A trip a card started came back (`connected`, `installed`, `requested`): the card is answered
/// by its person and the bot's next turn queued, in one write. Nothing when the card is no longer
/// open (answered in the chat meanwhile).
pub(crate) fn resume(code: &Code, id: &str, owner_id: &str, outcome: &str) -> Result<()> {
    let Some(r) = requests::by_id(code, id)? else { return Ok(()) };
    if r.kind != "github" || r.for_user.as_deref() != Some(owner_id) {
        return Ok(());
    }
    let data = &r.payload["data"];
    let Some(bot) = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()) else { return Ok(()) };
    let repo = session_repo(code, &r.session)?;
    let who = code.owner_name_of(owner_id);
    let message = match outcome {
        "connected" => {
            let login = people::login_of(code, owner_id)?.map(|l| format!(" (as {l} on GitHub)")).unwrap_or_default();
            format!("@{who} connected GitHub{login}. Carry on: list or import what you needed.")
        }
        "requested" => format!("@{who} asked their GitHub organisation's owners to install roll's GitHub app. Until they do, report what's waiting on it."),
        _ => format!("@{who} installed roll's GitHub app. Carry on: list or import what you needed."),
    };
    let at = now();
    code.in_write(|c, p| {
        let n = c.execute(
            "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
            params![json!({ "option": outcome, "text": null }).to_string(), owner_id, at, r.id],
        )?;
        if n != 1 {
            return Ok(vec![]);
        }
        let mut kept: Vec<Kept> = super::events::request(c, p, &r.session, "answered", &r.id)?.into_iter().collect();
        kept.extend(carry_on(code, c, p, &r, &bot, owner_id, repo.as_ref(), None, &message)?);
        Ok(kept)
    })?;
    code.push_bot_session(&r.session);
    code.wake_automations(&bot.owner_id);
    Ok(())
}

/// A session's repo, read before a write that queues its next turn.
pub(crate) fn session_repo(code: &Code, session: &str) -> Result<Option<RepoRow>> {
    let id: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional()?.flatten();
    Ok(id.and_then(|id| code.db.repo_by_id(&id).ok().flatten()))
}

/// Inside a write: the bot's next turn in the card's session, as its person's (`answer:<card>`,
/// once): in a chat, a turn of the person's chat (in `works_in` when given, while the bot reaches
/// it); in a change's or an issue's session, a turn there while it's open. Nothing otherwise.
#[allow(clippy::too_many_arguments)]
fn carry_on(code: &Code, c: &Conn<'_>, promised: &mut Promises, r: &RequestRow, bot: &BotRow, person: &str, repo: Option<&RepoRow>, works_in: Option<&str>, message: &str) -> code_sql::Result<Vec<Kept>> {
    let key = format!("answer:{}", r.id);
    if c.query_row("SELECT 1 FROM bot_turns WHERE key = ?", [key.as_str()], |_| Ok(())).optional()?.is_some() {
        return Ok(vec![]);
    }
    let Some((kind, subject, open)): Option<(String, String, bool)> =
        c.query_row("SELECT subject_kind, subject_id, open FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get::<_, i64>(2)? != 0))).optional()?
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
        // Every carry-on is the person's own: their answer in their signed-in session
        // (`check_answer`, `person_decides`) or their verified trip back from GitHub. So it's their
        // direct chat turn, as an answer's words are (`requests::answer`).
        let ask = ChatAsk { bot, person, asked_by: Some(person), principal: person, attended: true, direct: true, origin: "chat", message, model: bot.model.clone(), key: &key, routine: None };
        let (turn, event) = queue_chat_turn(c, promised, &r.session, false, &ask)?;
        if let Some(repo) = works_in {
            c.execute("UPDATE bot_turns SET repo_id = ? WHERE id = ?", params![repo, turn])?;
        }
        return Ok(event.into_iter().collect());
    }
    let Some(repo) = repo else { return Ok(vec![]) };
    let origin: String = c
        .query_row("SELECT origin FROM bot_turns WHERE session_id = ? AND origin != ? ORDER BY seq DESC LIMIT 1", params![r.session, super::turn::CARRY_ON_ORIGIN], |x| x.get(0))
        .optional()?
        .unwrap_or_else(|| "chat".to_string());
    let q = Queue { bot, kind: &kind, subject: &subject, repo, origin: &origin, asked_by: Some(person), principal: person, attended: true, message, key: &key };
    Ok(queue_turn(code, c, promised, &q)?.kept)
}

/// After a person approved an import card (`answer`, in their session): the import, with their
/// own GitHub authorization read again now, as them; then the bot's access to the new repo (at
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
        // The sign-in died between the card and the yes: say so, with a card to connect again.
        Err(Error::Coded(_, reason @ ("not_connected" | "expired" | "install"), text)) => {
            let card = rebuilt(code, r, &data).and_then(|u| connect(code, &u, reason, data["repo"].as_str()).ok());
            json!({ "error": text, "code": reason, "request": card.map(|c| c["request"]["id"].clone()) })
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
        let queued = code.in_write(|c, p| carry_on(code, c, p, r, &bot, &person, repo.as_ref(), works_in.as_deref(), &message));
        if let Err(e) = queued {
            tracing::warn!(request = %r.id, error = %e, "a bot's import: queueing its next turn");
        }
        code.push_bot_session(&r.session);
        code.wake_automations(&bot.owner_id);
    }
    outcome
}

/// The card's turn as it uses the person's sign-in, read again now; `None` once any of it is gone.
fn rebuilt(code: &Code, r: &RequestRow, data: &Value) -> Option<Using> {
    let person = data["person"].as_str()?;
    let bot = bot_by_id(code.db.sql(), data["bot"].as_str()?).ok().flatten()?;
    let turn = turn_by_id(code.db.sql(), r.turn.as_deref()?).ok().flatten()?;
    let as_person = code.person_caller(person).ok().flatten()?;
    Some(Using { bot, turn, person: person.to_string(), as_person })
}

/// The import itself (see [`approved`]): the new repo and the level the bot was given.
async fn import_now(code: &Arc<Code>, caller: &Caller, r: &RequestRow, data: &Value, into: Option<&str>) -> Result<(RepoRow, &'static str)> {
    let person = data["person"].as_str().unwrap_or_default();
    let bot = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()).ok_or_else(|| Error::NotFound("the bot is gone".into()))?;
    // What the card's turn could ask is read again now: the switch, whose bot, where it imports.
    if !bot.github_signin {
        return Err(refuse("github_off", format!("@{} no longer uses its person's GitHub sign-in.", bot.handle)));
    }
    if bot.owner_user.as_deref().is_some_and(|u| u != person) {
        return Err(refuse("not_your_signin", format!("@{} isn't @{}'s bot.", bot.handle, code.owner_name_of(person))));
    }
    let into = into.or(data["into"].as_str()).unwrap_or_default();
    let into = code.db.owner_by_id(into)?.ok_or_else(|| Error::NotFound("the owner to import into is gone".into()))?;
    let turn = r.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()).ok_or_else(|| Error::NotFound("the turn that asked is gone".into()))?;
    let as_person = code.person_caller(person)?.ok_or_else(|| Error::NotFound("the person is gone".into()))?;
    let u = Using { bot: bot.clone(), turn, person: person.to_string(), as_person };
    may_import_into(code, &u, &into)?;
    let (gh_owner, gh_repo) = data["repo"].as_str().and_then(|f| f.split_once('/')).ok_or_else(|| Error::Invalid("the card names no repository".into()))?;
    let source = json!({ "installation_id": data["installation_id"], "owner": gh_owner, "repo": gh_repo });
    // Their sign-in now, as the card asked it: gone, expired or out of reach is a card, not a guess.
    let who = code.owner_name_of(person);
    let private_now = match people::reach(code, person, &crate::github::spec(&source)?).await? {
        Signin::Missing => return Err(Error::Coded(409, "not_connected", format!("@{who} isn't connected to GitHub any more: nothing was imported."))),
        Signin::Expired => return Err(Error::Coded(409, "expired", format!("@{who}'s GitHub sign-in expired: nothing was imported."))),
        Signin::Ready(Reach::Unseen | Reach::NotInstalled) => {
            return Err(Error::Coded(403, "install", format!("@{who}'s GitHub sign-in doesn't reach it through roll's app any more: nothing was imported.")));
        }
        Signin::Ready(Reach::ReadOnly) => return Err(refuse("no_push", format!("@{who} can't push to it on GitHub any more: nothing was imported."))),
        Signin::Ready(Reach::Pushable { private }) => private,
    };
    let mut input = json!({ "owner": into.name, "name": data["name"], "source": { "github": source } });
    // Never more open than the card showed, nor than GitHub has it now: public only when both say so.
    input["visibility"] = json!(if data["visibility"] == "public" && !private_now { "public" } else { "private" });
    let repo = code.create_repo_with(caller, &input, Some(person)).await?;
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
    if data["for"] == "place"
        && let Some(d) = import_data(data)
    {
        return json!({
            "action": "import", "reason": null, "owner": d["person"].as_str().map(|p| code.owner_name_of(p)), "repo": d["repo"], "into": null, "name": d["name"], "level": d["level"],
            "visibility": d["visibility"],
        });
    }
    match data["for"].as_str() {
        Some(CARD) => json!({
            "action": data["action"], "reason": data["reason"], "owner": person(), "repo": data["repo"],
            "install_url": code.github_hub().map(|h| h.config.install_url(None)),
        }),
        Some(IMPORT) => json!({
            "action": "import", "reason": null, "owner": person(), "repo": data["repo"],
            "into": data["into"].as_str().map(|o| code.owner_name_of(o)), "name": data["name"], "level": data["level"], "visibility": data["visibility"],
        }),
        _ => Value::Null,
    }
}

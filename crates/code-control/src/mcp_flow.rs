//! The flow guard of roll code's own MCP server (`/v1/code/mcp`; docs/code/mcp.md, "Flow guard",
//! and docs/mcp.md, "Flow guard"). roll-access keeps the guard's marks on its grants, and roll
//! code's owner tokens (`rlc_…`, a person's own, `agent:<name>`, a bot turn's) aren't grants, so
//! this keeps the same two marks per token in control.db, set by the same rules, for the same
//! hour. `/v1/code/mcp` has no approvals to wait on, so what `/v1/mcp` would ask a person about it
//! refuses (`403 flow_guard`), unless the deployment's policy says `flow_guard: off`.
//!
//! - `untrusted`: an answer holding an outside record (`"outside": true` anywhere in it), unless
//!   lockdown kept it from the model, or a bot's transcript ([`TRANSCRIPTS`], lockdown or not).
//! - `private`: the answer of any read-only tool (files and diffs, and issues, comments, changes,
//!   inboxes and review requests alike) that read something that isn't public: a private or
//!   internal repo's, or one whose repo can't be shown public (failing closed: a bot's settings, a
//!   chat's transcript). The repo is found as the guard's egress check finds it, from each request
//!   the call made (a bot session's from the session). A list ([`LISTS`]) marks only when one of
//!   its rows isn't public, and roll's own figures ([`OWN`]) never do. roll's own `/v1/mcp`
//!   decides by the same rule ([`Reads`]): its fronted calls say when what they read was public
//!   (`roll_auth::mcp::PUBLIC_READ`). A public repo's issues and comments mark nothing, so a bot
//!   that read a stranger's issue still answers on that repo.
//! - A bot's turn token starts with marks ([`start_turn`]): `untrusted` when its turn is, and what
//!   the marked tokens that started or messaged it, or made its routine, handed it ([`hand`]), so
//!   no token launders what it read through a fresh one.
//! - Held while both are live: a request of a tool that reaches outside roll (open world, not
//!   read-only), a write (`write`, `deploy`, `admin`) to a public repo, a request whose body
//!   makes a repo or a bot public ([`publishes`]: a create that doesn't say `private`), and a
//!   request whose text lands somewhere anyone reads ([`LANDS`]: a bot session on a public repo's
//!   change or issue, its messages and report, a public bot's name, role or face). Held while
//!   `untrusted` is: a request whose action is one of the policy's `flow_guard_acts` (`delete` by
//!   default), and a request of a route in [`HELD`] (a bot's instructions), whatever the policy's acts.
//!
//! A call reads the token's marks once; a mark is written the first time and then at most once a
//! minute. The operator's token, and no token, are never marked.

use crate::{Caller, Code, FlowPolicy};
use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use code_sql::{Conn, OptionalExtension, params};
use roll_auth::scope::Action;
use serde_json::Value;
use std::sync::Arc;

/// How long a mark lasts after the read that set it: roll-access's `flow::WINDOW_MS` (rolld's
/// tests keep them equal).
pub const WINDOW_MS: i64 = 3_600_000;
/// A live mark is written again at most this often (roll-access's, too).
const REWRITE_MS: i64 = 60_000;

/// roll code's tools whose answer is a repo's content or a bot's transcript: roll-mcp's
/// `tools::CODE_DATA` (what a metadata-only connection hides) by roll code's own names (rolld's
/// tests keep them equal). Every read-only tool's answer marks `private` by [`Reads`], not only
/// these.
pub const DATA: &[&str] = &["read_file", "search_code", "blame", "compare", "get_changeset", "log", "search", "fetch", "bot_session", "bot_chat", "teammate_replies"];
/// roll code's tools that answer a bot's transcript, anyone's text: roll-mcp's
/// `tools::CODE_TRANSCRIPTS` by roll code's own names.
pub const TRANSCRIPTS: &[&str] = &["bot_session", "bot_chat", "teammate_replies"];

/// Routes held while `untrusted` is live whatever the policy's `flow_guard_acts`, and what each
/// does: roll-access's catalogue rows with `flow_holds` (rolld's tests keep them equal). What an
/// agent just read never becomes a bot's standing orders.
pub const HELD: &[(&str, &str, &str)] = &[
    ("PUT", "/v1/code/agents/{owner}/bots/{handle}/instructions", "changes what a bot is told on every turn"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/profile", "changes what a person's bots follow (kind note doesn't: it asks them with a card, so save it as one)"),
];

/// What a request of a [`HELD`] route does. Two profile writes are only a card (`bots::profile`): a
/// service roll knows by name (`{kind: "connection", service}`, no `url`), where the person signs
/// in themselves and words a turn read can't point it anywhere else; and a note, which bots don't
/// follow and only the person's yes to its exact words keeps.
fn held_route(method: &Method, path: &str, body: Option<&Value>) -> Option<&'static str> {
    let only_a_card = body.is_some_and(|b| b["kind"] == "note" || b["kind"] == "connection" && b.get("url").is_none_or(Value::is_null));
    HELD.iter()
        .find(|(m, route, _)| matched(m, route, method, path).is_some())
        .filter(|(_, route, _)| !(only_a_card && route.ends_with("/profile")))
        .map(|(_, _, what)| *what)
}

/// Where a request's text lands ([`LANDS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// A bot session on the change or issue the body's `subject` names: its repo.
    Subject,
    /// The bot session the path's `{id}` names: its subject's repo.
    Session,
    /// The bot the path names, when the body sets what anyone reads of it
    /// (`roll_auth::mcp::PUBLIC_BOT_FIELDS`) and the bot is public.
    BotProfile,
    /// A bot turn's message to a teammate: its answer comes back into the sending turn's session,
    /// on that session's repo. Only a turn's own token sends one, so the gate has no such row.
    Turn,
    /// An automation's spec, when one of its steps sends data out of roll
    /// (`roll_auth::mcp::automation_sends_out`): it does on every run of its own trigger.
    Steps,
}

/// Routes whose text lands somewhere anyone reads when the place is public (docs/mcp.md, "Flow
/// guard"): roll-access's catalogue rows with `lands` on roll code's routes (rolld's tests keep
/// them equal), and [`Place::Turn`]'s. Only targets and visibility are read, never the text.
pub const LANDS: &[(&str, &str, Place)] = &[
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions", Place::Subject),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/messages", Place::Session),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report", Place::Session),
    ("PATCH", "/v1/code/agents/{owner}/bots/{handle}", Place::BotProfile),
    ("PUT", "/v1/code/agents/{owner}/bots/{handle}", Place::BotProfile),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/exchanges", Place::Turn),
    ("POST", "/v1/code/agents/{owner}/automations", Place::Steps),
    ("PUT", "/v1/code/agents/{owner}/automations/{id}", Place::Steps),
];

/// A request's path parameters, when it's of `route` with `m`.
fn matched<'p>(m: &str, route: &'static str, method: &Method, path: &'p str) -> Option<Vec<(&'static str, &'p str)>> {
    let segs: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let pattern: Vec<&str> = route.split('/').collect();
    if method.as_str() != m || pattern.len() != segs.len() {
        return None;
    }
    let mut params = Vec::new();
    for (p, s) in pattern.iter().zip(&segs) {
        match p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            Some(name) if !s.is_empty() => params.push((name, *s)),
            None if p == s => {}
            _ => return None,
        }
    }
    Some(params)
}

/// The error code of a refused call: roll-access's `flow::REFUSED`.
pub const REFUSED: &str = "flow_guard";

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_flow_marks (
    -- sha256 of the token the marks are on.
    token_hash TEXT PRIMARY KEY,
    -- Unix ms each mark was last set, and what set it.
    untrusted_at INTEGER,
    untrusted_what TEXT,
    private_at INTEGER,
    private_what TEXT
);
-- The marks a marked token's request handed to a bot's turn or routine it started or messaged
-- (`hand`): the turn's token starts with them, for the rest of their hour.
CREATE TABLE IF NOT EXISTS mcp_flow_handed (
    -- The turn's (btn_…) or routine's (bsc_…) id.
    id TEXT PRIMARY KEY,
    untrusted_at INTEGER,
    untrusted_what TEXT,
    private_at INTEGER,
    private_what TEXT
);
-- The marks a routine or automation keeps for good, because a marked token made or changed it
-- (`keep`), and the turns its runs ask: each run starts with them, as of its own start. A person
-- saving it in their session clears them.
CREATE TABLE IF NOT EXISTS mcp_flow_kept (
    -- The routine's (bsc_…), automation's (aut_…) or turn's (btn_…) id.
    id TEXT PRIMARY KEY,
    -- What set each mark, as the token's mark said; NULL: not kept.
    untrusted_what TEXT,
    private_what TEXT
);
"#;

/// A token's marks: when each was last set (unix ms) and by what.
#[derive(Clone, Debug, Default)]
pub(crate) struct Marks {
    untrusted: Option<(i64, String)>,
    private: Option<(i64, String)>,
}

impl Marks {
    fn is_empty(&self) -> bool {
        self.untrusted.is_none() && self.private.is_none()
    }

    /// Only the marks whose hour hasn't ended.
    fn live(self, now: i64) -> Marks {
        let keep = |m: Option<(i64, String)>| m.filter(|(at, _)| now - at < WINDOW_MS);
        Marks { untrusted: keep(self.untrusted), private: keep(self.private) }
    }

    /// Each mark the later of this one and `other`'s.
    fn merge(&mut self, other: &Marks) {
        let later = |a: &mut Option<(i64, String)>, b: &Option<(i64, String)>| {
            if let Some(b) = b
                && a.as_ref().is_none_or(|a| a.0 < b.0)
            {
                *a = Some(b.clone());
            }
        };
        later(&mut self.untrusted, &other.untrusted);
        later(&mut self.private, &other.private);
    }

    /// The marks of `key` in `table` (`mcp_flow_marks` by token hash, `mcp_flow_handed` by id).
    fn read(c: &Conn<'_>, table: Table, key: &str) -> code_sql::Result<Marks> {
        let sql = format!("SELECT untrusted_at, untrusted_what, private_at, private_what FROM {} WHERE {} = ?", table.name(), table.key());
        let pair = |at: Option<i64>, what: Option<String>| at.map(|at| (at, what.unwrap_or_default()));
        Ok(c.query_row(&sql, [key], |r| Ok(Marks { untrusted: pair(r.get(0)?, r.get(1)?), private: pair(r.get(2)?, r.get(3)?) })).optional()?.unwrap_or_default())
    }

    /// Add these marks to `key`'s in `table`: each one only where it's later than what's there, so
    /// a write racing a call's own mark never takes one back, and writing it again changes nothing.
    fn add_to(&self, c: &Conn<'_>, table: Table, key: &str) -> code_sql::Result<()> {
        let (t, k) = (table.name(), table.key());
        for (col, m) in [("untrusted", &self.untrusted), ("private", &self.private)] {
            if let Some((at, what)) = m {
                c.execute(
                    &format!(
                        "INSERT INTO {t} ({k}, {col}_at, {col}_what) VALUES (?, ?, ?) ON CONFLICT ({k}) DO UPDATE SET {col}_at = excluded.{col}_at, \
                         {col}_what = excluded.{col}_what WHERE {t}.{col}_at IS NULL OR {t}.{col}_at < excluded.{col}_at"
                    ),
                    params![key, at, what],
                )?;
            }
        }
        Ok(())
    }
}

/// Where marks are kept.
#[derive(Clone, Copy)]
enum Table {
    /// A token's (by its hash).
    Token,
    /// What a turn or routine was handed (by its id).
    Handed,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Token => "mcp_flow_marks",
            Table::Handed => "mcp_flow_handed",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Table::Token => "token_hash",
            Table::Handed => "id",
        }
    }
}

tokio::task_local! {
    /// The live marks of the token whose write request this is ([`handing`]).
    static HANDED: Marks;
    /// Who this write request is, for a bot's turn it starts ([`hand`]).
    static ASKING: Asking;
}

/// Who a request is, beyond its `Caller` (docs/code/bots.md §5.14): read by every request to roll
/// code's API, reads too, so a chat resolves the same way for both ([`crate::bots::acting_person`]).
struct Asking {
    /// A signed-in admin whose session decided the caller: their own roll code owner (`own_…`),
    /// `None` for one with no owner. `Caller::Admin` in roll code, they ask bots as their own
    /// person (`sessions::asker`) and decide a card as their own account; one with no owner asks
    /// as the operator (`roll`) and decides nothing.
    admin: Option<Option<String>>,
    /// Set once this request's caller turned out to be roll's operator's own token, no one signed
    /// in ([`operator_asks`]).
    operator: std::cell::Cell<bool>,
    /// The grant rolld's gate decided this request with, when it isn't a person's session: a
    /// token's or a connection's (`rlt_`, `rlo_`). A bot's turn it asks is never wider.
    grant: Option<String>,
    /// Set once this request's caller turned out to be a person's own roll code token (`rlc_`):
    /// roll code's only, so a turn it asks has no platform ([`code_token_asks`]).
    code_token: std::cell::Cell<bool>,
}

/// A turn asked with a roll code owner token: no platform grant at all ([`asking_within`]).
pub(crate) const CODE_ONLY: &str = "code";

/// This request's caller is a person's own roll code token (`rlc_`, no bot's): what it asks a bot
/// gets no platform.
pub(crate) fn code_token_asks() {
    let _ = ASKING.try_with(|a| a.code_token.set(true));
}

/// What a bot's turn this request asks is never wider than (§5.14): the grant it came with (a
/// token's or a connection's), [`CODE_ONLY`] for a roll code owner token, `None` in person or as
/// the operator.
pub(crate) fn asking_within() -> Option<String> {
    ASKING.try_with(|a| a.grant.clone().or_else(|| a.code_token.get().then(|| CODE_ONLY.to_string()))).ok().flatten()
}

/// What turn (or routine) `id` was asked within ([`asking_within`]).
pub(crate) fn within_row(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<String>> {
    c.query_row("SELECT within FROM bot_turn_within WHERE id = ?", [id], |r| r.get(0)).optional()
}

/// In the write that makes or changes routine `id`, or a turn this request asks: what it's asked
/// within, this request's ([`asking_within`]), replacing what it had (an edit makes its editor the
/// maker).
pub(crate) fn hand_within(c: &Conn<'_>, id: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM bot_turn_within WHERE id = ?", [id])?;
    if let Some(w) = asking_within() {
        c.execute("INSERT INTO bot_turn_within (id, within) VALUES (?, ?)", params![id, w])?;
    }
    Ok(())
}

/// Inside a write: `id` (a routine an undo puts back) is asked within `within`, or nothing,
/// replacing what it had.
pub(crate) fn set_within(c: &Conn<'_>, id: &str, within: Option<&str>) -> code_sql::Result<()> {
    c.execute("DELETE FROM bot_turn_within WHERE id = ?", [id])?;
    if let Some(w) = within {
        c.execute("INSERT INTO bot_turn_within (id, within) VALUES (?, ?)", params![id, w])?;
    }
    Ok(())
}

/// Inside a write: `to` is asked within what `from` (a turn, a routine) was, replacing what it had:
/// a failed check's turn its last asker's, a routine a bot's turn makes its turn's.
pub(crate) fn copy_within(c: &Conn<'_>, from: &str, to: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM bot_turn_within WHERE id = ?", [to])?;
    c.execute("INSERT INTO bot_turn_within (id, within) SELECT ?, within FROM bot_turn_within WHERE id = ?", params![to, from])?;
    Ok(())
}

/// The signed-in admin whose request this is ([`Asking::admin`]).
pub(crate) fn admin_person() -> Option<String> {
    ASKING.try_with(|a| a.admin.clone().flatten()).ok().flatten()
}

/// A signed-in admin with no roll code owner of their own: they have no account to decide as.
pub(crate) fn admin_without_owner() -> bool {
    ASKING.try_with(|a| matches!(a.admin, Some(None))).unwrap_or(false)
}

/// This request's caller is roll's operator's own token (or an open daemon's anyone), no one signed
/// in: a bot's turn it starts works for the operator on roll's platform. Never for a signed-in admin.
pub(crate) fn operator_asks() {
    let _ = ASKING.try_with(|a| {
        if a.admin.is_none() {
            a.operator.set(true);
        }
    });
}

/// The person this request records for a bot's turn it starts (§5.14): `roll` for the operator's
/// own token, the one ask filed under the operator that acts on roll's platform. `None` for anyone
/// else: a person's turn (a signed-in admin's with an owner too) is its principal's, a bot's is
/// its asker's, and an ask filed under the operator with no person (an admin with no owner, a
/// scoped operator token) has no one to act as.
pub(crate) fn asking_person() -> Option<String> {
    ASKING
        .try_with(|a| match &a.admin {
            Some(_) => None,
            None => a.operator.get().then(|| crate::bots::OPERATOR.to_string()),
        })
        .ok()
        .flatten()
}

/// The person turn (or routine) `id` was recorded for ([`hand`], [`copy_person`]).
pub(crate) fn person_row(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<String>> {
    c.query_row("SELECT person FROM bot_turn_people WHERE id = ?", [id], |r| r.get(0)).optional()
}

/// Middleware on roll code's API: a write request by a token with live marks (an owner token's in
/// `mcp_flow_marks`, a grant's from rolld's gate: `roll_auth::mcp::FlowMarks`) runs with them at
/// hand, for [`hand`]. Reads start no turn, so they cost nothing here.
pub(crate) async fn handing(State(code): State<Arc<Code>>, req: Request, next: Next) -> Response {
    // A signed-in admin only when their session decided the caller, as `Caller`'s extractor
    // reads it: with a grant rolld's gate decided, or with no credential of the request's own.
    let session = roll_auth::Grant::on(req.extensions()).is_some() || !req.headers().contains_key(axum::http::header::AUTHORIZATION);
    let admin = req.extensions().get::<roll_auth::SignedIn>().filter(|s| session && s.admin).map(|s| s.code_owner.clone());
    let grant = roll_auth::Grant::on(req.extensions()).filter(|g| g.kind != roll_auth::GrantKind::Session).map(|g| g.id.to_string());
    let asking = Asking { admin, operator: Default::default(), grant, code_token: Default::default() };
    if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        return ASKING.scope(asking, next.run(req)).await;
    }
    let resp = ASKING.scope(asking, handed(code.clone(), req, next)).await;
    // What it handed a running turn's token reaches the turn's grant now its write is in (§5.14).
    crate::bots::platform::flush_marks(&code);
    resp
}

async fn handed(code: Arc<Code>, req: Request, next: Next) -> Response {
    let mut marks = req.extensions().get::<roll_auth::mcp::FlowMarks>().map(|f| Marks { untrusted: f.untrusted.clone(), private: f.private.clone() }).unwrap_or_default();
    if let Some(bearer) = crate::mcp::token_of(&code, req.headers()) {
        match code.db.sql().read(|c| Marks::read(c, Table::Token, &crate::hash_token(&bearer))) {
            Ok(m) => marks.merge(&m),
            // Unknown is outside text (with roll lowering bots' turns): what it hands a bot's turn
            // waits for its lowering.
            Err(e) if crate::bots::lower::active(&code) => {
                tracing::warn!(error = %e, "reading a token's flow guard marks");
                marks.merge(&Marks { untrusted: Some((crate::db::now_ms(), "the token's marks couldn't be read".into())), private: None });
            }
            Err(e) => tracing::warn!(error = %e, "reading a token's flow guard marks"),
        }
    }
    let mut marks = marks.live(crate::db::now_ms());
    // A bot's turn holds what it read from outside for as long as its conversation goes on, so what it makes or asks for has it too,
    // however long ago that was, and however it read it (`crate::bots::outside`).
    if marks.untrusted.as_ref().is_none_or(|(_, what)| what == crate::bots::outside::CONVERSATION) {
        let (token, grant) = (crate::credential(req.headers()).map(|t| crate::hash_token(&t)), roll_auth::Grant::on(req.extensions()).filter(|g| g.kind != roll_auth::GrantKind::Session).map(|g| g.id.to_string()));
        match code.db.sql().read(|c| crate::bots::outside::noted(c, token.as_deref(), grant.as_deref())) {
            Ok(None) => {}
            Ok(Some(what)) => marks.untrusted = Some((crate::db::now_ms(), what)),
            Err(e) => {
                tracing::warn!(error = %e, "reading what a turn read from outside");
                return crate::Error::Unavailable("roll couldn't read what this may be based on just now: try again".into()).into_response();
            }
        }
    }
    if marks.is_empty() {
        return next.run(req).await;
    }
    HANDED.scope(marks, next.run(req)).await
}

/// What this write request's token read from outside in the last hour ([`handing`]), when it did:
/// a routine's standing approvals are never added on its word (docs/code/bots.md §5.12).
pub(crate) fn handed_untrusted() -> Option<String> {
    HANDED.try_with(|m| m.clone().live(crate::db::now_ms()).untrusted.map(|(_, what)| what)).ok().flatten()
}

/// Run `f` with a grant's live marks at hand (`roll_auth::mcp::FlowMarks`, which rolld's gate puts
/// on its request), as [`handing`] does for requests to roll code's API: for another product's
/// calls into roll code in process that can start a bot's turn (roll previews' Ask a bot and a
/// note's work item), so the turn starts with them and a public repo's bot can't be handed what a
/// marked token read. Marks already at hand stay.
pub async fn with_marks<F: std::future::Future>(marks: Option<&roll_auth::mcp::FlowMarks>, f: F) -> F::Output {
    let mut m = HANDED.try_with(Marks::clone).unwrap_or_default();
    if let Some(g) = marks {
        m.merge(&Marks { untrusted: g.untrusted.clone(), private: g.private.clone() });
    }
    let m = m.live(crate::db::now_ms());
    if m.is_empty() { f.await } else { HANDED.scope(m, f).await }
}

/// What set the live `private` mark of the token behind this write request ([`handing`]), when
/// it has one: what it adds to a bot's memory is stored private (docs/code/bots.md, "Memory"), so
/// it never loads in a public repo's turns.
pub(crate) fn private_at_hand() -> Option<String> {
    HANDED.try_with(|m| m.private.as_ref().map(|(_, what)| what.clone())).ok().flatten()
}

/// In the write that makes bot turn `id`, a new one: the person it works for on roll's platform
/// ([`asking_person`], §5.14), and this request's token's marks ([`hand_marks`]). Never for a turn
/// that exists already (a steer) or a routine: their person is set where they're made.
pub(crate) fn hand(c: &Conn<'_>, id: &str) -> code_sql::Result<()> {
    if let Some(person) = asking_person() {
        c.execute("INSERT INTO bot_turn_people (id, person) VALUES (?, ?) ON CONFLICT (id) DO NOTHING", params![id, person])?;
    }
    if let Some(w) = asking_within() {
        c.execute("INSERT INTO bot_turn_within (id, within) VALUES (?, ?) ON CONFLICT (id) DO NOTHING", params![id, w])?;
    }
    hand_marks(c, id)
}

/// Hand this request's token's live marks ([`handing`]) to `id`, a bot's turn or routine the
/// request starts, changes or messages (docs/mcp.md, "Flow guard"): kept for the token the turn
/// gets, and added at once to a token the turn already has (a running turn a message steers).
/// Called in that write; a re-run adds the same marks again, which changes nothing.
pub(crate) fn hand_marks(c: &Conn<'_>, id: &str) -> code_sql::Result<()> {
    match HANDED.try_with(Marks::clone) {
        Ok(m) => give(c, id, &m),
        Err(_) => Ok(()),
    }
}

/// What `from` holds, handed on to `to`: a routine's marks to the turn it asks; a turn's, and its
/// token's, to the turn that carries it on. What `from` keeps for good ([`keep`]), `to` keeps too,
/// and holds as of now.
pub(crate) fn hand_on(c: &Conn<'_>, from: &str, to: &str) -> code_sql::Result<()> {
    copy_person(c, from, to)?;
    let now = crate::db::now_ms();
    let mut m = Marks::read(c, Table::Handed, from)?;
    for hash in c.query("SELECT hash FROM owner_tokens WHERE turn_id = ?", [from], |r| r.get::<_, String>(0))? {
        m.merge(&Marks::read(c, Table::Token, &hash)?);
    }
    let kept = Kept::read(c, from)?;
    kept.add_to(c, to)?;
    m.merge(&kept.at(now));
    let m = m.live(now);
    if m.is_empty() { Ok(()) } else { give(c, to, &m) }
}

fn give(c: &Conn<'_>, id: &str, m: &Marks) -> code_sql::Result<()> {
    // (A running turn has it from here on; one that's still to start, as it does.)
    if let Some((_, what)) = &m.untrusted {
        crate::bots::outside::note(c, id, what)?;
    }
    m.add_to(c, Table::Handed, id)?;
    for hash in c.query("SELECT hash FROM owner_tokens WHERE turn_id = ?", [id], |r| r.get::<_, String>(0))? {
        m.add_to(c, Table::Token, &hash)?;
    }
    // A running turn's grant on roll's platform gets them too, once this write is in.
    crate::bots::platform::handed(c, id)
}

/// Inside a write: the person `from` (a turn, a routine) was asked for, and what it was asked
/// within, are `to`'s too (§5.14): a teammate's turn, a reply's, a routine's turn, a carry-on works
/// for the same person on roll's platform, never wider than what asked.
pub(crate) fn copy_person(c: &Conn<'_>, from: &str, to: &str) -> code_sql::Result<()> {
    c.execute("INSERT INTO bot_turn_people (id, person) SELECT ?, person FROM bot_turn_people WHERE id = ? ON CONFLICT (id) DO NOTHING", params![to, from])?;
    c.execute("INSERT INTO bot_turn_within (id, within) SELECT ?, within FROM bot_turn_within WHERE id = ? ON CONFLICT (id) DO NOTHING", params![to, from])?;
    Ok(())
}

/// A token's live marks: each one's time and what set it (`untrusted`, `private`).
pub(crate) type Pair = Option<(i64, String)>;

/// A turn token's live marks, by the token.
pub(crate) fn token_marks(code: &Code, token: &str) -> (Pair, Pair) {
    // (One whose marks can't be read counts as marked.)
    code.db.sql().read(|c| marks_in(c, &crate::hash_token(token))).unwrap_or_else(|_| {
        let unread = Some((crate::db::now_ms(), UNREAD_MARKS.to_string()));
        (unread.clone(), unread)
    })
}

/// What set a mark that is there because nobody could read whether there is one.
pub const UNREAD_MARKS: &str = "marks roll couldn't read just now";

/// A token's live marks, by its hash.
pub(crate) fn marks_in(c: &Conn<'_>, hash: &str) -> code_sql::Result<(Pair, Pair)> {
    let m = Marks::read(c, Table::Token, hash)?.live(crate::db::now_ms());
    Ok((m.untrusted, m.private))
}

/// Set marks on a turn's roll code tokens (its grant on roll's platform was marked: one set of marks
/// across both credentials, docs/code/bots.md §5.14).
pub(crate) fn mark_turn(code: &Code, turn: &str, untrusted: Option<&str>, private: Option<&str>) -> crate::Result<()> {
    let now = crate::db::now_ms();
    let m = Marks { untrusted: untrusted.map(|w| (now, w.to_string())), private: private.map(|w| (now, w.to_string())) };
    code.db.sql().write(|c| {
        for hash in c.query("SELECT hash FROM owner_tokens WHERE turn_id = ?", [turn], |r| r.get::<_, String>(0))? {
            m.add_to(c, Table::Token, &hash)?;
        }
        Ok::<_, crate::Error>(())
    })
}

/// The live marks of the platform grant of the turn `token_hash` is a token of, when it has one:
/// what the turn's platform calls read counts for its roll code calls too.
fn grant_marks(code: &Code, token_hash: &str) -> crate::Result<Marks> {
    let Some(p) = code.platform.get() else { return Ok(Marks::default()) };
    let grant: Option<String> = code
        .db
        .sql()
        .query_row(
            "SELECT g.grant_id FROM owner_tokens o JOIN bot_platform_grants g ON g.turn_id = o.turn_id WHERE o.hash = ? AND g.retired_at IS NULL",
            [token_hash],
            |r| r.get(0),
        )
        .optional()?;
    let Some(grant) = grant else { return Ok(Marks::default()) };
    let (untrusted, private) = p.marks(&grant).map_err(crate::Error::Unavailable)?;
    Ok(Marks { untrusted, private })
}

/// The marks a routine, automation or turn keeps for good (`mcp_flow_kept`): what set each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub untrusted: Option<String>,
    pub private: Option<String>,
}

impl Kept {
    pub fn is_empty(&self) -> bool {
        self.untrusted.is_none() && self.private.is_none()
    }

    /// What `id` keeps.
    pub(crate) fn read(c: &Conn<'_>, id: &str) -> code_sql::Result<Kept> {
        Ok(c.query_row("SELECT untrusted_what, private_what FROM mcp_flow_kept WHERE id = ?", [id], |r| Ok(Kept { untrusted: r.get(0)?, private: r.get(1)? })).optional()?.unwrap_or_default())
    }

    /// Add these to what `id` keeps (a mark it keeps already stays).
    fn add_to(&self, c: &Conn<'_>, id: &str) -> code_sql::Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        c.execute(
            "INSERT INTO mcp_flow_kept (id, untrusted_what, private_what) VALUES (?, ?, ?) ON CONFLICT (id) DO UPDATE SET \
             untrusted_what = COALESCE(excluded.untrusted_what, mcp_flow_kept.untrusted_what), private_what = COALESCE(excluded.private_what, mcp_flow_kept.private_what)",
            params![id, self.untrusted, self.private],
        )?;
        Ok(())
    }

    /// As marks set at `now`: a run's hour starts as it does.
    fn at(&self, now: i64) -> Marks {
        Marks { untrusted: self.untrusted.clone().map(|w| (now, w)), private: self.private.clone().map(|w| (now, w)) }
    }

    /// The routine's or automation's answer says so (`flow_marks`): `None` when it keeps none.
    pub fn wire(&self) -> Option<agent_proto::automation::FlowMarksKept> {
        let read = match (&self.untrusted, &self.private) {
            (Some(u), Some(p)) => format!("outside text ({u}) and private data ({p})"),
            (Some(u), None) => format!("outside text ({u})"),
            (None, Some(p)) => format!("private data ({p})"),
            (None, None) => return None,
        };
        Some(agent_proto::automation::FlowMarksKept {
            untrusted: self.untrusted.clone(),
            private: self.private.clone(),
            why: format!("A token that had read {read} saved this, so roll's flow guard holds each run as it would that token. Save it yourself to clear that."),
        })
    }

    /// [`Kept::wire`] as JSON, for a routine's answer: `null` when it keeps none.
    pub fn json(&self) -> Value {
        serde_json::to_value(self.wire()).unwrap_or(Value::Null)
    }
}

/// In the write that makes or changes routine or automation `id` (docs/mcp.md, "Hand-offs carry
/// the marks"): a request with live marks ([`handing`]) has it keep them for good, beside what
/// it kept; a person's signed-in session (`person`) clears what it kept, as they've read it. A
/// clean token's change keeps what was kept. A re-run writes the same again.
pub(crate) fn keep(c: &Conn<'_>, id: &str, person: bool) -> code_sql::Result<()> {
    if person {
        c.execute("DELETE FROM mcp_flow_kept WHERE id = ?", [id])?;
        return Ok(());
    }
    match HANDED.try_with(Marks::clone) {
        Ok(m) => Kept { untrusted: m.untrusted.map(|(_, w)| w), private: m.private.map(|(_, w)| w) }.add_to(c, id),
        Err(_) => Ok(()),
    }
}

/// What routine or automation `id` keeps ([`keep`]), for its answer.
pub(crate) fn kept(code: &Code, id: &str) -> Kept {
    code.db.sql().read(|c| Kept::read(c, id)).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "reading what a routine or automation keeps");
        // Failing closed: a run still reads them as it starts; the answer can't say.
        Kept::default()
    })
}

/// The marks an automation's own API request carries (`Code::automation_api`, its steps', chat
/// answers' and steers'): what it keeps, as of now, so a bot turn or an agent grant the request
/// starts starts with them ([`handing`] → [`hand`]).
pub(crate) fn carried(code: &Code, automation: &str) -> code_sql::Result<Option<roll_auth::mcp::FlowMarks>> {
    let k = code.db.sql().read(|c| Kept::read(c, automation))?;
    if k.is_empty() {
        return Ok(None);
    }
    let m = k.at(crate::db::now_ms());
    Ok(Some(roll_auth::mcp::FlowMarks { untrusted: m.untrusted, private: m.private }))
}

/// Inside a request that might be marked ([`handing`]): an agent grant (`rlg_…`, by its token's
/// hash) the request mints starts with its marks, for the rest of their hour, as a turn's token
/// does.
pub(crate) fn hand_token(code: &Code, hash: &str) -> code_sql::Result<()> {
    let Ok(m) = HANDED.try_with(Marks::clone) else { return Ok(()) };
    code.db.sql().write(|c| m.add_to(c, Table::Token, hash))
}

/// Whether turn `id` keeps outside text for good (a marked token made or changed the routine that
/// asked it): its message is the routine's, and so data, not its maker's words.
pub(crate) fn keeps_untrusted(code: &Code, id: &str) -> code_sql::Result<bool> {
    Ok(code.db.sql().read(|c| Kept::read(c, id))?.untrusted.is_some())
}

/// The marks a bot's turn token starts with, set as it's made (docs/code/bots.md, "Turn tokens"):
/// `untrusted` when the turn's prompt holds outside text (`untrusted`: what), `private` when it
/// holds data that isn't public (`private`: what); what requests that started or messaged it
/// handed it ([`hand`]); and, when it goes on from earlier turns of its session (`inherits`: their
/// conversation is in its context, but for turns up to this `seq`), the marks of their tokens. Each lasts the rest of its hour.
pub(crate) fn start_turn(code: &Code, token: &str, turn: &str, session: &str, untrusted: Option<&str>, private: Option<&str>, inherits: Option<i64>) -> crate::Result<()> {
    let now = crate::db::now_ms();
    let hash = crate::hash_token(token);
    code.db.sql().write(|c| {
        let mut m = Marks::read(c, Table::Handed, turn)?;
        // What it keeps for good (its routine's), as of its own start.
        m.merge(&Kept::read(c, turn)?.at(now));
        if let Some((_, what)) = &m.untrusted {
            crate::bots::outside::note(c, turn, what)?;
        }
        if let Some(since) = inherits {
            let earlier = c.query(
                "SELECT o.hash FROM owner_tokens o JOIN bot_turns e ON e.id = o.turn_id WHERE e.session_id = ? AND e.id <> ? AND e.seq > ?",
                params![session, turn, since],
                |r| r.get::<_, String>(0),
            )?;
            for h in earlier {
                m.merge(&Marks::read(c, Table::Token, &h)?);
            }
        }
        m.merge(&Marks { untrusted: untrusted.map(|w| (now, w.to_string())), private: private.map(|w| (now, w.to_string())) });
        // Outside text it starts with holds it for good (`bot_turns.untrusted`), not only for its
        // token's hour: nothing raises it later (`bots::lower::may_raise`), and a turn going on from
        // it inherits it, full access on or off.
        if let Some((_, what)) = &m.untrusted {
            c.execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn])?;
            crate::bots::outside::note(c, turn, what)?;
        }
        m.clone().live(now).add_to(c, Table::Token, &hash)?;
        Ok::<_, crate::Error>(())
    })
}

/// What a token read from outside in the last hour (its live `untrusted` mark), if it did: a route
/// that must never take such a caller's words as a person's (a person's profile, docs/code/bots.md
/// §7.9; a bot's make outside a card, §4.5) asks, whatever the policy.
pub(crate) fn untrusted_now(code: &Code, bearer: &str) -> crate::Result<Option<String>> {
    let marks = code.db.sql().read(|c| Marks::read(c, Table::Token, &crate::hash_token(bearer)))?;
    Ok(live(&marks.untrusted, crate::db::now_ms()).map(|(what, _)| what.to_string()))
}

/// The tool a bot's turn reads its person's own profile with: its `private` mark never hides
/// another's ([`Guard::mark`]).
pub(crate) const PROFILE_READ: &str = "read_my_profile";

/// What a token read that isn't public in the last hour (its live `private` mark), if it did: a
/// person's profile asks before a bot's turn carries it there (docs/code/bots.md §7.9).
pub(crate) fn private_now(code: &Code, bearer: &str) -> crate::Result<Option<String>> {
    let marks = code.db.sql().read(|c| Marks::read(c, Table::Token, &crate::hash_token(bearer)))?;
    Ok(live(&marks.private, crate::db::now_ms()).map(|(what, _)| what.to_string()))
}

fn live(m: &Option<(i64, String)>, now: i64) -> Option<(&str, i64)> {
    m.as_ref().filter(|(at, _)| now - at < WINDOW_MS).map(|(at, what)| (what.as_str(), at + WINDOW_MS))
}

/// Why a call is refused: roll-access's `flow::why`, word for word (rolld's tests keep them equal).
pub fn why(untrusted: &str, private: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) and private data ({private}) in the last hour; this call sends data out ({call})")
}

/// Why a call at one of the policy's `flow_guard_acts` is refused: roll-access's `flow::why_acts`.
pub fn why_acts(untrusted: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) in the last hour, and this call {call}, one of the policy's flow_guard_acts")
}

/// Why a request of a [`HELD`] route is refused: roll-access's `flow::why_held`.
pub fn why_held(untrusted: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) in the last hour, and this call {call}: words an agent just read never become a bot's standing orders")
}

/// The refusal's message: what the agent tells its person, and when the hold ends (`until`, unix
/// ms: the mark that ends it first, an hour after the read that set it).
fn refusal(why: &str, until: i64) -> String {
    let until = chrono::DateTime::from_timestamp_millis(until).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default();
    format!(
        "refused by roll's flow guard: {why}. roll code's MCP server has no approvals to wait on. Tell the user what you read and what you were about to send; they can do it themselves, or connect you through /v1/mcp with a scoped token, where they can approve it. The hold ends an hour after the read ({until})"
    )
}

/// One tool call's guard: the caller's token and its marks as the call started.
#[derive(Clone)]
pub(crate) struct Guard {
    code: Arc<Code>,
    bearer: String,
    /// sha256 of the bearer token.
    token: String,
    tool: String,
    /// The tool reaches outside roll and isn't read-only.
    egress: bool,
    /// The tool is read-only (`readOnlyHint`): what it answers is what it read.
    read_only: bool,
    marks: Marks,
}

/// The paths of the requests a call made, for whether what its answer read was public.
#[derive(Default)]
pub(crate) struct Reads(std::sync::Mutex<Vec<String>>);

impl Reads {
    /// A request the call sent.
    pub(crate) fn note(&self, path: &str) {
        let path = path.split('?').next().unwrap_or(path);
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(path.to_string());
    }

    /// Whether what `tool` answered (`answer`, its structured content) isn't public. [`OWN`] tools'
    /// never is. A [`LISTS`] tool's is when any of its rows isn't, or can't be shown, public, and
    /// an empty list is nothing. Any other tool's is when any request's repo is a private or
    /// internal one, or one that can't be shown public (no repo in its path, or no request at
    /// all). A bot session's transcript is its session's repo's; any other transcript (a chat's,
    /// an exchange) is private.
    pub(crate) fn private(&self, code: &Code, tool: &str, args: &Value, answer: &Value) -> bool {
        let public = |r: Option<crate::model::RepoRow>| r.is_some_and(|r| Code::is_public(&r));
        if OWN.contains(&tool) {
            return false;
        }
        if let Some((_, keys, row)) = LISTS.iter().find(|(t, _, _)| *t == tool) {
            return !rows_public(code, answer, keys, *row);
        }
        if tool == "bot_session" {
            let session = args.get("session").and_then(Value::as_str).unwrap_or_default();
            let repo: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional().ok().flatten().flatten();
            return !public(repo.and_then(|id| code.db.repo_by_id(&id).ok().flatten()));
        }
        if TRANSCRIPTS.contains(&tool) {
            return true;
        }
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // A call's requests mostly name one repo: each is read once.
        let mut ids: Vec<Option<String>> = seen.iter().map(|p| code.repo_named_by(p).ok().flatten()).collect();
        ids.sort();
        ids.dedup();
        ids.is_empty() || ids.into_iter().any(|id| !public(id.and_then(|id| code.db.repo_by_id(&id).ok().flatten())))
    }
}

/// roll code's read-only tools that answer roll's own figures or settings and no repo's content
/// (prices, usage, runners, sandboxes, machines, the automation catalog): their answer never
/// marks `private`, so a bot that checks them still answers on a public repo.
pub const OWN: &[&str] = &[
    "get_ai_review_pricing",
    "get_review_usage",
    "get_ci_usage",
    "list_ci_runners",
    "list_agent_sandboxes",
    "get_agent_sandbox_usage",
    "list_agent_machines",
    "get_agent_automation_catalog",
];

/// What a row of a [`LISTS`] answer is, for whether it's public.
#[derive(Clone, Copy)]
enum Row {
    /// A repo (`id`).
    Repo,
    /// Something of a repo: `repo_id`, or `repo` (`owner/name`, an id, or `{owner, repo}`).
    /// A row that names none (a routine, most automations) isn't public.
    Of,
    /// A bot: public when it is (`visibility`), never a `members` one.
    Bot,
    /// An agent's: a project's `repo`; a thread's project's; a request's thread's project's.
    Agent,
}

/// roll code's read-only list tools, the keys of their answer that hold rows, and what a row is:
/// what such a tool answers marks `private` only when a row isn't public, so listing an owner's
/// public repos isn't reading private data.
const LISTS: &[(&str, &[&str], Row)] = &[
    ("list_repos", &["items"], Row::Repo),
    ("my_work", &["reviews", "changes", "issues", "inbox"], Row::Of),
    ("search", &["results", "skipped"], Row::Of),
    ("list_bots", &["items"], Row::Bot),
    ("get_bot_access", &["items"], Row::Of),
    ("list_routines", &["items"], Row::Of),
    ("list_agent_threads", &["projects", "threads", "requests"], Row::Agent),
    ("list_agent_automations", &["items"], Row::Of),
];

/// Whether every row under `keys` of `answer` is public (failing closed: an answer or a key that
/// isn't what the tool answers, or a row whose repo can't be told, isn't). Every repo id the rows
/// name is read in one query, and each repo at most once.
fn rows_public(code: &Code, answer: &Value, keys: &[&str], row: Row) -> bool {
    let Some(answer) = answer.as_object() else { return false };
    let rows = |k: &str| answer.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    // An agent's thread names its project, and a request its thread.
    let project = |id: &Value| rows("projects").iter().find(|p| p["id"] == *id).map(|p| &p["repo"]);
    let thread = |id: &Value| rows("threads").iter().find(|t| t["id"] == *id).and_then(|t| project(&t["project"]));
    let ids: Vec<String> = keys
        .iter()
        .flat_map(|k| rows(k))
        .filter_map(|r| match row {
            Row::Repo => r["id"].as_str(),
            Row::Of => r["repo_id"].as_str(),
            Row::Bot | Row::Agent => None,
        })
        .map(str::to_string)
        .collect();
    let known = Known::new(code, ids);
    keys.iter().all(|k| match answer.get(*k) {
        None | Some(Value::Null) => true,
        Some(Value::Array(list)) => list.iter().all(|r| match (row, *k) {
            (Row::Repo, _) => known.public(&r["id"]),
            (Row::Bot, _) => r["visibility"] == "public",
            (Row::Agent, "projects") => known.public(&r["repo"]),
            (Row::Agent, "threads") => project(&r["project"]).is_some_and(|p| known.public(p)),
            (Row::Agent, _) => thread(&r["thread"]).is_some_and(|p| known.public(p)),
            (Row::Of, _) => known.public(r.get("repo_id").filter(|v| v.is_string()).unwrap_or(&r["repo"])),
        }),
        Some(_) => false,
    })
}

/// Repos' visibility for one answer: each repo looked up once (ids given up front in one query).
struct Known<'a> {
    code: &'a Code,
    /// By id, and by `owner/name` as named: public or not, or `false` for no such repo.
    seen: std::cell::RefCell<std::collections::HashMap<String, bool>>,
}

impl<'a> Known<'a> {
    fn new(code: &'a Code, mut ids: Vec<String>) -> Known<'a> {
        ids.sort();
        ids.dedup();
        let mut seen: std::collections::HashMap<String, bool> = ids.iter().map(|id| (id.clone(), false)).collect();
        // A failed read leaves them unknown, each then read on its own.
        match code.db.repos_by_ids(&ids) {
            Ok(found) => seen.extend(found.iter().map(|r| (r.id.clone(), Code::is_public(r)))),
            Err(_) => seen.clear(),
        }
        Known { code, seen: std::cell::RefCell::new(seen) }
    }

    /// Whether a repo an answer names (an id, `owner/name`, or `{id}`, `{full_name}`, `{owner,
    /// repo}`) is public; anything else isn't.
    fn public(&self, r: &Value) -> bool {
        let named = match r {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => match (o.get("id").and_then(Value::as_str), o.get("full_name").and_then(Value::as_str), o.get("owner").and_then(Value::as_str), o.get("repo").and_then(Value::as_str)) {
                (Some(id), ..) => Some(id.to_string()),
                (_, Some(full), ..) => Some(full.to_string()),
                (_, _, Some(owner), Some(repo)) => Some(format!("{owner}/{repo}")),
                _ => None,
            },
            _ => None,
        };
        let Some(named) = named else { return false };
        if let Some(p) = self.seen.borrow().get(&named) {
            return *p;
        }
        let found = match named.split_once('/') {
            Some((o, n)) => self.code.find_repo(o, n).ok(),
            None => self.code.db.repo_by_id(&named).ok().flatten(),
        };
        let p = found.is_some_and(|r| Code::is_public(&r));
        self.seen.borrow_mut().insert(named, p);
        p
    }
}

/// What a request makes public, when its body does (`roll_auth::mcp::makes_public`, the rule
/// roll-access's catalogue gives the same routes, `Row::publishes`): a repo or a bot made without
/// `visibility: private` (`members` for a bot), or changed to `public`.
fn publishes(method: &Method, path: &str, body: Option<&Value>) -> Option<&'static str> {
    let body = body.unwrap_or(&Value::Null);
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let public = roll_auth::mcp::makes_public;
    let (what, made) = match (method.as_str(), parts.as_slice()) {
        ("POST", ["v1", "code", "repos"]) => ("repo", public(body, true)),
        ("PATCH", ["v1", "code", "repos", _, _]) => ("repo", public(body, false)),
        ("POST", ["v1", "code", "agents", _, "machines", _, "projects"]) => ("repo", public(&body["repo"], true)),
        ("POST", ["v1", "code", "agents", _, "bots"]) => ("bot", public(body, true)),
        ("PATCH" | "PUT", ["v1", "code", "agents", _, "bots", _]) => ("bot", public(body, false)),
        _ => return None,
    };
    made.then_some(what)
}

/// The repo a request's path names, found as cluster routing finds it.
fn repo_of(code: &Code, path: &str) -> crate::Result<Option<crate::model::RepoRow>> {
    Ok(code.repo_named_by(path)?.map(|id| code.db.repo_by_id(&id)).transpose()?.flatten())
}

impl Guard {
    /// The guard of a call of `tool` with `bearer` (one read of its marks).
    pub(crate) fn start(code: &Arc<Code>, bearer: &str, tool: &str, definition: Option<&Value>) -> crate::Result<Guard> {
        let token = crate::hash_token(bearer);
        let mut marks = code.db.sql().read(|c| Marks::read(c, Table::Token, &token))?;
        // A bot's turn: what its platform calls read too.
        marks.merge(&grant_marks(code, &token)?);
        let a = definition.map(|d| &d["annotations"]);
        let egress = a.is_some_and(|a| a["openWorldHint"] == true && a["readOnlyHint"] != true);
        let read_only = a.is_some_and(|a| a["readOnlyHint"] == true);
        Ok(Guard { code: code.clone(), bearer: bearer.to_string(), token, tool: tool.to_string(), egress, read_only, marks })
    }

    fn policy(&self) -> &dyn FlowPolicy {
        crate::mcp_policy::policy(&self.code)
    }

    /// Why a request the call makes is refused, if it is, and until when (unix ms).
    pub(crate) fn held(&self, method: &Method, path: &str, body: Option<&Value>) -> Option<(String, i64)> {
        let path = path.split('?').next().unwrap_or(path);
        let now = crate::db::now_ms();
        let (untrusted, untrusted_until) = live(&self.marks.untrusted, now)?;
        let policy = self.policy();
        if !policy.on() {
            return None;
        }
        let actions = policy.about(method.as_str(), path, body).map(|(_, a)| a).unwrap_or_else(|| {
            vec![match *method {
                Method::GET | Method::HEAD | Method::OPTIONS => Action::Read,
                Method::DELETE => Action::Delete,
                _ => Action::Write,
            }]
        });
        let repo = || repo_of(&self.code, path);
        if let Some((private, private_until)) = live(&self.marks.private, now) {
            let call = if self.egress {
                Some(format!("{}, a tool that reaches outside roll", self.tool))
            } else if let Some(what) = publishes(method, path, body) {
                Some(roll_auth::mcp::makes_public_call(&self.tool, what))
            } else if let Some(place) = self.lands(method, path, body) {
                Some(roll_auth::mcp::lands_public_call(&self.tool, &place))
            } else if actions.iter().any(|a| matches!(a, Action::Write | Action::Deploy | Action::Admin)) {
                // (One that can't be looked up counts.)
                repo().map_or_else(|_| Some(crate::service::UNREAD_REPO.to_string()), |r| r.and_then(|r| self.code.sends_out(&r))).map(|p| format!("{}, a write to {p}", self.tool))
            } else {
                None
            };
            if let Some(call) = call {
                return Some((why(untrusted, private, &call), untrusted_until.min(private_until)));
            }
        }
        if let Some(what) = held_route(method, path, body) {
            return Some((why_held(untrusted, &format!("{what} ({})", self.tool)), untrusted_until));
        }
        let action = actions.into_iter().find(|a| policy.holds(*a))?;
        let on = repo().ok().flatten().map(|r| format!(" on {}", r.full_name())).unwrap_or_default();
        Some((why_acts(untrusted, &format!("needs {action} ({}{on})", self.tool)), untrusted_until))
    }

    /// What a refused call says. A bot's turn's hold isn't over in an hour: its conversation holds
    /// what it read, so each later turn of it starts marked again ([`start_turn`]).
    pub(crate) fn refusal(&self, why: &str, until: i64) -> String {
        let turn = self.code.db.sql().query_row("SELECT 1 FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [self.token.as_str()], |_| Ok(())).optional().ok().flatten().is_some();
        if turn {
            return format!(
                "refused by roll's flow guard: {why}. Tell your person what you read and what you were about to do: they can do it themselves. Waiting doesn't end the hold: it lasts as long as this conversation, until they press Start fresh in the chat"
            );
        }
        refusal(why, until)
    }

    /// Where a request's text lands, in words, when that's somewhere anyone reads ([`LANDS`]).
    fn lands(&self, method: &Method, path: &str, body: Option<&Value>) -> Option<String> {
        let body = body.unwrap_or(&Value::Null);
        let (place, params) = LANDS.iter().find_map(|(m, route, place)| matched(m, route, method, path).map(|p| (*place, p)))?;
        let param = |k: &str| params.iter().find(|(n, _)| *n == k).map(|(_, v)| *v).unwrap_or_default();
        let code = &self.code;
        // (One that can't be looked up counts.)
        let unread = || Some(crate::service::UNREAD_REPO.to_string());
        let public_repo = |repo: Option<String>| repo.and_then(|r| code.repo_sends_out(&r)).map(|p| format!("a bot session on {p}"));
        match place {
            Place::Subject => {
                let (kind, id) = (body["subject"]["kind"].as_str().unwrap_or_default(), body["subject"]["id"].as_str().unwrap_or_default());
                public_repo(if matches!(kind, "change" | "work") { code.look_up_repo_of(kind, id).unwrap_or_else(|_| unread()) } else { None })
            }
            Place::Session => public_repo(code.bot_session_repo(param("id"))),
            Place::BotProfile => {
                let bot = format!("{}/{}", param("owner"), param("handle"));
                let sets = body.as_object().is_some_and(|b| roll_auth::mcp::PUBLIC_BOT_FIELDS.iter().any(|f| b.contains_key(*f)));
                (sets && code.bot_is_public(&bot)).then(|| format!("public bot {bot}"))
            }
            Place::Steps => roll_auth::mcp::automation_sends_out(body),
            Place::Turn => {
                let caller = match code.caller(Some(&self.bearer)) {
                    Ok(caller) => caller,
                    Err(crate::Error::Unavailable(_) | crate::Error::Internal(_)) => return public_repo(unread()),
                    Err(_) => return None,
                };
                let turn = caller.bot()?.turn.as_deref()?;
                match crate::bots::turn::turn_by_id(code.db.sql(), turn) {
                    Ok(turn) => public_repo(code.bot_session_repo(&turn?.session)),
                    Err(_) => public_repo(unread()),
                }
            }
        }
    }

    /// Set the marks the call's answer sets (docs/mcp.md, "Flow guard": roll-mcp's `mark_flow`
    /// for a fronted set's tool). Refusals mark nothing; neither does the operator's token.
    /// `reads`: the requests the call sent. Whether it wrote.
    /// Whether `result` brings outside text (what [`Guard::mark`] marks `untrusted`, however recently
    /// the mark was written): a bot turn's answer waits for its threads to ask first.
    pub(crate) fn brings_outside(&self, result: &Value, lockdown: bool) -> bool {
        result["isError"] != true && (TRANSCRIPTS.contains(&self.tool.as_str()) || (!lockdown && outside_record(&result["structuredContent"])))
    }

    pub(crate) fn mark(&self, bearer: &str, args: &Value, reads: &Reads, result: &Value, lockdown: bool) -> crate::Result<bool> {
        if result["isError"] == true {
            return Ok(false);
        }
        // A bot's turn that read outside text holds it for good, every time it does (not only when
        // its token's mark is due): nothing later gives it full_access (`bots::lower::may_raise`).
        if self.brings_outside(result, lockdown) {
            let what = format!("{}, {}", self.tool, if TRANSCRIPTS.contains(&self.tool.as_str()) { "data from the user's systems" } else { "text by someone outside" });
            self.code.db.sql().write(|c| {
                let turn: Option<String> = c.query_row("SELECT turn_id FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [self.token.as_str()], |r| r.get(0)).optional()?;
                let Some(turn) = turn else { return Ok(()) };
                c.execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn.as_str()])?;
                crate::bots::outside::note(c, &turn, &what)
            })?;
        }
        let now = crate::db::now_ms();
        // A mark is written the first time, then at most once a minute.
        let due = |m: &Option<(i64, String)>| m.as_ref().is_none_or(|(at, _)| now - at >= REWRITE_MS);
        let data = TRANSCRIPTS.contains(&self.tool.as_str());
        let untrusted = (data || (!lockdown && outside_record(&result["structuredContent"]))) && due(&self.marks.untrusted);
        // The mark keeps one source. A bot's read of its person's own profile is theirs, not an
        // org's (docs/code/bots.md §7.9), so it never hides another: any other read replaces it at
        // once, and while another's is live a profile read keeps that source's name but still
        // moves the hour on (it is private data too).
        let (due_private, private_what) = match &self.marks.private {
            Some((_, what)) if what == PROFILE_READ && self.tool != PROFILE_READ => (true, self.tool.as_str()),
            Some((at, what)) if what != PROFILE_READ && self.tool == PROFILE_READ && now - at < WINDOW_MS => (due(&self.marks.private), what.as_str()),
            m => (due(m), self.tool.as_str()),
        };
        let private = self.read_only && due_private && reads.private(&self.code, &self.tool, args, &result["structuredContent"]);
        if !(untrusted || private) {
            return Ok(false);
        }
        // A caller that can't be read is an error, never "nothing to mark".
        let caller = match self.code.caller(Some(bearer)) {
            Ok(c) => c,
            Err(e) if crate::bots::lower::active(&self.code) || matches!(e, crate::Error::Unavailable(_) | crate::Error::Internal(_)) => return Err(e),
            Err(_) => return Ok(false),
        };
        if !matches!(caller, Caller::Owner { .. } | Caller::App { .. }) {
            return Ok(false);
        }
        let sql = self.code.db.sql();
        // A bot's turn: its grant on roll's platform is marked the same (docs/code/bots.md §5.14).
        // First, and the token's own mark last: that one says that all of it is done.
        let turn: Option<String> = sql.query_row("SELECT turn_id FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [self.token.as_str()], |r| r.get(0)).optional()?;
        if let Some(turn) = turn {
            let what = if TRANSCRIPTS.contains(&self.tool.as_str()) { format!("{}, data from the user's systems", self.tool) } else { format!("{}, text by someone outside", self.tool) };
            crate::bots::platform::token_marked(&self.code, &turn, untrusted.then_some(what.as_str()), private.then_some(self.tool.as_str()))?;
        }
        if untrusted {
            let what = if data { format!("{}, data from the user's systems", self.tool) } else { format!("{}, text by someone outside", self.tool) };
            sql.execute(
                "INSERT INTO mcp_flow_marks (token_hash, untrusted_at, untrusted_what) VALUES (?, ?, ?) \
                 ON CONFLICT (token_hash) DO UPDATE SET untrusted_at = excluded.untrusted_at, untrusted_what = excluded.untrusted_what",
                params![self.token, now, what],
            )?;
        }
        if private {
            sql.execute(
                "INSERT INTO mcp_flow_marks (token_hash, private_at, private_what) VALUES (?, ?, ?) \
                 ON CONFLICT (token_hash) DO UPDATE SET private_at = excluded.private_at, private_what = excluded.private_what",
                params![self.token, now, private_what],
            )?;
        }
        Ok(true)
    }
}

/// Forget marks whose hour ended (with the MCP server's sessions, once a minute).
pub(crate) fn prune(code: &Code) -> crate::Result<()> {
    let ended = crate::db::now_ms() - WINDOW_MS;
    for table in ["mcp_flow_marks", "mcp_flow_handed"] {
        code.db.sql().execute(&format!("DELETE FROM {table} WHERE COALESCE(untrusted_at, 0) <= ? AND COALESCE(private_at, 0) <= ?"), params![ended, ended])?;
    }
    // What a turn that ended, or a routine or automation that's gone, kept.
    code.db.sql().execute(
        "DELETE FROM mcp_flow_kept WHERE id IN (SELECT id FROM bot_turns WHERE ended_at IS NOT NULL) OR id IN (SELECT id FROM automations WHERE deleted_at IS NOT NULL) \
         OR (id LIKE 'bsc!_%' ESCAPE '!' AND NOT EXISTS (SELECT 1 FROM bot_schedules s WHERE s.id = mcp_flow_kept.id))",
        params![],
    )?;
    Ok(())
}

/// Whether an answer holds an outside record (`"outside": true` anywhere in it).
fn outside_record(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.get("outside") == Some(&Value::Bool(true)) || o.values().any(outside_record),
        Value::Array(a) => a.iter().any(outside_record),
        _ => false,
    }
}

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
//!   internal repo's, or one whose repo can't be shown public (failing closed: a search or a list
//!   across repos, `my_work`, a chat's transcript). The repo is found as the guard's egress check
//!   finds it, from each request the call made (a bot session's from the session). roll's own
//!   `/v1/mcp` decides by the same rule ([`Reads`]): its fronted calls say when what they read was
//!   public (`roll_auth::mcp::PUBLIC_READ`). A public repo's issues and comments mark nothing, so
//!   a bot that read a stranger's issue still answers on that repo.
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
use axum::http::Method;
use code_sql::{OptionalExtension, params};
use roll_auth::scope::Action;
use serde_json::Value;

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
pub const HELD: &[(&str, &str, &str)] = &[("PUT", "/v1/code/agents/{owner}/bots/{handle}/instructions", "changes what a bot is told on every turn")];

/// What a request of a [`HELD`] route does.
fn held_route(method: &Method, path: &str) -> Option<&'static str> {
    HELD.iter().find(|(m, route, _)| matched(m, route, method, path).is_some()).map(|(_, _, what)| *what)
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
"#;

/// A token's marks: when each was last set (unix ms) and by what.
#[derive(Clone, Debug, Default)]
pub(crate) struct Marks {
    untrusted: Option<(i64, String)>,
    private: Option<(i64, String)>,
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
pub(crate) fn refusal(why: &str, until: i64) -> String {
    let until = chrono::DateTime::from_timestamp_millis(until).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default();
    format!(
        "refused by roll's flow guard: {why}. roll code's MCP server has no approvals to wait on. Tell the user what you read and what you were about to send; they can do it themselves, or connect you through /v1/mcp with a scoped token, where they can approve it. The hold ends an hour after the read ({until})"
    )
}

/// One tool call's guard: the caller's token and its marks as the call started.
pub(crate) struct Guard<'a> {
    code: &'a Code,
    bearer: &'a str,
    /// sha256 of the bearer token.
    token: String,
    tool: &'a str,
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

    /// Whether what `tool` read isn't public: any request's repo a private or internal one, or one
    /// that can't be shown public (no repo in its path, or no request at all). A bot session's
    /// transcript is its session's repo's; any other transcript (a chat's, an exchange) is private.
    pub(crate) fn private(&self, code: &Code, tool: &str, args: &Value) -> bool {
        let public = |r: Option<crate::model::RepoRow>| r.is_some_and(|r| Code::is_public(&r));
        if tool == "bot_session" {
            let session = args.get("session").and_then(Value::as_str).unwrap_or_default();
            let repo: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional().ok().flatten().flatten();
            return !public(repo.and_then(|id| code.db.repo_by_id(&id).ok().flatten()));
        }
        if TRANSCRIPTS.contains(&tool) {
            return true;
        }
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        seen.is_empty() || seen.iter().any(|p| !public(repo_of(code, p)))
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
fn repo_of(code: &Code, path: &str) -> Option<crate::model::RepoRow> {
    code.repo_named_by(path).and_then(|id| code.db.repo_by_id(&id).ok().flatten())
}

impl<'a> Guard<'a> {
    /// The guard of a call of `tool` with `bearer` (one read of its marks).
    pub(crate) fn start(code: &'a Code, bearer: &'a str, tool: &'a str, definition: Option<&Value>) -> crate::Result<Guard<'a>> {
        let token = crate::hash_token(bearer);
        let marks = code
            .db
            .sql()
            .query_row("SELECT untrusted_at, untrusted_what, private_at, private_what FROM mcp_flow_marks WHERE token_hash = ?", [token.as_str()], |r| {
                let pair = |at: Option<i64>, what: Option<String>| at.map(|at| (at, what.unwrap_or_default()));
                Ok(Marks { untrusted: pair(r.get(0)?, r.get(1)?), private: pair(r.get(2)?, r.get(3)?) })
            })
            .optional()?
            .unwrap_or_default();
        let a = definition.map(|d| &d["annotations"]);
        let egress = a.is_some_and(|a| a["openWorldHint"] == true && a["readOnlyHint"] != true);
        let read_only = a.is_some_and(|a| a["readOnlyHint"] == true);
        Ok(Guard { code, bearer, token, tool, egress, read_only, marks })
    }

    fn policy(&self) -> &dyn FlowPolicy {
        crate::mcp_policy::policy(self.code)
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
        let action = policy.action(method.as_str(), path, body).unwrap_or(match *method {
            Method::GET | Method::HEAD | Method::OPTIONS => Action::Read,
            Method::DELETE => Action::Delete,
            _ => Action::Write,
        });
        let repo = || repo_of(self.code, path);
        if let Some((private, private_until)) = live(&self.marks.private, now) {
            let call = if self.egress {
                Some(format!("{}, a tool that reaches outside roll", self.tool))
            } else if let Some(what) = publishes(method, path, body) {
                Some(roll_auth::mcp::makes_public_call(self.tool, what))
            } else if let Some(place) = self.lands(method, path, body) {
                Some(roll_auth::mcp::lands_public_call(self.tool, &place))
            } else if matches!(action, Action::Write | Action::Deploy | Action::Admin) {
                repo().filter(Code::is_public).map(|r| format!("{}, a write to public repo {}", self.tool, r.full_name()))
            } else {
                None
            };
            if let Some(call) = call {
                return Some((why(untrusted, private, &call), untrusted_until.min(private_until)));
            }
        }
        if let Some(what) = held_route(method, path) {
            return Some((why_held(untrusted, &format!("{what} ({})", self.tool)), untrusted_until));
        }
        if !policy.holds(action) {
            return None;
        }
        let on = repo().map(|r| format!(" on {}", r.full_name())).unwrap_or_default();
        Some((why_acts(untrusted, &format!("needs {action} ({}{on})", self.tool)), untrusted_until))
    }

    /// Where a request's text lands, in words, when that's somewhere anyone reads ([`LANDS`]).
    fn lands(&self, method: &Method, path: &str, body: Option<&Value>) -> Option<String> {
        let body = body.unwrap_or(&Value::Null);
        let (place, params) = LANDS.iter().find_map(|(m, route, place)| matched(m, route, method, path).map(|p| (*place, p)))?;
        let param = |k: &str| params.iter().find(|(n, _)| *n == k).map(|(_, v)| *v).unwrap_or_default();
        let code = self.code;
        let public_repo = |repo: Option<String>| repo.filter(|r| code.repo_is_public(r)).map(|r| format!("a bot session on public repo {r}"));
        match place {
            Place::Subject => {
                let (kind, id) = (body["subject"]["kind"].as_str().unwrap_or_default(), body["subject"]["id"].as_str().unwrap_or_default());
                public_repo(matches!(kind, "change" | "work").then(|| code.repo_of(kind, id)).flatten())
            }
            Place::Session => public_repo(code.bot_session_repo(param("id"))),
            Place::BotProfile => {
                let bot = format!("{}/{}", param("owner"), param("handle"));
                let sets = body.as_object().is_some_and(|b| roll_auth::mcp::PUBLIC_BOT_FIELDS.iter().any(|f| b.contains_key(*f)));
                (sets && code.bot_is_public(&bot)).then(|| format!("public bot {bot}"))
            }
            Place::Turn => {
                let caller = code.caller(Some(self.bearer)).ok()?;
                let turn = caller.bot()?.turn.as_deref()?;
                let session = crate::bots::turn::turn_by_id(code.db.sql(), turn).ok()??.session;
                public_repo(code.bot_session_repo(&session))
            }
        }
    }

    /// Set the marks the call's answer sets (docs/mcp.md, "Flow guard": roll-mcp's `mark_flow`
    /// for a fronted set's tool). Refusals mark nothing; neither does the operator's token.
    /// `reads`: the requests the call sent. Whether it wrote.
    pub(crate) fn mark(&self, bearer: &str, args: &Value, reads: &Reads, result: &Value, lockdown: bool) -> crate::Result<bool> {
        if result["isError"] == true {
            return Ok(false);
        }
        let now = crate::db::now_ms();
        // A mark is written the first time, then at most once a minute.
        let due = |m: &Option<(i64, String)>| m.as_ref().is_none_or(|(at, _)| now - at >= REWRITE_MS);
        let data = TRANSCRIPTS.contains(&self.tool);
        let untrusted = (data || (!lockdown && outside_record(&result["structuredContent"]))) && due(&self.marks.untrusted);
        let private = self.read_only && due(&self.marks.private) && reads.private(self.code, self.tool, args);
        if !(untrusted || private) || !matches!(self.code.caller(Some(bearer)), Ok(Caller::Owner { .. } | Caller::App { .. })) {
            return Ok(false);
        }
        let sql = self.code.db.sql();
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
                params![self.token, now, self.tool],
            )?;
        }
        Ok(true)
    }
}

/// Forget marks whose hour ended (with the MCP server's sessions, once a minute).
pub(crate) fn prune(code: &Code) -> crate::Result<()> {
    let ended = crate::db::now_ms() - WINDOW_MS;
    code.db.sql().execute("DELETE FROM mcp_flow_marks WHERE COALESCE(untrusted_at, 0) <= ? AND COALESCE(private_at, 0) <= ?", params![ended, ended])?;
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

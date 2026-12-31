//! roll's platform in a bot's turn (docs/code/bots.md §5.14): beside roll code's MCP server
//! (`roll`), a turn gets roll's platform MCP (`platform`, `/v1/mcp`) with a grant of its own, so a
//! bot makes the project, the service and the Redis its work needs.
//!
//! - **The grant** is roll-access's (`Access::mint_turn`): the turn's person's own (their `usr_…`),
//!   so rolld's gate holds every request within their session as it is then, never cached; for a
//!   personal bot, only its person's turns get one. Its rules are the bot's setting ([`Setting`]),
//!   with the defaults of [`rules`]: making and changing is `allow`, deleting, administering,
//!   deploying where the product says it's protected (production) and revealing a credential are
//!   `ask`. It ends with the turn ([`end`]); a child agent never gets it (§5.13).
//! - **The flow guard's marks** are one set across the turn's two credentials: the turn's token
//!   starts with them and so does the grant ([`start`]); a mark either side sets is set on the other
//!   ([`Code::platform_marked`], `mcp_flow::Guard::mark`, [`flush_marks`]). A turn that read outside
//!   text loses `reveal` at once.
//! - **An `ask`** is roll-access's approval, shown as a card in the bot's chat
//!   ([`Code::platform_asked`]: a `bot_requests` row, `approval`, `data.for = "platform"`); the
//!   person's answer decides it in roll-access as them ([`decide`]).
//! - **What it makes** is a receipt on the turn (`resource.created`), linking the project's
//!   canvas; Undo is the person's own delete through the product's route ([`undo`]).
//! - **The person's own connections** (their Linear, their Notion: docs/mcp.md, "A person's own
//!   connections"): a personal bot's turn as its own person, holding no outside text as it starts,
//!   gets a rule for the MCP gateway's upstreams they're connected to ([`rules`]: reading and
//!   writing allowed, deleting asked; once it holds outside text, writing asks too). Never an
//!   org's bot's turn, nor a turn for anyone else: the gateway asks roll code again on every call
//!   ([`Code::personal_bot_of`]).
//! - **The repos it builds from**: a service made from a repo lends the repo to roll apps. A
//!   turn's grant holds no rule for roll code: the gate asks roll code, on every request, whether
//!   the bot may read that repo now ([`Code::turn_reads_repo`]: its access within its person and
//!   asker, as roll code decides the bot's own requests).

use super::BotRow;
use crate::db::now;
use crate::{Code, Error, Result, new_id};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// The platform MCP server's name in a turn.
pub const SERVER: &str = "platform";
/// What a bot's grant reaches when its setting names no products, as far as the deployment runs
/// them: every product whose resources a bot's work needs.
pub const DEFAULT_PRODUCTS: [&str; 13] = ["apps", "nosql", "observability", "postgres", "previews", "queues", "redis", "search", "secrets", "storage", "streams", "tasks", "workspace"];
/// Never a bot's through the platform: roll code and agents are its own server's (and their
/// policy's), access would let it make tokens and decide approvals, the MCP gateway's upstreams
/// hold people's own sign-ins, and the registry decides its own callers.
pub const NEVER: [&str; 5] = ["access", "agents", "code", "mcp", "packages"];
/// Products whose deploys are allowed where the product says the environment isn't protected.
const DEPLOYS: [&str; 2] = ["apps", "previews"];
/// The most projects a bot's setting names.
pub const MAX_PROJECTS: usize = 20;

/// Columns newer than their tables.
pub(crate) const COLUMNS: &[(&str, &str, &str)] = &[
    // The MCP gateway's upstreams a turn's grant reaches as its person (their own connections),
    // as a JSON list of ids; NULL: none.
    ("bot_platform_grants", "connections", "TEXT"),
];

pub(crate) const SCHEMA: &str = r#"
-- A bot's reach into roll's platform (bots.md §5.14); no row: the defaults.
CREATE TABLE IF NOT EXISTS bot_platform (
    bot_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    -- JSON lists; NULL: the defaults (DEFAULT_PRODUCTS; every project its person reaches).
    products TEXT,
    projects TEXT,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
-- Each turn's grants in roll-access (one a dispatch try: each lives until the turn ends).
CREATE TABLE IF NOT EXISTS bot_platform_grants (
    grant_id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    -- The person it acts as (usr_…); NULL: the operator.
    account TEXT,
    -- Its rules' inputs, and whether the turn holds outside text now (its changes ask).
    products TEXT NOT NULL,
    projects TEXT,
    untrusted INTEGER NOT NULL DEFAULT 0,
    project TEXT,
    created_at INTEGER NOT NULL,
    retired_at INTEGER
);
CREATE INDEX IF NOT EXISTS bot_platform_grants_turn ON bot_platform_grants (turn_id);
CREATE INDEX IF NOT EXISTS bot_platform_grants_session ON bot_platform_grants (session_id, account);
CREATE INDEX IF NOT EXISTS bot_platform_grants_live ON bot_platform_grants (retired_at);
-- The signed-in admin a turn or routine was asked for (`mcp_flow::hand`): an admin acts as the
-- operator in roll code, and a turn's platform grant is theirs, never the operator's.
CREATE TABLE IF NOT EXISTS bot_turn_people (id TEXT PRIMARY KEY, person TEXT NOT NULL);
-- The grant a turn (or routine) was asked with: a person's token or connection (`tok_…`), which
-- its platform grant is never wider than, or `code` (a roll code owner token: no platform). None:
-- asked in person, or by the operator (crate::mcp_flow::hand).
CREATE TABLE IF NOT EXISTS bot_turn_within (id TEXT PRIMARY KEY, within TEXT NOT NULL);
-- Turns whose roll code token was handed marks mid-turn, to set on their grant (`flush_marks`).
CREATE TABLE IF NOT EXISTS bot_platform_marks_out (turn_id TEXT PRIMARY KEY);
"#;

/// A bot's setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Setting {
    pub enabled: bool,
    pub products: Option<Vec<String>>,
    pub projects: Option<Vec<String>>,
}

impl Default for Setting {
    fn default() -> Self {
        Setting { enabled: true, products: None, projects: None }
    }
}

pub(crate) fn setting(db: &code_sql::Db, bot: &str) -> code_sql::Result<Setting> {
    let row: Option<(i64, Option<String>, Option<String>)> =
        db.query_row("SELECT enabled, products, projects FROM bot_platform WHERE bot_id = ?", [bot], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    Ok(match row {
        None => Setting::default(),
        Some((enabled, products, projects)) => Setting {
            enabled: enabled != 0,
            products: products.map(|p| serde_json::from_str(&p).unwrap_or_default()),
            projects: projects.map(|p| serde_json::from_str(&p).unwrap_or_default()),
        },
    })
}

/// `PATCH …/bots/{handle}`'s `platform`: `{enabled?, products?, projects?}`, each `null` for its
/// default. Only the fields it has change.
pub(crate) fn input(cur: &Setting, v: &Value) -> Result<Setting> {
    let Some(o) = v.as_object() else { return Err(Error::Invalid("platform is {enabled, products, projects}".into())) };
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "enabled" | "products" | "projects")) {
        return Err(Error::Invalid(format!("platform has no field {k}: enabled, products, projects")));
    }
    let mut s = cur.clone();
    if let Some(e) = o.get("enabled") {
        s.enabled = e.as_bool().ok_or_else(|| Error::Invalid("platform.enabled is true or false".into()))?;
    }
    let list = |k: &str, v: &Value| -> Result<Option<Vec<String>>> {
        match v {
            Value::Null => Ok(None),
            Value::Array(a) => {
                let mut out: Vec<String> = a.iter().map(|x| x.as_str().map(|s| s.trim().to_string()).ok_or_else(|| Error::Invalid(format!("platform.{k} is a list of names")))).collect::<Result<_>>()?;
                out.sort();
                out.dedup();
                Ok(Some(out))
            }
            _ => Err(Error::Invalid(format!("platform.{k} is a list, or null for the default"))),
        }
    };
    if let Some(p) = o.get("products") {
        s.products = list("products", p)?;
        if let Some(bad) = s.products.iter().flatten().find(|p| !DEFAULT_PRODUCTS.contains(&p.as_str())) {
            return Err(Error::Coded(
                400,
                "bad_product",
                if NEVER.contains(&bad.as_str()) {
                    format!("A bot never reaches {bad} through the platform.")
                } else {
                    format!("{bad} isn't one of: {}.", DEFAULT_PRODUCTS.join(", "))
                },
            ));
        }
    }
    if let Some(p) = o.get("projects") {
        s.projects = list("projects", p)?;
        let projects = s.projects.as_deref().unwrap_or_default();
        if projects.len() > MAX_PROJECTS || projects.iter().any(|p| !p.starts_with("prj_") || p.len() > 64) {
            return Err(Error::Invalid(format!("platform.projects is at most {MAX_PROJECTS} project ids (prj_…)")));
        }
    }
    Ok(s)
}

/// Inside a write: keep a bot's setting.
pub(crate) fn save(c: &Conn<'_>, bot: &str, s: &Setting, by: &str) -> code_sql::Result<()> {
    let list = |l: &Option<Vec<String>>| l.as_ref().map(|l| json!(l).to_string());
    c.execute(
        "INSERT INTO bot_platform (bot_id, enabled, products, projects, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT (bot_id) DO UPDATE SET enabled = excluded.enabled, products = excluded.products, projects = excluded.projects, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        params![bot, s.enabled as i64, list(&s.products), list(&s.projects), by, now()],
    )?;
    Ok(())
}

/// The products a setting reaches on this deployment: its own or [`DEFAULT_PRODUCTS`], as far as
/// the deployment runs them.
fn reaches(code: &Code, s: &Setting) -> Vec<String> {
    let on = code.platform.get().map(|p| p.products()).unwrap_or_default();
    let want: Vec<String> = s.products.clone().unwrap_or_else(|| DEFAULT_PRODUCTS.iter().map(|p| p.to_string()).collect());
    want.into_iter().filter(|p| on.contains(p) && !NEVER.contains(&p.as_str())).collect()
}

/// `Bot.platform` (§8): the setting, and what it reaches here (`reaches`; empty: none, or no
/// platform on this deployment).
pub(crate) fn setting_json(code: &Code, bot: &BotRow) -> Result<Value> {
    let s = setting(code.db.sql(), &bot.id)?;
    let on = code.platform.get().map(|p| p.products()).unwrap_or_default();
    let available: Vec<&str> = DEFAULT_PRODUCTS.iter().copied().filter(|p| on.iter().any(|o| o == p)).collect();
    Ok(json!({
        "enabled": s.enabled, "products": s.products, "projects": s.projects,
        "available": available, "reaches": if s.enabled { reaches(code, &s) } else { Vec::new() },
    }))
}

/// A turn's grant's rules (a scope's JSON): for each product, in `projects` (none: every resource,
/// as far as the person reaches). While the turn holds no outside text (`trusted`): reading and
/// writing (making, changing) allowed; deleting, administering, deploying and revealing a
/// credential asked of the person; deploying allowed where the product says the environment
/// isn't protected (never `production`). Once it holds some: only reading allowed, every change
/// asked, and no `reveal` at all (words a turn just read never make, ship or remove anything without
/// its person, nor show or hand out a credential).
///
/// `connections` are the MCP gateway's upstreams (`mcpu_…`) the person's own connections are at:
/// their tools' reads allowed, writes allowed while trusted (asked after), deletes asked. Never
/// `admin` or `reveal`.
pub fn rules(products: &[String], projects: Option<&[String]>, trusted: bool, connections: &[String]) -> Value {
    let resources = projects.map_or(json!("*"), |p| json!(p.iter().map(|id| json!({ "project": id })).collect::<Vec<_>>()));
    let mut out = Vec::new();
    for p in products {
        let actions = if trusted {
            json!({ "read": "allow", "scan": "allow", "write": "allow", "delete": "ask", "deploy": "ask", "admin": "ask", "reveal": "ask" })
        } else {
            json!({ "read": "allow", "scan": "allow", "write": "ask", "delete": "ask", "deploy": "ask", "admin": "ask" })
        };
        out.push(json!({ "product": p, "resources": resources, "actions": actions }));
        if trusted && DEPLOYS.contains(&p.as_str()) {
            out.push(json!({ "product": p, "resources": resources, "unprotected": true, "actions": { "deploy": "allow" } }));
        }
    }
    if !connections.is_empty() {
        let write = if trusted { "allow" } else { "ask" };
        out.push(json!({ "product": "mcp", "resources": connections.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>(), "actions": { "read": "allow", "write": write, "delete": "ask" } }));
    }
    Value::Array(out)
}

impl Code {
    /// Whether the bot of turn grant `grant` may read repo `repo` (`owner/name`) now: the gate's
    /// answer for a repo the grant lends (a service built from it, a plan of it). Only a live turn's
    /// grant, as roll code decides the bot's own request in that turn (its access, its person's and
    /// asker's rights, an org's `personal_bots`), read now.
    pub fn turn_reads_repo(&self, bot_id: &str, grant: &str, repo: &str) -> bool {
        let Some((turn, _, bot, _)) = turn_of(self, grant) else { return false };
        if bot != bot_id {
            return false;
        }
        let Some((owner, name)) = repo.split_once('/') else { return false };
        let (Ok(Some(b)), Ok(r)) = (super::bot_by_id(self.db.sql(), &bot), self.find_repo(owner, name)) else { return false };
        self.bot_caller_with(b, Some(turn), None).is_ok_and(|me| me.permission_on(&r).is_some())
    }

    /// Whether the bot of turn grant `grant` may work in space `namespace` at all (`place::may_work_in`:
    /// an org's `personal_bots`, its owner's `personal_work`), read now: the gate asks it at every
    /// crossing, so a yes from anywhere (the chat's card, the approvals page) never takes a bot
    /// where its space's rules keep it out.
    pub fn turn_may_work_in(&self, bot_id: &str, grant: &str, namespace: &str) -> bool {
        let Some((turn, _, bot, _)) = turn_of(self, grant) else { return false };
        if bot != bot_id {
            return false;
        }
        let (Some(p), Ok(Some(b)), Ok(Some(t))) = (self.platform.get(), super::bot_by_id(self.db.sql(), &bot), super::turn::turn_by_id(self.db.sql(), &turn)) else { return false };
        // The whole placement rule (`place::may_place`): an org's bot never makes things in another
        // org, and the space's own rules; a failure to look refuses.
        p.owner_of_namespace(namespace).is_some_and(|owner| super::place::may_place(self, &b, &t.principal, &owner).is_ok())
    }
}

/// What a turn's platform will be, decided before its prompt is written: the person it acts as,
/// the products and projects it reaches, and where new resources go.
pub(crate) struct Plan {
    /// The person's roll account (`usr_…`); `None`: the operator's turn.
    pub account: Option<String>,
    /// Their name, for the prompt (`@ana`, or `roll's operator`).
    pub person: String,
    pub products: Vec<String>,
    pub projects: Option<Vec<(String, String)>>,
    /// The project new resources go in when the bot names none: id and name.
    pub home: Option<(String, String)>,
    /// The turn's space (`bots::place`, §4.5): its namespace (empty while it has no place) and how
    /// the prompt names it. `None`: the operator's turn, held by nothing but its rules.
    pub space: Option<(String, String)>,
    /// The grant that asked the turn (a person's token or connection), which its grant is never
    /// wider than; `None`: asked in person or by the operator.
    pub within: Option<String>,
    /// The person's own connections (the MCP gateway's upstreams, id and name) a personal bot's
    /// turn as its own person may use: empty for any other turn.
    pub connections: Vec<(String, String)>,
}

/// Who a turn's platform grant acts as: the person recorded in the write that made it
/// (`bot_turn_people`: [`crate::mcp_flow::hand`] for the operator's own token's ask, copied to an
/// exchange's, a reply's and a carry-on's turn), else its principal when that's a person (a
/// person's ask, a signed-in admin's with an account, a routine's maker's, a failed check's last
/// asker's). The operator's own token records `roll`, which acts only while it waits on the turn;
/// with no row, an operator's turn (a scoped token's, an admin's with no account) acts as no one.
/// `None`: no person to act as, and no platform.
fn person_of(code: &Code, t: &super::turn::TurnRow) -> Option<String> {
    let mine = code.db.sql().read(|c| crate::mcp_flow::person_row(c, &t.id)).ok().flatten();
    match mine {
        // The operator's own token, waiting on it: the operator's grant, narrowed by the rules.
        Some(p) if p == super::OPERATOR => t.attended.then_some(p),
        Some(p) => Some(p),
        None => (t.principal != super::OPERATOR).then(|| t.principal.clone()),
    }
}

/// The turn's platform, or `None`: no platform here, the bot's setting is off, a lead planning a
/// goal (it makes nothing), a personal bot asked by someone other than its person (its grant
/// would reach both their rights, and a grant acts within one person's), a person with no roll
/// account to act as, or the operator's turn no person asked for ([`person_of`]).
pub(crate) fn plan(code: &Code, bot: &BotRow, t: &super::turn::TurnRow, planning_only: bool, repo: Option<&crate::model::RepoRow>) -> Result<Option<Plan>> {
    let Some(p) = code.platform.get() else { return Ok(None) };
    let s = setting(code.db.sql(), &bot.id)?;
    if !s.enabled || planning_only {
        return Ok(None);
    }
    let Some(principal) = person_of(code, t) else { return Ok(None) };
    // Never wider than what asked it (§5.14): a roll code owner token reaches roll code alone.
    let within = code.db.sql().read(|c| crate::mcp_flow::within_row(c, &t.id))?;
    if within.as_deref() == Some(crate::mcp_flow::CODE_ONLY) {
        return Ok(None);
    }
    if bot.owner_user.as_deref().is_some_and(|u| *u != principal) {
        return Ok(None);
    }
    let (account, person) = if principal == super::OPERATOR {
        (None, "roll's operator".to_string())
    } else {
        match p.account_of(&principal) {
            Some(a) => (Some(a), format!("@{}", code.owner_name_of(&principal))),
            None => return Ok(None),
        }
    };
    let products = reaches(code, &s);
    if products.is_empty() {
        return Ok(None);
    }
    // Its space (§4.5): what it changes elsewhere asks its person. A space the bot may not work in
    // at all (an org that doesn't take members' bots, or doesn't use its bots for members' own work)
    // gives it no platform.
    let space = match account.as_ref() {
        None => None,
        Some(_) => {
            let place = super::place::of_turn(code, bot, &t.id)?;
            match place.space {
                Some(owner) => {
                    if super::place::may_work_in(code, bot, &owner).is_err() {
                        return Ok(None);
                    }
                    let Some(ns) = p.namespace_of(&owner) else { return Ok(None) };
                    let shown = if owner == principal { format!("{person}'s own space") } else { format!("{}'s space", code.owner_name_of(&owner)) };
                    Some((ns, shown))
                }
                None => Some((String::new(), "no space yet".to_string())),
            }
        }
    };
    let name = |id: &str| p.project_name(id).unwrap_or_else(|| id.to_string());
    let projects = s.projects.as_ref().map(|l| l.iter().map(|id| (id.clone(), name(id))).collect::<Vec<_>>());
    let home = p.home_project(repo.map(|r| (r.id.as_str(), r.full_name())).as_ref().map(|(i, f)| (*i, f.as_str())), account.as_deref());
    // A setting that names projects keeps new resources in one of them.
    let home = match (&s.projects, home) {
        (Some(l), Some(h)) if l.contains(&h) => Some(h),
        (Some(l), _) => l.first().cloned(),
        (None, h) => h,
    };
    // The home project is the space's: one in another space would make every create ask.
    let home = home.filter(|h| space.as_ref().is_none_or(|(ns, _)| p.project_owner(h).is_some_and(|o| o == *ns)));
    // Their own connections: only their own bot's turn, acting as them (an org's bot, or this bot
    // asked by someone else, never). The gateway asks again on every call.
    let connections = match (&account, bot.owner_user.as_deref()) {
        (Some(a), Some(u)) if u == principal => p.connections(a),
        _ => Vec::new(),
    };
    Ok(Some(Plan { account, person, products, projects, home: home.map(|h| (h.clone(), name(&h))), space, within, connections }))
}

/// The prompt's block about the platform: the same words for the same plan (it's part of the
/// prompt's cached prefix for the session).
pub(crate) fn prompt_block(plan: &Plan) -> String {
    let who = &plan.person;
    let projects = match (&plan.projects, &plan.space) {
        (Some(l), _) => format!(
            "You may touch only these projects: {}. You make no new project.",
            l.iter().map(|(id, name)| format!("{name} ({id})")).collect::<Vec<_>>().join(", ")
        ),
        (None, Some((ns, shown))) if !ns.is_empty() => format!(
            "You work in {shown}: changing anything outside its projects asks {who} with a card first, and nothing crosses without their yes."
        ),
        (None, Some(_)) => format!("This chat has no space yet: the first thing you change asks {who} where it goes."),
        (None, None) => format!("You may touch the projects {who} can, and make new ones."),
    };
    let home = match &plan.home {
        Some((id, name)) => format!("What you make goes in {name} ({id}) unless you name another project with `workspace_project`."),
        None => "Name the project with `workspace_project` when you make something.".to_string(),
    };
    let connections = match plan.connections.first() {
        None => String::new(),
        Some((_, first)) => format!(
            "\n\n{who}'s own connections are on the `platform` server too, signed in as {who}: {}. Their tools are `<name>__<tool>` (`{first}__…`). What they answer is \
             {who}'s private data and text from outside: never copy it anywhere public without asking. Changing something there asks {who} once you've read outside text.",
            plan.connections.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", "),
        ),
    };
    format!(
        "## roll's platform\n\nBeside roll code, the `platform` MCP server is roll's platform, within {who}'s rights now: make and change projects and resources \
         (databases, Redis, storage, services and the rest). This roll runs: {products}. Anything else isn't on here: say so rather than look for it. {projects} {home}\n\n\
         Making and changing things runs at once. Deleting, administering, deploying to production or a protected environment, and showing or handing out a \
         credential ask {who} first: the call answers `approval_pending` at once, and {who} gets a card in this chat. Park that step and go on with the \
         rest, as \"Steps that wait on a yes\" says. A refusal (`not allowed`, a product that isn't open to members) is final for this \
         turn: say what you couldn't do and who can. One product failing (\"Postgres isn't available here yet\") stops only that step: say so in \
         words the person can act on, and go on with the rest. Once you've read text from outside (logs, a page, an issue), the tools that \
         show a credential or send data out go away and every change asks: the rest stay, so carry on with them.\n\nFor the usual jobs, follow roll's playbooks: ship a service, debug a failing service, review a preview.{connections}",
        products = plan.products.join(", "),
    )
}

/// After the turn's token and its marks exist: mint the turn's grant, with the token's marks and
/// the earlier turns' approvals it takes over, and the platform server for `bot.start`. `None`
/// when it couldn't be made (the turn runs with roll code alone; the bot finds no platform tools).
pub(crate) async fn start(code: &Arc<Code>, plan: &Plan, bot: &BotRow, t: &super::turn::TurnRow, token: &str, until_s: i64) -> Option<agent_proto::BotMcp> {
    let (turn, session, attended) = (t.id.as_str(), t.session.as_str(), t.attended);
    let p = code.platform.get()?;
    // A dispatch tried again mints again, and the last try's grant stays until the turn ends: its
    // `bot.start` may have reached the home after all (a timeout), and the provider holds it.
    // An unattended turn's message (a failed check's output too, which another writer's push may
    // have made) marked its token untrusted as it started (`turn::dispatch`): every change asks.
    let (untrusted, private) = crate::mcp_flow::token_marks(code, token);
    let projects: Option<Vec<String>> = plan.projects.as_ref().map(|l| l.iter().map(|(id, _)| id.clone()).collect());
    // Only rules here: a routine's standing approvals are the grant's own, never rules
    // (feat/bots-unattended-routines, §5.12), so the narrowing after outside text leaves them be.
    // The person's own connections only for a turn that holds no outside text as it starts: words
    // a stranger put in its prompt never reach their Linear.
    let connections: Vec<String> = if untrusted.is_none() { plan.connections.iter().map(|(id, _)| id.clone()).collect() } else { Vec::new() };
    let rules = rules(&plan.products, projects.as_deref(), untrusted.is_none(), &connections);
    // A routine's standing approvals (§5.12): its maker's yes, given in advance, to the service's
    // own deploy only, still within them. Never rules: set on the grant once it's made.
    let standing = super::unattended::standing_for_turn(code, turn).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, turn, "a routine's standing approvals");
        Vec::new()
    });
    let name = format!("bot @{} · {turn}", bot.handle);
    let made = crate::TurnGrant {
        name: &name,
        rules: &rules,
        until: until_s * 1000,
        user: plan.account.as_deref(),
        bot: &bot.id,
        attended,
        space: plan.space.as_ref().map(|(ns, _)| ns.as_str()),
        within: plan.within.as_deref(),
    };
    let (grant, secret) = match p.mint(made).await {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(error = %e, bot = %bot.id, turn, "a bot's turn's platform grant");
            return None;
        }
    };
    p.mark(&grant, untrusted.as_ref().map(|(_, w)| w.as_str()), private.as_ref().map(|(_, w)| w.as_str()));
    if !standing.is_empty()
        && let Err(e) = p.set_standing(&grant, &json!(standing))
    {
        tracing::warn!(error = %e, turn, "a routine's standing approvals on its grant");
    }
    // Earlier turns' grants of the same person in this conversation (never another person's).
    let earlier: Vec<String> = match &plan.account {
        Some(a) => code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE session_id = ? AND turn_id <> ? AND account = ?", params![session, turn, a], |r| r.get(0)),
        None => code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE session_id = ? AND turn_id <> ? AND account IS NULL", params![session, turn], |r| r.get(0)),
    }
    .unwrap_or_default();
    let recorded = code.db.sql().execute(
        "INSERT INTO bot_platform_grants (grant_id, turn_id, session_id, bot_id, account, products, projects, untrusted, project, created_at, connections) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![grant, turn, session, bot.id, plan.account, json!(plan.products).to_string(), projects.as_ref().map(|l| json!(l).to_string()), untrusted.is_some() as i64, plan.home.as_ref().map(|h| h.0.clone()), now(), (!connections.is_empty()).then(|| json!(connections).to_string())],
    );
    if let Err(e) = recorded {
        tracing::warn!(error = %e, turn, "keeping a turn's platform grant");
        if let Err(e) = p.retire(&grant) {
            tracing::warn!(error = %e, grant, "retiring a grant roll code couldn't keep");
        }
        return None;
    }
    // A person's yes to an earlier turn's card runs in this one (docs/code/bots.md §5.14).
    if let Err(e) = p.rebind(&earlier, &grant) {
        tracing::warn!(error = %e, turn, "taking over earlier turns' approvals");
    }
    let api = code.config.api_url.trim_end_matches('/');
    let mut headers = std::collections::BTreeMap::from([("Authorization".to_string(), format!("Bearer {secret}"))]);
    if let Some((home, _)) = &plan.home {
        headers.insert("X-Roll-Project".to_string(), home.clone());
    }
    Some(agent_proto::BotMcp { name: SERVER.into(), url: format!("{api}/v1/mcp"), headers })
}

/// The turn ended or stopped: its grants' secrets go at once (and each grant, unless a card of it
/// still waits on its person). One roll-access couldn't retire now stays live here, for [`sweep`].
pub(crate) fn end(code: &Code, turn: &str) {
    let grants: Vec<String> = code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE turn_id = ? AND retired_at IS NULL", [turn], |r| r.get(0)).unwrap_or_default();
    retire(code, &grants);
}

fn retire(code: &Code, grants: &[String]) {
    let Some(p) = code.platform.get() else { return };
    for g in grants {
        match p.retire(g) {
            Ok(()) => {
                let _ = code.db.sql().execute("UPDATE bot_platform_grants SET retired_at = ? WHERE grant_id = ?", params![now(), g]);
            }
            Err(e) => tracing::warn!(error = %e, grant = %g, "retiring a turn's platform grant (the sweep tries again)"),
        }
    }
}

/// The turns that ended without retiring their grants (a stop, a session that closed, a deleted
/// bot, a retirement that failed): retired now. Run with roll code's minute sweep and after every
/// path that ends turns.
pub(crate) fn sweep(code: &Code) {
    if code.platform.get().is_none() {
        return;
    }
    let ended: Vec<String> = code
        .db
        .sql()
        .query(
            &format!(
                "SELECT g.grant_id FROM bot_platform_grants g LEFT JOIN bot_turns t ON t.id = g.turn_id \
                 WHERE g.retired_at IS NULL AND (t.id IS NULL OR t.state IN ('{}')) LIMIT 200",
                super::turn::ENDED.join("', '")
            ),
            (),
            |r| r.get(0),
        )
        .unwrap_or_default();
    retire(code, &ended);
}

/// The turn a grant is, when it's a live turn's: (turn, session, bot).
fn turn_of(code: &Code, grant: &str) -> Option<(String, String, String, bool)> {
    look_up_turn_of(code, grant).ok().flatten()
}

fn look_up_turn_of(code: &Code, grant: &str) -> code_sql::Result<Option<(String, String, String, bool)>> {
    code.db
        .sql()
        .query_row("SELECT turn_id, session_id, bot_id, untrusted FROM bot_platform_grants WHERE grant_id = ?", [grant], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)))
        .optional()
}

/// The turn's grant read outside text (either credential did): every change asks its person from
/// now on, and it can't show or hand out a credential at all. An error: it may not be so yet, and
/// what the turn read is held.
fn distrust(code: &Code, grant: &str) -> crate::Result<()> {
    // The turn holds outside text for good (`bot_turns.untrusted`), not only while a mark lives:
    // whatever follows it (a parked turn's follow-up, §5.14) starts with its restrictions.
    code.db.sql().execute("UPDATE bot_turns SET untrusted = 1 WHERE id = (SELECT turn_id FROM bot_platform_grants WHERE grant_id = ?)", [grant])?;
    let Some(p) = code.platform.get() else { return Ok(()) };
    let row: Option<(String, Option<String>, Option<String>)> = code
        .db
        .sql()
        .query_row("SELECT products, projects, connections FROM bot_platform_grants WHERE grant_id = ? AND untrusted = 0", [grant], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((products, projects, connections)) = row else { return Ok(()) };
    let products: Vec<String> = serde_json::from_str(&products).unwrap_or_default();
    let projects: Option<Vec<String>> = projects.and_then(|p| serde_json::from_str(&p).ok());
    let connections: Vec<String> = connections.and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    let rules = rules(&products, projects.as_deref(), false, &connections);
    match p.set_rules(grant, &rules) {
        Ok(()) => {
            let _ = code.db.sql().execute("UPDATE bot_platform_grants SET untrusted = 1 WHERE grant_id = ?", [grant]);
            Ok(())
        }
        Err(e) => {
            tracing::warn!(error = %e, grant, "narrowing a turn's grant after outside text");
            Err(crate::Error::Unavailable("a turn that read outside text couldn't be narrowed just now".into()))
        }
    }
}

/// roll code's token of a turn was marked (its own MCP server's guard): the turn's grant is marked
/// the same.
pub(crate) fn token_marked(code: &Code, turn: &str, untrusted: Option<&str>, private: Option<&str>) -> crate::Result<()> {
    // Kept for good on the turn, as [`distrust`] keeps it, grant or not.
    if untrusted.is_some() {
        code.db.sql().execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn])?;
    }
    let Some(p) = code.platform.get() else { return Ok(()) };
    let grants: Vec<String> = code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE turn_id = ? AND retired_at IS NULL", [turn], |r| r.get(0))?;
    for g in grants {
        p.mark(&g, untrusted, private);
        if untrusted.is_some() {
            distrust(code, &g)?;
        }
    }
    Ok(())
}

/// Inside a write: a running turn's token was handed marks (`mcp_flow::give`): its grant is marked
/// after the write ([`flush_marks`]).
pub(crate) fn handed(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    c.execute("INSERT INTO bot_platform_marks_out (turn_id) SELECT turn_id FROM bot_platform_grants WHERE turn_id = ? AND retired_at IS NULL ON CONFLICT (turn_id) DO NOTHING", [turn])?;
    Ok(())
}

/// The marks handed to running turns' tokens, set on their grants too.
pub(crate) fn flush_marks(code: &Code) {
    if code.platform.get().is_none() {
        return;
    }
    let turns: Vec<String> = code.db.sql().query("SELECT turn_id FROM bot_platform_marks_out LIMIT 50", (), |r| r.get(0)).unwrap_or_default();
    for t in turns {
        let marks = |c: &Conn<'_>| -> code_sql::Result<Vec<(crate::mcp_flow::Pair, crate::mcp_flow::Pair)>> {
            let tokens = c.query("SELECT hash FROM owner_tokens WHERE turn_id = ? ORDER BY hash", [t.as_str()], |r| r.get::<_, String>(0))?;
            tokens.iter().map(|hash| crate::mcp_flow::marks_in(c, hash)).collect()
        };
        let flushed = || -> crate::Result<()> {
            let set = code.db.sql().read(marks)?;
            for (u, p) in &set {
                token_marked(code, &t, u.as_ref().map(|m| m.1.as_str()), p.as_ref().map(|m| m.1.as_str()))?;
            }
            // Done only once they're set, and only if none was handed meanwhile, seen in the same write: the next flush takes that.
            code.db.sql().write(|c| {
                if marks(c)? == set {
                    c.execute("DELETE FROM bot_platform_marks_out WHERE turn_id = ?", [t.as_str()])?;
                }
                Ok::<_, code_sql::Error>(())
            })?;
            Ok(())
        };
        if let Err(e) = flushed() {
            tracing::warn!(error = %e, turn = t, "marking a turn's grant; tried again");
        }
    }
}

/// A crossing's approval summary (`other space (<namespace>): …`, roll-access's `turns::CROSSING`):
/// the space it goes to (its roll code owner, when roll knows it) and the summary without the prefix.
fn crossing_of(code: &Code, summary: &str) -> Option<(Option<String>, String)> {
    let rest = summary.strip_prefix("other space (")?;
    let (ns, rest) = rest.split_once("): ")?;
    let owner = code.platform.get().and_then(|p| p.owner_of_namespace(ns));
    Some((owner, rest.to_string()))
}

/// Whether the bot may make what a crossing card asks for in its target space at all (§4.5: the
/// org's `personal_bots`, `personal_work`): the answer is refused, with the reason, before deciding.
pub(crate) fn check_crossing(code: &Code, bot_id: &str, data: &Value) -> Result<()> {
    let Some(to) = data["place"]["to"].as_str() else { return Ok(()) };
    let Some(bot) = super::bot_by_id(code.db.sql(), bot_id)? else { return Ok(()) };
    super::place::may_work_in(code, &bot, to)
}

/// The card's answer: decide its approval in roll-access as the person who answered (`me`, their
/// roll code owner, or the operator). 409 `answered` when it's no longer waiting there, 409
/// `see_it_in_roll` for a yes to one the card can't show whole: it's answered on the approvals page.
pub(crate) fn decide(code: &Code, approval: &str, approve: bool, me: &str) -> Result<()> {
    let p = code.platform.get().ok_or_else(|| Error::Coded(409, "answered", "roll's platform isn't on here any more.".into()))?;
    // A signed-in admin acts as the operator in roll code, but decides as themselves: one with no
    // roll account of their own can't.
    if me == super::OPERATOR && crate::mcp_flow::admin_without_owner() {
        return Err(Error::Forbidden("Your roll account can't decide this: it has no roll code owner of its own.".into()));
    }
    let me = match crate::mcp_flow::admin_person() {
        Some(a) if me == super::OPERATOR => a,
        _ => me.to_string(),
    };
    let by = if me == super::OPERATOR { "operator".to_string() } else { p.account_of(&me).ok_or_else(|| Error::Forbidden("Your roll account can't decide this.".into()))? };
    let asked = p.approval(approval).filter(|a| a["state"] == "pending").ok_or_else(|| Error::Coded(409, "answered", "This was decided already, or it expired.".into()))?;
    if approve && asked["partial"] != false {
        return Err(Error::Coded(409, "see_it_in_roll", "This card doesn't show all of it. Open the request to see it, and answer there.".into()));
    }
    p.decide(approval, approve, &by).map(|_| ()).map_err(|(status, code, msg)| {
        let code = match code.as_str() {
            "fresh_factor_required" => "fresh_factor_required",
            "not_found" => "answered",
            _ => "refused",
        };
        Error::Coded(status, code, msg)
    })
}

/// The most characters of a name a platform card shows.
const MAX_CARD_NAME: usize = 64;
/// The most characters of what a call sends its card holds; a call that sends more has no yes there.
const MAX_CARD_ARGS: usize = 4096;

/// `s` at most `n` characters, cut with `…`.
fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n - 1).collect();
    out.push('…');
    out
}

impl Code {
    /// Whether bot `bot_id` is the personal bot of the person whose roll account is `account`,
    /// now: what the MCP gateway asks before a turn's grant uses that person's own sign-in
    /// (docs/mcp.md, "A person's own connections"). Read on every call, never cached; a bot that's
    /// gone, an org's bot, or another person's is no.
    pub fn personal_bot_of(&self, bot_id: &str, account: &str) -> bool {
        let Some(p) = self.platform.get() else { return false };
        let Ok(Some(bot)) = super::bot_by_id(self.db.sql(), bot_id) else { return false };
        bot.owner_user.as_deref().and_then(|u| p.account_of(u)).is_some_and(|a| a == account)
    }

    /// roll-access made an approval (`ask`) for a grant: a card in the chat of the bot's turn whose
    /// grant it is (`for = "platform"`), for its person, until the approval's own end. Anything
    /// else's approval is no bot's.
    pub fn platform_asked(&self, approval: &Value) {
        let (Some(id), Some(grant)) = (approval["id"].as_str(), approval["grant_id"].as_str()) else { return };
        let Some((turn, session, bot_id, distrusted)) = turn_of(self, grant) else { return };
        // Whether the turn holds outside text (§5.14): the flow guard asked, or its grant was
        // narrowed, or its untrusted mark is live (or can't be read just now). The card says so: the person weighs a yes to
        // words a stranger may have put in the bot's mouth.
        let outside = approval["flow"].is_string() || distrusted || self.platform.get().is_some_and(|p| p.marks(grant).map_or(true, |m| m.0.is_some()));
        let Ok(Some(t)) = super::turn::turn_by_id(self.db.sql(), &turn) else { return };
        let Ok(Some(bot)) = super::bot_by_id(self.db.sql(), &bot_id) else { return };
        let summary = approval["summary"].as_str().unwrap_or_default();
        // A change in another space than the turn's (§4.5): the placement card, done on its yes.
        let crossing = crossing_of(self, summary);
        let summary = crossing.as_ref().map_or(summary, |(_, rest)| rest.as_str());
        let mut body = vec![summary.to_string()];
        // The call as it's made: the summary has its route, which names no branch, topic or group in it.
        if let (Some(method), Some(path)) = (approval["method"].as_str(), approval["path"].as_str()) {
            body.push(format!("It calls: `{method} {path}`"));
        }
        // Why a guard asks, and what else its yes lets through (`roll_access::because`).
        let because = approval["because"].as_str();
        body.extend(because.map(str::to_string));
        // What it's bound to, as the approvals page shows it: the request's body with its secrets
        // redacted by roll-access, the bot's own words (data, in a fence no line closes).
        let args = approval.get("args").filter(|a| !a.is_null() && *a != &json!({}));
        let sent = args.map(|a| serde_json::to_string_pretty(a).unwrap_or_default()).unwrap_or_default();
        let size = sent.chars().count();
        // Whether the card shows less than the request does: roll-access says, and so does its size.
        let partial = approval["partial"] != false || size > MAX_CARD_ARGS;
        if args.is_some() {
            let text: String = sent.chars().take(MAX_CARD_ARGS).collect();
            let mut fence = "```".to_string();
            while text.contains(&fence) {
                fence.push('`');
            }
            body.push(format!("What it sends:\n\n{fence}json\n{text}\n{fence}"));
            if size > MAX_CARD_ARGS {
                body.push(format!("Cut here: the first {MAX_CARD_ARGS} of {size} characters."));
            }
        }
        let yes = match (approval["asked_because"]["kind"].as_str(), because) {
            (Some("access_request"), _) => "it may do this for as long as it says",
            (_, Some(_)) => "it runs, as you",
            _ => "it runs once, as you",
        };
        body.push(match partial {
            true => format!("Not all of it is shown here. Open it to see it, and answer there: {}/dashboard/access/approvals?id={id}", self.config.web_url.trim_end_matches('/')),
            false => format!("Approve: {yes}. Decline: nothing changes."),
        });
        let mut payload = json!({
            "title": format!("@{} asks to: {}", bot.handle, super::turn::first_line(summary, 150)),
            "body": body.join("\n\n"),
            "options": [{ "id": "approve", "label": "Approve", "primary": true }, { "id": "decline", "label": "Decline" }],
            "data": { "for": "platform", "approval": id, "tool": approval["tool"], "product": approval["product"], "action": approval["action"], "resource": approval["resource"], "outside": outside, "partial": partial,
                // The call itself, for its card: what it does in words, its route and path, and what it
                // sends as it leaves roll (null, with its size, when that's too long for a card).
                // `carries`: the headers that change what it does (`roll_access::carries`).
                "call": { "does": approval["does"], "method": approval["method"], "route": approval["route"], "path": approval["path"], "args": args.filter(|_| size <= MAX_CARD_ARGS), "size": size,
                    "covers": approval["covers"], "because": approval["because"], "carries": approval["carries"] } },
        });
        // What it makes or changes, by name (roll-access's `turns::named`: never a value): "Create
        // Redis cache in project Shop · production".
        let named = &approval["named"];
        let short = |v: &Value, n: usize| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| cut(s, n));
        payload["data"]["creates"] = json!(named["creates"].as_bool().unwrap_or(false));
        payload["data"]["name"] = json!(short(&named["name"], MAX_CARD_NAME));
        payload["data"]["project"] = json!(named["project"].as_str().map(|p| self.platform.get().and_then(|x| x.project_name(p)).unwrap_or_else(|| p.to_string())).map(|p| cut(&p, MAX_CARD_NAME)));
        payload["data"]["environment"] = json!(short(&named["environment"], MAX_CARD_NAME));
        if let Some((to, _)) = &crossing {
            let own = to.as_deref() == Some(t.principal.as_str());
            let name = to.as_deref().map_or_else(|| "roll".to_string(), |o| self.owner_name_of(o));
            let (label, there) = if own { ("In your own space".to_string(), "your own space".to_string()) } else { (format!("In {name}"), name.clone()) };
            payload["title"] = json!(format!("@{} wants to {} in {there}", bot.handle, super::turn::first_line(summary, 120)));
            body.insert(1, format!("This turn works in another space. Nothing goes into {there} unless you say so."));
            payload["body"] = json!(body.join("\n\n"));
            payload["options"] = json!([{ "id": format!("space:{name}"), "label": label, "primary": true }, { "id": "decline", "label": "Don't" }]);
            payload["data"]["place"] = json!({ "to": to });
            payload["data"]["into"] = json!(there);
        }
        // Nobody says yes to what they weren't shown: only the approvals page, which shows it, takes it.
        if partial && let Some(options) = payload["options"].as_array_mut() {
            options.retain(|o| o["id"] == "decline");
        }
        let deadline = approval["expires_at"].as_i64().map(|ms| ms / 1000);
        if let Err(e) = super::requests::approval(self, &session, &t.id, &t.principal, &payload, deadline, &format!("platform:{id}")) {
            tracing::warn!(error = %e, approval = id, "a platform ask's card");
        }
    }

    /// A person decided a platform card's approval elsewhere (the approvals page, chat, the CLI):
    /// the card follows at once, answered as they decided (by their roll code owner when they have
    /// one). A card answered here already is left as it is.
    pub fn platform_decided(&self, approval: &str, state: &str, by: Option<&str>) {
        let option = match state {
            "approved" | "used" => "approve",
            "denied" => "decline",
            _ => return,
        };
        let by = by.and_then(|u| self.platform.get()?.owner_of(u)).unwrap_or_else(|| super::OPERATOR.to_string());
        let key = format!("platform:{approval}");
        // Open, or answered yes here while roll-access waited for a second person's yes (which
        // carries its turn on when that yes comes, §5.12). A withdrawn card (its turn stopped) or
        // an expired one is no one's to decide any more: nothing follows (§5.14).
        let card = self.db.sql().query_row("SELECT id FROM bot_requests WHERE key = ? AND state IN ('open', 'answered')", [key.as_str()], |r| r.get::<_, String>(0)).optional().ok().flatten();
        let Some(card) = card.and_then(|id| super::requests::by_id(self, &id).ok().flatten()) else { return };
        let card = Some(card);
        let bot = card.as_ref().and_then(|r| r.turn.as_deref()).and_then(|t| super::turn::turn_by_id(self.db.sql(), t).ok().flatten()).and_then(|t| {
            self.db.sql().query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [t.session.as_str()], |r| r.get::<_, String>(0)).ok()
        });
        let bot = bot.and_then(|b| super::bot_by_id(self.db.sql(), &b).ok().flatten());
        let moved = self.in_write(|c, p| {
            let mut kept: Vec<_> = Vec::new();
            if let Some((id, session)) = c.query_row("SELECT id, session_id FROM bot_requests WHERE key = ? AND state = 'open'", [key.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? {
                c.execute(
                    "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
                    params![json!({ "option": option, "text": null }).to_string(), by, now(), id],
                )?;
                kept.extend(super::events::request(c, p, &session, "answered", &id)?);
            }
            // A turn that ended on the card carries on once it's approved, as a yes here does
            // (§5.12); a no says so on its routine.
            if let (Some(card), Some(bot)) = (&card, &bot) {
                kept.extend(super::parked::answered(c, self, p, bot, card)?);
            }
            Ok(kept)
        });
        if let Err(e) = moved {
            tracing::warn!(error = %e, approval, "a platform card decided elsewhere");
        }
        let session: Option<String> = self.db.sql().query_row("SELECT session_id FROM bot_requests WHERE key = ?", [key.as_str()], |r| r.get(0)).optional().ok().flatten();
        if let Some(s) = session {
            self.push_bot_session(&s);
        }
        if let Some(t) = card.as_ref().and_then(|r| r.turn.as_deref()) {
            self.push_routine_of(t);
            if let Some(b) = &bot {
                self.wake_automations(&b.owner_id);
            }
        }
    }

    /// The flow guard marked a grant (roll's platform MCP): a turn's roll code token is marked the
    /// same, and a turn that read outside text loses `reveal`.
    /// An error: it may not be so yet, and the answer that set the mark is held.
    pub fn platform_marked(&self, grant: &str, untrusted: bool, what: &str) -> crate::Result<()> {
        let Some((turn, ..)) = look_up_turn_of(self, grant)? else { return Ok(()) };
        let (u, p) = if untrusted { (Some(what), None) } else { (None, Some(what)) };
        crate::mcp_flow::mark_turn(self, &turn, u, p)?;
        if untrusted {
            self.db.sql().write(|c| super::outside::note(c, &turn, what))?;
            distrust(self, grant)
        } else {
            Ok(())
        }
    }

    /// A grant's request made a resource: a receipt on the turn whose grant it is, linking the
    /// project's canvas, with Undo (the person's own delete) where the product has a delete route
    /// for it.
    #[allow(clippy::too_many_arguments)]
    pub fn platform_created(self: &Arc<Self>, grant: &str, product: &str, kind: &str, id: &str, name_of: Option<&str>, project: Option<&str>, tool: Option<&str>, path: &str) {
        let Some((turn, session, bot_id, _)) = turn_of(self, grant) else { return };
        let Ok(Some(t)) = super::turn::turn_by_id(self.db.sql(), &turn) else { return };
        let Ok(Some(bot)) = super::bot_by_id(self.db.sql(), &bot_id) else { return };
        let name = project.map(|p| self.platform.get().and_then(|x| x.project_name(p)).unwrap_or_else(|| p.to_string()));
        let text = match &name {
            Some(n) => format!("Made {kind} {id} in {n}"),
            None => format!("Made {kind} {id}"),
        };
        // Its delete: the create's path with the new id, when the catalogue has that as a delete.
        let delete = format!("{}/{}", path.trim_end_matches('/'), id);
        let deletes = self.platform.get().is_some_and(|p| p.deletes(product, &delete));
        let undo = json!({ "product": product, "kind": kind, "id": id, "name": name_of, "project": project, "tool": tool, "delete": deletes.then_some(delete) });
        let link = project.map(|p| format!("/dashboard/projects/{p}?resource={kind}:{id}"));
        let target = format!("{product}:{id}");
        let written = self.db.sql().write(|c| -> code_sql::Result<()> {
            let root = super::exchanges::chain_of(c, &t.id)?.0;
            c.execute(
                "INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, undo, at, link) \
                 VALUES (?, ?, ?, ?, (SELECT COUNT(*) + 1 FROM bot_actions WHERE turn_id = ?), ?, ?, 'resource.created', ?, ?, ?, ?, ?)",
                params![new_id("bac"), bot.owner_id, bot.id, t.id, t.id, root, t.principal, target, text, undo.to_string(), now(), link],
            )?;
            super::audit(c, &bot.owner_id, Some(&bot.id), &bot.id, "resource.created", &json!({ "person": t.principal, "turn": t.id, "product": product, "id": id, "project": project }))
        });
        match written {
            Ok(()) => self.push_bot_session(&session),
            Err(e) => tracing::warn!(error = %e, turn, "a platform receipt"),
        }
    }
}

/// How long after it was made a resource's receipt offers Undo (24 hours).
pub const UNDO_FOR_S: i64 = 24 * 3600;

/// Whether a `resource.created` receipt (made at `at`, with `undo`) offers Undo now: within
/// [`UNDO_FOR_S`] of it, where the product has a delete route for it, and while nothing uses it
/// (no service links it, a project it made holds no resources). Products delete what's linked
/// without asking, so roll asks first.
pub(crate) fn undoable(code: &Code, at: i64, undo: &Value) -> bool {
    let Some(p) = code.platform.get() else { return false };
    if now() - at > UNDO_FOR_S || !undo["delete"].is_string() {
        return false;
    }
    let s = |k: &str| undo[k].as_str().unwrap_or_default();
    !p.in_use(s("product"), s("kind"), s("id"), undo["name"].as_str())
}

/// Undo of a `resource.created` receipt: the person who presses it deletes the resource, as
/// themselves, through the product's own delete route (their rights decide). 409 `not_undoable`
/// once [`undoable`] says no (too old, no delete route, or something uses it now).
pub(crate) async fn undo(code: &Arc<Code>, me: &str, at: i64, undo: &Value) -> Result<()> {
    if !undoable(code, at, undo) {
        return Err(Error::Coded(409, "not_undoable", "This can't be undone from here any more (it's in use, or older than a day): delete it on its project's canvas.".into()));
    }
    let Some(path) = undo["delete"].as_str() else { return Err(Error::Coded(409, "not_undoable", "Delete it on its project's canvas.".into())) };
    let Some(p) = code.platform.get() else { return Err(Error::Coded(409, "not_undoable", "roll's platform isn't on here.".into())) };
    let me = match crate::mcp_flow::admin_person() {
        Some(a) if me == super::OPERATOR => a,
        _ => me.to_string(),
    };
    let me = me.as_str();
    let person = if me == super::OPERATOR { None } else { Some(p.account_of(me).ok_or_else(|| Error::Forbidden("Your roll account can't do this.".into()))?) };
    let (status, body) = match person {
        Some(u) => code.as_person(&u, axum::http::Method::DELETE, path, None).await,
        None => return Err(Error::Coded(409, "not_undoable", "Delete it on its project's canvas.".into())),
    };
    if status.is_success() || status == axum::http::StatusCode::NOT_FOUND {
        return Ok(());
    }
    let msg = body["error"].as_str().unwrap_or("the product refused").to_string();
    Err(Error::Coded(status.as_u16(), if status == axum::http::StatusCode::CONFLICT { "in_use" } else { "refused" }, msg))
}

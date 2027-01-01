//! A bot's turn's grant (docs/code/bots.md §5.14): roll's platform for one turn of a roll code bot.
//! roll code mints it as the turn starts and retires it as the turn ends; the gate decides it as
//! any person's token, within their session now (`Grant::user`), so it never reaches past them.
//!
//! It's a workload grant: out of the token list, the checkup and the tokens' caps, it makes no
//! token and asks for no access of its own (the bot's settings and its person's rights decide what
//! it reaches). Its name says whose turn it is (`bot @rev · btn_…`), and `created_by` names the bot
//! (`bot:<bot id>`).
//!
//! What roll code needs to hear of it comes through [`GrantEvents`], for every grant: an `ask`
//! (an approval card in the bot's chat), a create (a receipt on the turn) and a flow guard mark (the
//! turn's roll code token marked the same). roll code ignores what isn't a turn's.

use crate::store::{self, NewGrant};
use roll_auth::scope::Action;
use crate::{Access, Error, Result};
use code_sql::{OptionalExtension, params};
use std::sync::Arc;

/// What [`Access::mint_turn`] makes a turn's grant's `created_by` start with.
pub const CREATED_BY: &str = "bot:";

/// Whether a grant is a bot's turn's (its `created_by`).
pub fn is_turn(created_by: &str) -> bool {
    created_by.starts_with(CREATED_BY)
}

/// The routes a bot's turn's grant reaches before roll code lowered its turn (docs/code/bots.md,
/// "Its own sandbox"): only routes whose answer is roll's own words, never a customer's data or
/// anyone's text. Every other route waits for the lowering ([`Access::before_outside`]). Only roll's
/// MCP server's own route: it lets the handshake and the tools' list through and holds every other
/// method itself (`Access::before_serving`), and what its tools call comes back through this gate.
/// Nothing a turn makes on roll's platform: it answers with names the turn may have read.
pub const SERVES_ROLLS_OWN: &[(&str, &str)] = &[("POST", "/v1/mcp")];

/// Whether `method route` is one of [`SERVES_ROLLS_OWN`].
pub fn serves_rolls_own(method: &str, route: &str) -> bool {
    SERVES_ROLLS_OWN.iter().any(|(m, r)| *m == method && *r == route)
}

/// What the flow guard holds of a turn's grant while it holds outside text, besides the policy's
/// `flow_guard_acts`: every change, so words a turn just read never make, change, ship or remove
/// anything without its person (an outsider's issue repointing staging's image and deploying it).
/// Reading goes on.
pub const FLOW_ACTS: crate::Actions = crate::Actions::of(&[Action::Write, Action::Deploy, Action::Admin, Action::Delete]);

/// What a bot's approval card names (docs/code/bots.md §5.14), from what the gate already resolved:
/// whether the route makes something (its catalogue row's target), the new thing's name (the body's
/// `name`), the project it goes in and the environment. Never a credential: no field the route's
/// row hides or that names a secret, and no name that holds one of roll's secrets.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Named {
    pub creates: bool,
    pub name: Option<String>,
    pub project: Option<String>,
    pub environment: Option<String>,
}

pub fn named(a: &store::Approval) -> Named {
    let environment = a.environment.clone();
    let Some(row) = crate::catalog::find(&a.method, &a.route, &a.path).map(|f| f.row) else { return Named { environment, ..Default::default() } };
    if !matches!(row.target, crate::catalog::Tgt::Create { .. }) {
        return Named { environment, ..Default::default() };
    }
    let project = a.resource.as_deref().and_then(|r| r.strip_prefix(crate::evaluate::NEW_IN)).map(str::to_string);
    let hidden = row.redacts_body.contains(&"name") || crate::redact::secret_name("name", row.product);
    let name = a.args.get("name").and_then(serde_json::Value::as_str).filter(|_| !hidden)
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.starts_with("[redacted") && crate::find_secrets(n).is_empty())
        .map(|n| n.chars().take(MAX_NAME).collect());
    Named { creates: true, name, project, environment }
}

/// The most characters of a name [`named`] keeps (the card cuts it further).
const MAX_NAME: usize = 200;

/// Routes a turn's grant asks its person about whatever its rules allow: making an org is a new
/// owner and new billing, a person's own act.
pub const ASKS: &[(&str, &str)] = &[("POST", "/v1/orgs"), ("POST", "/v1/orgs/{org}/affiliated")];

/// A resource a grant's request made (a create route answered it).
#[derive(Clone, Debug)]
pub struct Made {
    pub product: String,
    /// The catalogue's kind for it (`redis`, `project`, `service`, …).
    pub kind: String,
    pub id: String,
    /// Its name, when the answer says one (a link may name it so).
    pub name: Option<String>,
    /// The workspace project it was made in (the gate's decision), if any.
    pub project: Option<String>,
    /// The MCP tool that made it, when a tool did.
    pub tool: Option<String>,
    pub method: String,
    /// The request's path (the create's own: `/v1/redis/databases`).
    pub path: String,
}

/// What happened to a grant that roll code follows for a bot's turn. Called off the request's
/// path (spawned), never inside a write; each says nothing back.
pub trait GrantEvents: Send + Sync + 'static {
    /// An `ask` made an approval (pending), for the grant it names.
    fn asked(&self, approval: &store::Approval);
    /// A create route made a resource for the grant.
    fn created(&self, grant: &str, made: &Made);
    /// The flow guard marked the grant: `untrusted` (outside text) or private data, by `what`.
    fn marked(&self, grant: &str, untrusted: bool, what: &str);
    /// [`GrantEvents::marked`], and whether what heard of it is marked too. `false`: the answer that set the mark is held.
    fn keeps_mark(&self, grant: &str, untrusted: bool, what: &str) -> bool {
        self.marked(grant, untrusted, what);
        true
    }
    /// A person decided an approval, wherever they did (the approvals page, chat, the CLI): a card
    /// of it follows at once.
    fn decided(&self, approval: &store::Approval);
    /// An answer bringing outside text is about to reach the grant's holder: whether it may now
    /// (roll code holds it until a bot's turn's threads ask before a command, docs/code/bots.md
    /// "Its own sandbox"). `false` withholds it. The one hook awaited on the request's path.
    fn before_outside(&self, grant: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        let _ = grant;
        Box::pin(async { true })
    }

    /// Whether roll's barrier for bots' turns runs (roll code's full access is on, or some turn may
    /// still run in it): nothing below holds, cuts or looks anything up for a turn's grant
    /// otherwise, and every path is as it always was. Roll code gone (shutting down): yes.
    fn lowering(&self) -> bool {
        false
    }

    /// Whether outside text would wait for the grant's holder now (a bot's turn that may run
    /// threads in `full_access` and wasn't lowered yet), without lowering it: roll's MCP server
    /// cuts the answers of `catalog::TURN_CUT`'s tools then. Unknown is yes.
    fn waits(&self, grant: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        let _ = grant;
        Box::pin(async { true })
    }
}

impl Access {
    /// Where roll code hears what happens to grants ([`GrantEvents`]). Once.
    pub fn set_grant_events(&self, events: Arc<dyn GrantEvents>) {
        let _ = self.grant_events.set(events);
    }

    pub(crate) fn told_asked(&self, a: &store::Approval) {
        if let Some(e) = self.grant_events.get() {
            e.asked(a);
        }
    }

    pub(crate) fn told_created(&self, grant: &str, made: &Made) {
        if let Some(e) = self.grant_events.get() {
            e.created(grant, made);
        }
    }

    pub(crate) fn told_decided(&self, a: &store::Approval) {
        if let Some(e) = self.grant_events.get() {
            e.decided(a);
        }
    }

    /// Whether an answer bringing outside text may reach `grant`'s holder now
    /// ([`GrantEvents::before_outside`]). With roll's barrier off ([`Access::turn_lowering`]): yes,
    /// as it always was. Nobody listening (a node without roll code, which rolld gives no listener):
    /// no, nothing there can lower a turn.
    pub async fn before_outside(&self, grant: &str) -> bool {
        if !self.turn_lowering() {
            return true;
        }
        match self.grant_events.get() {
            Some(e) => tokio::time::timeout(roll_auth::lockdown::HELD_WAIT, e.before_outside(grant)).await.unwrap_or(false),
            None => false,
        }
    }

    /// Whether roll's barrier for bots' turns runs ([`GrantEvents::lowering`]). Nobody listening (a
    /// node without roll code) is yes, and every turn's grant there is held: nothing can lower it.
    pub fn turn_lowering(&self) -> bool {
        self.grant_events.get().is_none_or(|e| e.lowering())
    }

    /// Whether a grant's answers of `catalog::TURN_CUT`'s tools are cut now
    /// ([`GrantEvents::waits`]): a bot's turn's grant whose turn would wait for its lowering. Not
    /// a turn's: no. Anything unknown, nobody listening or no word in time: yes.
    pub async fn turn_waits(self: &Arc<Self>, grant: &str) -> bool {
        if !self.turn_lowering() {
            return false;
        }
        let (a, id) = (self.clone(), grant.to_string());
        let decided = async {
            match tokio::task::spawn_blocking(move || a.store.get(&id).map(|g| is_turn(&g.created_by))).await {
                Ok(Ok(false)) => false,
                Ok(Ok(true)) => match self.grant_events.get() {
                    Some(e) => e.waits(grant).await,
                    None => true,
                },
                _ => true,
            }
        };
        tokio::time::timeout(roll_auth::lockdown::HELD_WAIT, decided).await.unwrap_or(true)
    }

    /// [`Access::before_outside`] for a grant known by id only (roll's MCP server): a turn's grant
    /// waits for its lowering, any other goes on. A lookup that fails holds.
    /// The lookup and the lowering share one bound ([`roll_auth::lockdown::HELD_WAIT`]).
    pub async fn before_serving(self: &Arc<Self>, grant: &str) -> bool {
        if !self.turn_lowering() {
            return true;
        }
        let (a, id) = (self.clone(), grant.to_string());
        let decided = async {
            match tokio::task::spawn_blocking(move || a.store.get(&id).map(|g| is_turn(&g.created_by))).await {
                Ok(Ok(false)) => true,
                Ok(Ok(true)) => match self.grant_events.get() {
                    Some(e) => e.before_outside(grant).await,
                    None => false,
                },
                _ => false,
            }
        };
        tokio::time::timeout(roll_auth::lockdown::HELD_WAIT, decided).await.unwrap_or(false)
    }

    pub(crate) fn told_marked(&self, grant: &str, untrusted: bool, what: &str) -> bool {
        self.grant_events.get().is_none_or(|e| e.keeps_mark(grant, untrusted, what))
    }

    /// A bot's turn's grant: `new`'s rules until `until` (unix ms), its person's own (`user`, a
    /// `usr_…`; `None`: the operator's turn), made for `bot` (its id), in the turn's space
    /// (`space`: the workspace namespace its things go in, a person's `usr_…` or an org's `org_…`;
    /// empty while the turn has no place yet; `None`: no limit), within the grant that asked the
    /// turn (`within`: a person's token or connection; the gate weighs it, as it is then, against
    /// every request: [`Store::asked_within`]; `None`: asked in person or by the operator). The
    /// person must be able to sign in now, and the grant that asked must still work. Its secret is
    /// returned this once.
    pub async fn mint_turn(self: &Arc<Self>, new: NewGrant, until: i64, user: Option<&str>, bot: &str, space: Option<&str>, within: Option<&str>) -> Result<(store::Grant, String)> {
        // Roll's token policy and products' caps hold for it as for any grant.
        self.meets_policy(&new.rules, Some(until), None)?;
        if let Some(w) = within {
            let (a, w) = (self.clone(), w.to_string());
            let asked = tokio::task::spawn_blocking(move || a.store.get(&w)).await.map_err(|e| Error::Internal(e.to_string()))?;
            if !asked.is_ok_and(|g| g.live(code_sql::now_ms())) {
                return Err(Error::Forbidden("the token that asked this turn has ended".into()));
            }
        }
        if let Some(u) = user {
            let people = self.people.get().cloned().ok_or_else(|| Error::Forbidden("no accounts here".into()))?;
            if people.person(u).await.map_err(Error::Internal)?.is_none() {
                return Err(Error::Forbidden("the turn's person can't sign in".into()));
            }
        }
        let (a, by, user, space, within) = (self.clone(), format!("{CREATED_BY}{bot}"), user.map(str::to_string), space.map(str::to_string), within.map(str::to_string));
        tokio::task::spawn_blocking(move || a.store.create_turn(&new, until, &by, user.as_deref(), space.as_deref(), within.as_deref())).await.map_err(|e| Error::Internal(e.to_string()))?
    }

    /// The other space a turn's grant's change lands in, when it does (its namespace; `""` for the
    /// operator's): a resource none of whose projects is the turn's space's, a create in another
    /// space's project, or a new project (`own_create`: the person's own) from a turn in an org's
    /// space. `None`: its space, or a grant with no space, or nothing a project says (an unplaced
    /// resource, a project roll can't find: the rules and the product decide). A new project in an
    /// org the request names (`org`) is in that org's space. Blocking.
    pub(crate) fn turn_crossing(&self, grant: &str, target: &roll_auth::scope::Target, user: Option<&str>, own_create: bool, org: Option<&str>) -> Result<Option<String>> {
        use roll_auth::scope::Target;
        let Some(space) = self.store.turn_space(grant)? else { return Ok(None) };
        // A new project in an org (`org` as the request names it): that org's space, which is a
        // crossing from any other, its person's own included. One that names no org roll knows is
        // the workspace's to refuse.
        if own_create && let Some(name) = org {
            let ws = self.workspace.get().ok_or_else(|| Error::Internal("no workspace to find the org in".into()))?;
            let Some(id) = ws.org_id(name).map_err(|e| Error::Internal(e.to_string()))? else { return Ok(None) };
            return Ok((id != space).then_some(id));
        }
        let projects: Vec<String> = match target {
            // Where it is (or something else about it) couldn't be read: held, never "no crossing".
            Target::One(r) if r.unread => return Err(Error::Internal(format!("couldn't read what the request is about ({})", r.product))),
            Target::Create { project: Some(p), .. } => vec![p.clone()],
            Target::One(r) => r.project.iter().chain(&r.also_in).cloned().collect(),
            _ => Vec::new(),
        };
        if projects.is_empty() {
            return Ok(match user.filter(|_| own_create) {
                Some(u) if u != space => Some(u.to_string()),
                _ => None,
            });
        }
        let ws = self.workspace.get().ok_or_else(|| Error::Internal("no workspace to find the project in".into()))?;
        // A project roll can't find is the product's to refuse; any other failure to look is an
        // error (the request is held), never "no crossing".
        let mut owners = Vec::new();
        for p in &projects {
            match ws.get(roll_workspace::Scope::All, p) {
                Ok(p) => owners.push(p.owner),
                Err(roll_workspace::Error::NotFound(_)) => {}
                Err(e) => return Err(Error::Internal(e.to_string())),
            }
        }
        if owners.is_empty() || owners.contains(&space) {
            return Ok(None);
        }
        Ok(owners.into_iter().next())
    }
}

/// What a crossing's approval summary starts with: `other space (<namespace>): …` (roll code
/// shows its card as the placement card).
pub const CROSSING: &str = "other space";

impl store::Store {
    /// [`Access::mint_turn`]'s write: a workload grant with the turn's own end.
    pub fn create_turn(&self, new: &NewGrant, until: i64, created_by: &str, user: Option<&str>, space: Option<&str>, within: Option<&str>) -> Result<(store::Grant, String)> {
        store::check_name(&new.name)?;
        store::check_rules(&new.rules)?;
        let now = code_sql::now_ms();
        if until <= now {
            return Err(Error::BadRequest("a turn's grant ends after it starts".into()));
        }
        let id = crate::new_id("tok");
        let token = crate::new_secret(store::TOKEN_PREFIX);
        let rules = serde_json::to_string(&new.rules).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO grants (id, name, kind, rules, expires_at, ip_allow, created_by, created_at, client_id, rate_per_minute, user_id, ask_otherwise, space, asked_within) VALUES (?, ?, 'workload', ?, ?, '[]', ?, ?, NULL, NULL, ?, 0, ?, ?)",
                params![id, new.name.trim(), rules, until, created_by, now, user, space, within],
            )?;
            store::name_rules(c, &id)?;
            // roll's MCP server's only (RFC 8707's audience): its secret on the API directly is a 401,
            // so every call goes through the server's guards (the flow guard among them).
            c.execute(
                "INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience) VALUES (?, ?, 'token', ?, ?, ?)",
                params![crate::hash(&token), id, until, now, store::AUDIENCE_MCP],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((self.get(&id)?, token))
    }

    /// A turn's grant's space ([`Access::mint_turn`]): `None` for any other grant, or one with no
    /// limit.
    /// The grant a turn's grant `id` was asked within, as it is now (revoked or expired too: the
    /// gate refuses then). `None`: not a turn's grant, or asked in person or by the operator.
    pub fn asked_within(&self, id: &str) -> Result<Option<store::Grant>> {
        let within: Option<String> = self.db.read(|c| c.query_row("SELECT asked_within FROM grants WHERE id = ? AND created_by LIKE 'bot:%'", [id], |r| r.get::<_, Option<String>>(0)).optional())?.flatten();
        match within {
            None => Ok(None),
            Some(w) => match self.get(&w) {
                Ok(g) => Ok(Some(g)),
                // Gone altogether: as ended.
                Err(Error::NotFound(_)) => Ok(Some(store::Grant { id: w, revoked_at: Some(0), ..Default::default() })),
                Err(e) => Err(e),
            },
        }
    }

    pub fn turn_space(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT space FROM grants WHERE id = ? AND created_by LIKE 'bot:%'", [id], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    /// A turn's grant as its turn ends: its secret goes at once (the token answers 401 from its
    /// next use). While a person's approval of it waits (a card in the bot's chat), the grant
    /// itself stays, unusable, until the last one ends, so the person can still answer it and a
    /// later turn can take it over ([`Store::rebind_turn`]); with none, it's revoked. Only a turn's
    /// grant (`created_by` [`CREATED_BY`]). Whether it found one.
    pub fn retire_turn(&self, id: &str) -> Result<bool> {
        let now = code_sql::now_ms();
        let done = self.db.write(|c| {
            let by: Option<String> = c.query_row("SELECT created_by FROM grants WHERE id = ? AND revoked_at IS NULL", [id], |r| r.get(0)).optional()?;
            if !by.is_some_and(|b| b.starts_with(CREATED_BY)) {
                return Ok::<_, Error>(false);
            }
            c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id])?;
            let waiting: Option<i64> = c.query_row("SELECT MAX(expires_at) FROM approvals WHERE grant_id = ? AND state IN ('pending', 'approved') AND expires_at > ?", params![id, now], |r| r.get(0))?;
            match waiting {
                Some(until) => c.execute("UPDATE grants SET expires_at = ? WHERE id = ?", params![until, id])?,
                None => c.execute("UPDATE grants SET revoked_at = ?, revoked_why = 'its turn ended' WHERE id = ?", params![now, id])?,
            };
            Ok(true)
        })?;
        if done {
            self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        }
        Ok(done)
    }

    /// A turn's grant's rules narrowed (a turn that read outside text loses `reveal`): only ever
    /// within what it had, and only a turn's grant. Its next request is decided by them.
    pub fn narrow_turn(&self, id: &str, rules: &roll_auth::scope::Scope) -> Result<()> {
        store::check_rules(rules)?;
        let g = self.get(id)?;
        if !g.created_by.starts_with(CREATED_BY) {
            return Err(Error::BadRequest("only a turn's grant narrows here".into()));
        }
        if !g.rules.covers(rules) {
            return Err(Error::Forbidden("a turn's grant only narrows".into()));
        }
        let json = serde_json::to_string(rules).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| store::set_rules(c, id, &json))?;
        Ok(())
    }

    /// A later turn of the same conversation takes over what a person still has to answer, or has
    /// just answered, of earlier turns' grants (`from`, retired): those approvals become `to`'s, so
    /// the bot's call sent again with the approval runs once, for its new grant. The earlier grants
    /// are then revoked. Only turns' grants, and only the same person's: another person's
    /// approvals are never `to`'s, whatever roll code asks. How many it took over.
    pub fn rebind_turn(&self, from: &[String], to: &str) -> Result<usize> {
        if from.is_empty() {
            return Ok(0);
        }
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let who = |id: &str| c.query_row("SELECT created_by, user_id FROM grants WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).optional();
            let Some((by, user)) = who(to)?.filter(|(b, _)| is_turn(b)) else {
                return Err(Error::BadRequest("only a turn's grant takes over a turn's approvals".into()));
            };
            let _ = by;
            let mut n = 0;
            for id in from.iter().filter(|f| f.as_str() != to) {
                // Another person's turn's grant: never.
                if !who(id)?.is_some_and(|(b, u)| is_turn(&b) && u == user) {
                    continue;
                }
                n += c.execute("UPDATE approvals SET grant_id = ? WHERE grant_id = ? AND state IN ('pending', 'approved') AND expires_at > ?", params![to, id, now])?;
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id.as_str()])?;
                c.execute("UPDATE grants SET revoked_at = ?, revoked_why = 'a later turn took it over' WHERE id = ? AND revoked_at IS NULL", params![now, id])?;
            }
            Ok(n)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turns_grant_is_out_of_reach_once_retired() {
        let dir = tempfile::tempdir().unwrap();
        let s = store::Store::new(code_sql::Db::open_sqlite(&dir.path().join("a.db"), code_sql::SqliteOptions { readers: 1, cache_kib: 2048 }).unwrap()).unwrap();
        let rules: roll_auth::scope::Scope = serde_json::from_value(serde_json::json!([{ "product": "redis", "resources": "*", "actions": { "write": "allow" } }])).unwrap();
        let new = NewGrant { name: "bot @rev · btn_1".into(), rules, ..Default::default() };
        let (g, secret) = s.create_turn(&new, code_sql::now_ms() + 60_000, "bot:bot_1", Some("usr_ana"), None, None).unwrap();
        assert_eq!(g.kind, "workload");
        assert!(s.by_secret(&secret).unwrap().is_some());
        assert!(s.retire_turn(&g.id).unwrap());
        assert!(s.by_secret(&secret).unwrap().is_none(), "dead at once");
        assert!(s.get(&g.id).unwrap().revoked_at.is_some(), "nothing waits on it: revoked");
        // Not a turn's: left alone.
        let (other, _) = s.create(&new, roll_auth::GrantKind::Token, "operator", None, None).unwrap();
        assert!(!s.retire_turn(&other.id).unwrap());
    }
    #[test]
    fn a_create_card_names_the_thing_never_a_credential() {
        let a = store::Approval {
            method: "POST".into(),
            route: "/v1/redis/databases".into(),
            path: "/v1/redis/databases".into(),
            resource: Some("new in prj_shop".into()),
            environment: Some("production".into()),
            args: serde_json::json!({ "name": "cache", "password": "[redacted]", "url": "redis://:hunter2@h" }),
            ..Default::default()
        };
        let n = named(&crate::outward(a.clone()));
        assert_eq!(n, Named { creates: true, name: Some("cache".into()), project: Some("prj_shop".into()), environment: Some("production".into()) });
        assert!(!serde_json::to_string(&n).unwrap().contains("hunter2"));
        // A name that is one of roll's secrets is no name.
        let leaked = store::Approval { args: serde_json::json!({ "name": format!("db {}", crate::new_secret("rlt_")) }), ..a.clone() };
        assert_eq!(named(&leaked).name, None);
        // A change to something that exists names no new thing.
        let write = store::Approval { method: "POST".into(), route: "/v1/redis/databases/{id}/command".into(), path: "/v1/redis/databases/rds_1/command".into(), resource: Some("rds_1".into()), args: serde_json::json!({ "name": "x", "command": "SET a b" }), ..a };
        assert_eq!(named(&write), Named { environment: Some("production".into()), ..Default::default() });
    }
}

//! roll's platform for roll code bots' turns (docs/code/bots.md §5.14): roll code mints, narrows
//! and retires each turn's grant through roll-access ([`BotPlatform`]), and hears from roll-access
//! what happens to grants ([`BotGrantEvents`]): an `ask` (a card in the bot's chat), a create (a
//! receipt on its turn) and a flow guard mark (the turn's roll code token marked the same).

use roll_access::Access;
use roll_workspace::{Scope, Workspace};
use serde_json::Value;
use std::sync::{Arc, Weak};

pub struct BotPlatform {
    pub access: Arc<Access>,
    pub accounts: Arc<roll_accounts::Accounts>,
    pub workspace: Arc<Workspace>,
    /// The products this node runs, as rules name them.
    pub products: Vec<String>,
    /// roll apps, when it runs here: whose services link what a turn made.
    pub apps: Option<Arc<apps_control::Apps>>,
}

#[async_trait::async_trait]
impl code_control::Platform for BotPlatform {
    fn products(&self) -> Vec<String> {
        let mut p: Vec<String> = self.products.iter().cloned().chain(["workspace".to_string()]).collect();
        p.sort();
        p.dedup();
        p
    }

    fn account_of(&self, owner_id: &str) -> Option<String> {
        self.accounts.user_of_code_owner(owner_id).ok().flatten()
    }

    fn owner_of(&self, account: &str) -> Option<String> {
        self.accounts.code_owner_id(account).ok().flatten()
    }

    async fn mint(&self, g: code_control::TurnGrant<'_>) -> Result<(String, String), String> {
        let code_control::TurnGrant { name, rules, until, user, bot, space, within, .. } = g;
        let rules: roll_auth::scope::Scope = serde_json::from_value(rules.clone()).map_err(|e| e.to_string())?;
        let new = roll_access::store::NewGrant { name: name.chars().take(80).collect(), rules, ..Default::default() };
        let (g, secret) = self.access.mint_turn(new, until, user, bot, space, within).await.map_err(|e| e.to_string())?;
        // A turn's asks are parked (docs/permissions.md, "Parked asks"; bots.md §5.14 "Parked
        // steps"), attended or not: the bot goes on without them, they wait a day for its person,
        // and a yes runs within the hour its carry-on needs.
        if let Err(e) = self.access.store.set_parks(&g.id) {
            let _ = self.retire(&g.id);
            return Err(e.to_string());
        }
        Ok((g.id, secret))
    }

    fn retire(&self, grant: &str) -> Result<(), String> {
        self.access.store.retire_turn(grant).map(|_| ()).map_err(|e| e.to_string())
    }

    fn deletes(&self, product: &str, path: &str) -> bool {
        roll_access::catalog::by_path("DELETE", path).is_some_and(|f| f.row.product == product && f.row.action("DELETE", f.params.as_deref().unwrap_or_default(), None) == roll_auth::scope::Action::Delete)
    }

    fn in_use(&self, product: &str, _kind: &str, id: &str, name: Option<&str>) -> bool {
        // A project it made: in use once anything is on its canvas (unknown: in use).
        if product == "workspace" {
            return self.workspace.get(Scope::All, id).map_or(true, |p| !p.resources.is_empty());
        }
        // Anything else: in use while a service links it (by its id or its name).
        let link = match product {
            "postgres" => "postgres",
            "redis" => "redis",
            "storage" => "bucket",
            "streams" => "stream",
            "queues" => "queue",
            "nosql" => "nosql",
            "sqlite" => "sqlite",
            "mysql" => "mysql",
            "search" => "search",
            "tasks" => "tasks",
            "apps" => "service",
            // A product roll can't tell about: in use (no Undo).
            _ => return true,
        };
        let Some(apps) = &self.apps else { return false };
        let Ok(kind) = apps_control::model::LinkKind::parse(link) else { return true };
        let refs: Vec<&str> = std::iter::once(id).chain(name).collect();
        // A count it couldn't read: in use.
        apps.store.links_to(kind, &refs).map_or(true, |n| n > 0)
    }

    fn rebind(&self, from: &[String], to: &str) -> Result<usize, String> {
        self.access.store.rebind_turn(from, to).map_err(|e| e.to_string())
    }

    fn set_rules(&self, grant: &str, rules: &Value) -> Result<(), String> {
        let rules: roll_auth::scope::Scope = serde_json::from_value(rules.clone()).map_err(|e| e.to_string())?;
        self.access.store.narrow_turn(grant, &rules).map_err(|e| e.to_string())
    }

    fn mark(&self, grant: &str, untrusted: Option<&str>, private: Option<&str>) {
        // The store's own write: roll-access's `Access::mark` would tell roll code back.
        if let Some(w) = untrusted
            && let Err(e) = self.access.store.mark(grant, roll_access::flow::Mark::Untrusted, w)
        {
            tracing::warn!(error = %e, grant, "marking a bot turn's grant");
        }
        if let Some(w) = private
            && let Err(e) = self.access.store.mark(grant, roll_access::flow::Mark::Private(roll_access::flow::ROLL), w)
        {
            tracing::warn!(error = %e, grant, "marking a bot turn's grant");
        }
    }

    fn marks(&self, grant: &str) -> Result<(code_control::Marked, code_control::Marked), String> {
        let now = code_sql::now_ms();
        let live = |m: code_control::Marked| m.filter(|(at, _)| now - at < roll_access::flow::WINDOW_MS);
        match self.access.store.get(grant) {
            Ok(g) => Ok((live(g.taint.untrusted), live(g.taint.private))),
            Err(roll_access::Error::NotFound(_)) => Ok((None, None)),
            Err(e) => Err(e.to_string()),
        }
    }

    fn decide(&self, id: &str, approve: bool, by: &str) -> Result<Value, (u16, String, String)> {
        match self.access.decide(id, approve, by, None, None) {
            Ok(a) => {
                self.access.changed(&a);
                Ok(serde_json::to_value(&a).unwrap_or(Value::Null))
            }
            Err(e) => {
                let msg = e.to_string();
                let (status, code) = match &e {
                    roll_access::Error::Code(s, c, _) => (*s, c.to_string()),
                    roll_access::Error::NotFound(_) => (404, "not_found".into()),
                    roll_access::Error::Conflict(_) => (409, "answered".into()),
                    roll_access::Error::Forbidden(_) => (403, "forbidden".into()),
                    _ => (500, "internal".into()),
                };
                Err((status, code, msg))
            }
        }
    }

    fn approval(&self, id: &str) -> Option<Value> {
        self.access.store.approval(id).ok().as_ref().and_then(for_card)
    }

    fn pending(&self, grant: &str) -> Vec<Value> {
        let grants = [grant.to_string()];
        self.access.store.approvals(Some("pending"), Some(&grants), 50).unwrap_or_default().iter().filter_map(for_card).collect()
    }

    fn set_standing(&self, grant: &str, standing: &Value) -> Result<(), String> {
        let list: Vec<roll_access::flow::Standing> = serde_json::from_value(standing.clone()).map_err(|e| e.to_string())?;
        self.access.store.set_standing(grant, &list).map_err(|e| e.to_string())
    }

    fn home_project(&self, repo: Option<(&str, &str)>, person: Option<&str>) -> Option<String> {
        let (id, name) = repo?;
        let mut found: Vec<String> = Vec::new();
        for r in [name, id] {
            found.extend(self.workspace.projects_of("repo", r).unwrap_or_default());
        }
        found.into_iter().find(|p| match person {
            Some(u) => self.workspace.get(Scope::Member(u), p).is_ok(),
            None => true,
        })
    }

    fn project_name(&self, id: &str) -> Option<String> {
        self.workspace.get(Scope::All, id).ok().map(|p| p.name)
    }

    fn project_owner(&self, id: &str) -> Option<String> {
        self.workspace.get(Scope::All, id).ok().map(|p| p.owner)
    }

    fn connections(&self, account: &str) -> Vec<(String, String)> {
        match self.access.connected_for_bots(account) {
            Ok(ups) => ups.into_iter().map(|u| (u.id, u.name)).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "reading a person's own connections for their bot's turn");
                Vec::new()
            }
        }
    }

    fn known_service(&self, name: &str) -> bool {
        roll_mcp::gateway::personal::KNOWN.iter().any(|(id, ..)| *id == name)
    }
    fn connected(&self, account: &str, name: &str) -> bool {
        self.access.connected_for_bots(account).is_ok_and(|ups| ups.iter().any(|u| u.name == name))
    }

    fn namespace_of(&self, owner_id: &str) -> Option<String> {
        if let Some(user) = self.accounts.user_of_code_owner(owner_id).ok().flatten() {
            return Some(user);
        }
        self.workspace.orgs(Scope::All).ok()?.into_iter().find(|o| o.code_owner.as_deref() == Some(owner_id)).map(|o| o.id)
    }

    fn owner_of_namespace(&self, namespace: &str) -> Option<String> {
        match namespace.starts_with("org_") {
            true => self.workspace.org(Scope::All, namespace).ok()?.code_owner,
            false => self.accounts.code_owner_id(namespace).ok().flatten(),
        }
    }
}

/// roll code's bots, for the MCP gateway: whether a turn's bot is its person's own, asked on every
/// call that would use their sign-in.
pub struct GatewayBots(pub Weak<code_control::Code>);

impl roll_mcp::gateway::TurnBots for GatewayBots {
    fn personal_bot_of(&self, bot: &str, user: &str) -> bool {
        self.0.upgrade().is_some_and(|c| c.personal_bot_of(bot, user))
    }
}

/// An approval as roll code makes a bot's card of it and decides from it: as it leaves roll (a body
/// field that can hold a value only as its length), whether that shows less than the request does,
/// and what the card says of it: what the call does, the thing it makes, its project and environment
/// (never a value), what else one yes covers, and why a guard asks.
pub(crate) fn for_card(approval: &roll_access::store::Approval) -> Option<Value> {
    let outward = roll_access::outward(approval.clone());
    let named = roll_access::turns::named(&outward);
    let partial = roll_access::partial(&outward);
    let (does, covers, because) = (does(&outward), covers(&outward), roll_access::because(&outward));
    let mut v = serde_json::to_value(outward).ok()?;
    v["partial"] = partial.into();
    v["because"] = serde_json::json!(because);
    v["named"] = serde_json::to_value(named).unwrap_or_default();
    v["does"] = does.into();
    v["covers"] = covers.into();
    Some(v)
}

/// What the call does, in its tool's own words ("Run a Redis command"): only when the tool calls the
/// very route the approval is for.
fn does(a: &roll_access::store::Approval) -> Option<&'static str> {
    let tool = roll_mcp::tools::by_name(a.tool.as_deref()?)?;
    // The two name a path's parts differently (`{database}`, `{id}`).
    let shape = |p: &str| p.split('/').map(|s| if s.starts_with('{') { "{}".to_string() } else { s.to_string() }).collect::<Vec<_>>();
    (tool.method == a.method && shape(tool.path) == shape(&a.route)).then_some(tool.title)
}

/// The whole of what one yes covers, where that's more than the one thing the card names: other
/// actions or resources with it, one folder, index or key, or a rule asked for a while.
fn covers(a: &roll_access::store::Approval) -> Option<String> {
    let more = a.others().next().is_some() || a.scope_path.is_some() || a.scope_index.is_some() || a.scope_key.is_some() || a.asked_because.as_ref().is_some_and(|b| b.kind == roll_access::decided::AskKind::AccessRequest);
    // Without the call its line ends with: "(DELETE /v1/…, tool …)".
    more.then(|| a.summary.rsplit_once(" (").filter(|(_, call)| call.starts_with(&a.method)).map_or(a.summary.as_str(), |(said, _)| said).to_string())
}

/// roll-access's grant events, told to roll code (it ignores what isn't a bot's turn's grant).
pub struct BotGrantEvents(pub Weak<code_control::Code>);

impl roll_access::turns::GrantEvents for BotGrantEvents {
    fn asked(&self, approval: &roll_access::store::Approval) {
        let Some(code) = self.0.upgrade() else { return };
        let Some(v) = for_card(approval) else { return };
        tokio::task::spawn_blocking(move || code.platform_asked(&v));
    }

    fn created(&self, grant: &str, made: &roll_access::turns::Made) {
        let Some(code) = self.0.upgrade() else { return };
        let (grant, made) = (grant.to_string(), made.clone());
        tokio::task::spawn_blocking(move || code.platform_created(&grant, &made.product, &made.kind, &made.id, made.name.as_deref(), made.project.as_deref(), made.tool.as_deref(), &made.path));
    }

    fn decided(&self, approval: &roll_access::store::Approval) {
        let Some(code) = self.0.upgrade() else { return };
        let (id, state, by) = (approval.id.clone(), approval.state.clone(), approval.decided_by.clone());
        tokio::task::spawn_blocking(move || code.platform_decided(&id, &state, by.as_deref()));
    }

    fn before_outside(&self, grant: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        let (code, grant) = (self.0.upgrade(), grant.to_string());
        Box::pin(async move {
            match code {
                Some(code) => code.platform_before_outside(&grant).await,
                // roll code is gone: nothing can be made to ask first.
                None => false,
            }
        })
    }

    fn lowering(&self) -> bool {
        // roll code gone (shutting down): a turn's grant is held, nothing can lower it.
        self.0.upgrade().is_none_or(|code| code.lowers_turns())
    }

    fn waits(&self, grant: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        let (code, grant) = (self.0.upgrade(), grant.to_string());
        Box::pin(async move {
            match code {
                Some(code) => code.platform_waits(&grant).await,
                None => true,
            }
        })
    }

    /// On roll-access's blocking thread, before the answer that set the mark goes out: the turn
    /// holds outside text for good by then.
    fn marked(&self, grant: &str, untrusted: bool, what: &str) {
        let _ = self.keeps_mark(grant, untrusted, what);
    }

    fn keeps_mark(&self, grant: &str, untrusted: bool, what: &str) -> bool {
        // (roll code gone: nothing of the turn's goes on there.)
        let Some(code) = self.0.upgrade() else { return true };
        code.platform_marked(grant, untrusted, what).inspect_err(|e| tracing::warn!(grant, error = %e, "marking a turn as its grant is")).is_ok()
    }
}

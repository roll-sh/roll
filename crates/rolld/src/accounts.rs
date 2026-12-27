//! roll's own accounts in rolld (docs/accounts.md). Always on: not a product in `ROLL_PRODUCTS`.
//!
//! On a node of its own the data is `accounts.db` under `--home`; with the system database
//! (`ROLL_SYSTEM_DATABASE`) it's that database's `accounts` schema, which every node shares
//! without leases. rolld's gate resolves session cookies through it (`auth.rs`), and every user
//! gets a roll code owner when roll code runs on the node.

use std::path::Path;
use std::sync::Arc;

/// roll code's owners for new users.
struct CodeOwners(Arc<code_control::Code>);

impl roll_accounts::Owners for CodeOwners {
    fn available(&self, handle: &str) -> Result<bool, String> {
        self.0.owner_name_free(handle).map_err(|e| e.to_string())
    }

    fn find(&self, handle: &str) -> Result<Option<roll_accounts::FoundOwner>, String> {
        match self.0.owner_or_404(handle) {
            Ok(o) => Ok(Some(roll_accounts::FoundOwner { id: o.id, org: o.kind == code_control::model::OwnerKind::Org })),
            // No owner by that name now (a name an org was renamed away from is none either).
            Err(code_control::Error::NotFound(_) | code_control::Error::OwnerMoved(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn create(&self, handle: &str, name: &str) -> Result<Option<String>, String> {
        self.0.create_user_owner(handle, name).map_err(|e| e.to_string())
    }

    fn suspend(&self, owner_id: &str) -> Result<(), String> {
        // Called off the async threads (the accounts API runs its store in `spawn_blocking`).
        tokio::runtime::Handle::current().block_on(self.0.suspend_owner(owner_id)).map_err(|e| e.to_string())
    }
}

pub async fn open(args: &crate::Args, home: &Path, code: Option<Arc<code_control::Code>>, open: bool) -> anyhow::Result<Arc<roll_accounts::Accounts>> {
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "accounts".into() },
        None => code_sql::Target::Sqlite(home.join("accounts.db")),
    };
    let pg = code_sql::PgOptions { max_connections: args.db_budget()?.accounts, ca: args.code.code_db_ca.clone(), ..Default::default() };
    let api = args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port()));
    let mut config = roll_accounts::Config::from_env(&api, &args.web_url, open);
    // The deployment key as every product has it (a sealed start's is in memory only).
    config.secret_key = args.deployment_key().cloned();
    tracing::info!(
        email = !matches!(config.mail, roll_accounts::MailConfig::Off),
        github = config.github.is_some(),
        google = config.google.is_some(),
        totp = config.secret_key.is_some(),
        "accounts: sign-in methods"
    );
    let owners = code.map(|c| Arc::new(CodeOwners(c)) as Arc<dyn roll_accounts::Owners>);
    // Opening blocks on the database.
    let accounts = Arc::new(tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(roll_accounts::Accounts::open(&target, pg, config, owners)))?);
    // After a key rotation, what only the previous key opens is sealed again with the current one.
    // (At the home only: a read region's replica writes nothing.)
    if !crate::region::read_region(&args.region) {
        accounts.start_reseal();
    }
    Ok(accounts)
}

/// roll's accounts, for roll code's chat links (docs/code/chatops.md, "Other products' cards"):
/// the sessions (sudo mode, mail to the account), and a link made or removed as an account event
/// in roll-access's audit log, where the person's own security log reads it too.
pub fn chat_accounts(sessions: Arc<dyn roll_auth::Sessions>, access: Arc<roll_access::Access>) -> code_control::chatops::product::ChatAccounts {
    use roll_accounts::audit::Audit;
    let audit = AccessAudit(access);
    code_control::chatops::product::ChatAccounts {
        sessions,
        record: Arc::new(move |e| {
            let (method, status) = if e.action == "chat.unlink" { ("DELETE", 204) } else { ("POST", 201) };
            audit.record(roll_accounts::audit::AccountEvent {
                actor: e.by.unwrap_or_else(|| e.account.clone()),
                action: e.action.into(),
                method: method.into(),
                target: Some(e.account),
                ok: true,
                status,
                ip: e.ip,
                user_agent: None,
                detail: serde_json::json!({ "link": e.link, "install": e.install, "platform": e.platform, "team": e.team, "chat_user": e.chat_user }),
            });
        }),
    }
}

/// Someone an AI agent just signed up lets that agent in (docs/accounts.md, "Signing up from an
/// agent"): its device request is roll-access's.
pub struct AgentDevices(pub Arc<roll_access::Access>);

#[async_trait::async_trait]
impl roll_accounts::agents::Devices for AgentDevices {
    async fn allow(&self, user_code: &str, person: roll_auth::SignedIn, ip: Option<std::net::IpAddr>) -> Result<(), String> {
        roll_access::oauth::allow_newcomer(&self.0, user_code, person, ip).await.map_err(|e| e.to_string())
    }
}

/// People's accounts in roll-access's audit log (its page, filters and SIEM sinks): what
/// roll-accounts says happened (docs/accounts.md, "Audit"), and each request's client address
/// read as the gate reads it (its trusted proxies).
pub struct AccessAudit(pub Arc<roll_access::Access>);

impl roll_accounts::audit::Audit for AccessAudit {
    fn record(&self, e: roll_accounts::audit::AccountEvent) {
        let mut args = serde_json::json!({ "actor": e.actor });
        if !e.detail.is_null() {
            args["detail"] = e.detail;
        }
        // The person who did it, for `?user=` (an actor is also `operator`, `anonymous`, `scim:…`).
        let user = e.actor.starts_with("usr_").then(|| e.actor.clone());
        let row = roll_access::store::AuditEvent {
            id: roll_access::new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: None,
            // Who did it, where the audit page shows a token's name.
            grant_name: Some(e.actor),
            source: "accounts".into(),
            tool: None,
            method: e.method,
            route: e.action,
            product: Some("accounts".into()),
            action: None,
            resource: e.target,
            decision: if e.ok { "allow".into() } else { "deny".into() },
            approval: None,
            status: e.status,
            args: Some(args),
            ip: e.ip.map(|ip| ip.to_string()),
            duration_ms: 0,
            client: e.user_agent,
            user,
            connection: None,
            rule: None,
            outcome: None,
        };
        // The batching writer; when its queue is full, a write of its own (off the runtime).
        if let Some(row) = self.0.store.queue_audit(row) {
            let access = self.0.clone();
            match tokio::runtime::Handle::try_current() {
                Ok(rt) => drop(rt.spawn_blocking(move || access.store.audit(&row))),
                Err(_) => access.store.audit(&row),
            }
        }
    }

    fn client_ip(&self, req: &axum::extract::Request) -> Option<std::net::IpAddr> {
        roll_access::evaluate::client_ip(req, &self.0.config)
    }

    fn tokens(&self, user: &str) -> Vec<serde_json::Value> {
        // Their own, whole (their export is all of their data): one indexed read of theirs.
        let Ok(theirs) = self.0.store.grants_of_user(user) else { return Vec::new() };
        theirs
            .into_iter()
            .map(|g| {
                serde_json::json!({
                    "id": g.id, "name": g.name, "kind": g.kind, "rules": g.rules, "client": g.client.map(|c| c.name),
                    "created_at": g.created_at, "expires_at": g.expires_at, "last_used_at": g.last_used_at, "last_used_ip": g.last_used_ip,
                    "revoked_at": g.revoked_at, "revoked_why": g.revoked_why, "decoy": g.decoy,
                })
            })
            .collect()
    }

    fn activity(&self, user: &str, before: Option<i64>, limit: usize) -> Vec<roll_accounts::audit::Activity> {
        // Rows written in the last moment may still be in the batching writer's queue.
        self.0.store.flush_audit(std::time::Duration::from_millis(200));
        let q = roll_access::store::AuditQuery { product: Some("accounts".into()), resource: Some(user.to_string()), before, limit: Some(limit), ..Default::default() };
        let rows = match self.0.store.audit_log(&q) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "accounts: reading a person's activity failed");
                return Vec::new();
            }
        };
        rows.into_iter()
            // Only what's about them exactly (the query also matches ids under theirs).
            .filter(|r| r.resource.as_deref() == Some(user))
            .map(|r| {
                let args = r.args.unwrap_or(serde_json::Value::Null);
                roll_accounts::audit::Activity {
                    at: r.at,
                    action: r.route,
                    actor: args["actor"].as_str().map(str::to_string).or(r.grant_name).unwrap_or_else(|| "operator".into()),
                    ok: r.decision == "allow",
                    status: r.status,
                    ip: r.ip,
                    user_agent: r.client,
                    detail: args.get("detail").cloned().unwrap_or(serde_json::Value::Null),
                }
            })
            .collect()
    }
}

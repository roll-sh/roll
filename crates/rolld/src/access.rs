//! Scoped tokens, approvals, audit and OAuth (`roll-access`, docs/permissions.md) and roll's MCP
//! server (`roll-mcp`, docs/mcp.md) in rolld.
//!
//! The store is `<home>/access.db`, or the system database's `access` schema shared by every node.
//! The evaluator goes into the gate (`auth.rs`), so every route rolld serves is decided for
//! scoped tokens by one catalogue; the resolvers here tell it what a path doesn't (the repo a
//! change is in, the project an endpoint belongs to, a database's id from its name).

use roll_access::can::EnvSeen;
use roll_access::{Access, Resolvers, WorkspaceResolver};
use serde_json::Value;
use std::sync::Arc;

/// roll secrets, once it's open (it opens after roll-access): an ephemeral environment is a
/// preview to rules (`environments: ["preview"]`), whatever its slug (`pv-12`).
#[derive(Clone, Default)]
pub struct SecretsEnvs(pub Arc<std::sync::OnceLock<Arc<roll_secrets::Secrets>>>);

/// The products whose ids the evaluator can't read off a path.
pub struct Products<'a> {
    pub postgres: Option<Arc<pg_control::Control>>,
    pub redis: Option<Arc<redis_control::Control>>,
    pub nosql: Option<Arc<nosql_control::Control>>,
    pub databases: Option<&'a crate::databases::Databases>,
    pub streams: Option<Arc<stream_broker::Broker>>,
    pub queues: Option<Arc<mq_core::Broker>>,
    pub code: Option<&'a Arc<code_control::Code>>,
    pub secrets: SecretsEnvs,
    pub apps: Option<Arc<apps_control::Apps>>,
    pub search: Option<Arc<search_control::Control>>,
    pub previews: Option<Arc<roll_previews::Engine>>,
    /// roll packages, once it's open (it opens after roll-access).
    pub packages: PackagesSlot,
    /// roll storage's node: whether a bucket is public, for the flow guard.
    pub storage: Option<Arc<s3_server::cluster::StorageNode>>,
}

/// How long the gate waits for storage's metadata owner to say whether a bucket is public.
const PUBLIC_BUCKET_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// roll packages, set once it's open.
#[derive(Clone, Default)]
pub struct PackagesSlot(pub Arc<std::sync::OnceLock<Arc<packages_control::Packages>>>);

/// Environment `env` of `project` in roll secrets: `None` when there's none, `Err` when it couldn't
/// be read.
fn secrets_env(slot: &std::sync::OnceLock<Arc<roll_secrets::Secrets>>, project: &str, env: &str) -> Result<Option<roll_secrets::Environment>, String> {
    let Some(secrets) = slot.get() else { return Ok(None) };
    match secrets.environment(project, env, &roll_secrets::Caller::operator()) {
        Ok(e) => Ok(Some(e)),
        Err(e @ (roll_secrets::Error::Db(_) | roll_secrets::Error::Internal(_))) => Err(e.to_string()),
        Err(_) => Ok(None),
    }
}

/// roll code's repos by name and by their own ids, for the guardrails that name one.
struct RepoNames(Arc<code_control::Code>);

impl roll_access::follow::Repos for RepoNames {
    fn called(&self, name: &str, renamed: bool) -> Result<Option<(String, String)>, String> {
        self.0.repo_called(name, renamed).map_err(|e| e.to_string())
    }

    fn name(&self, id: &str) -> Result<Option<String>, String> {
        self.0.repo_name(id).map_err(|e| e.to_string())
    }
}

/// What a vhost goes by, in rules and in what people read, and what a rule may have for it too. That's its name, and its id beside it. If
/// somebody else could have had the name before, only its id: a rule with that name isn't meant for it.
fn vhost_names(broker: &mq_core::Broker, given: &str) -> Option<(String, Option<String>)> {
    let v = broker.find_vhost(given)?;
    let by_name = broker.goes_by_name(&v);
    Some(match v.id {
        Some(id) if !by_name => (id, None),
        id => (v.name, id),
    })
}

fn resolvers(p: Products<'_>, workspace: Arc<roll_workspace::Workspace>) -> Resolvers {
    let mut r = Resolvers { workspace: Some(Arc::new(WorkspaceResolver(workspace))), ..Default::default() };
    let slot = p.secrets.0.clone();
    r.environment_read_fn("secrets", move |project, env| Ok(secrets_env(&slot, project, env)?.filter(|e| e.kind == roll_secrets::EnvironmentKind::Ephemeral).map(|_| "preview".to_string())));
    // A project's page asks about every environment at once (`roll_access::can`).
    let slot = p.secrets.0.clone();
    r.environments_of_fn("secrets", move |projects: &[String]| {
        let Some(secrets) = slot.get() else { return Default::default() };
        let seen = |e: roll_secrets::Environment| EnvSeen { ruled: if e.kind == roll_secrets::EnvironmentKind::Ephemeral { "preview".into() } else { e.slug.clone() }, name: e.slug, protected: Some(e.protected) };
        let of = |p: &String| match secrets.environments(p, &roll_secrets::Caller::operator()) {
            Ok(all) => Some(Ok(all.into_iter().map(seen).collect())),
            Err(e @ (roll_secrets::Error::Db(_) | roll_secrets::Error::Internal(_))) => Some(Err(e.to_string())),
            Err(_) => None,
        };
        projects.iter().filter_map(|p| Some((p.clone(), of(p)?))).collect()
    });
    // A gateway (its link's route names only it) is in its project: a project admin's gateway
    // token is theirs and acts within their session, whose rules are on projects.
    let gw = p.secrets.0.clone();
    r.in_projects_fn("gateway", move |id: &str| {
        let Some(secrets) = gw.get() else { return Ok(None) };
        Ok(secrets.gateway_project(id).map_err(|e| e.to_string())?.map(|p| (id.to_string(), vec![p])))
    });
    // A developer's default reaches every environment that isn't protected (docs/members.md, D3).
    let slot = p.secrets.0;
    r.protected_read_fn("secrets", move |project, env| Ok(secrets_env(&slot, project, env)?.map(|e| e.protected)));
    if let Some(pg) = p.postgres {
        // A project by its id; an endpoint is in its project. Postgres has no protection mark of
        // its own yet, and so no resolver for one: only an admin or owner of a database's project
        // changes it (docs/members.md).
        r.look_fn("endpoint", move |id: &str| match pg.endpoint_or_404(id) {
            Ok(e) => Ok(Some(e.project_id)),
            Err(pg_control::control::ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
    }
    if let Some(redis) = p.redis {
        let r2 = redis.clone();
        r.look_fn("database", move |id: &str| match r2.get(id) {
            Ok(d) => Ok(Some(d.id)),
            Err(redis_control::ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
        // A replica is checked as its database.
        let r3 = redis.clone();
        r.look_fn("replica", move |id: &str| Ok(r3.store.replica(id).map_err(|e| e.to_string())?.map(|r| r.db_id)));
        // A database has no environments: a developer's default reaches it whole unless it's
        // protected (its own mark), and only an admin or owner changes one that is
        // (docs/members.md).
        r.protected_whole_read("redis", move |id: &str| redis.store.protected_of(id).map_err(|e| e.to_string()));
    }
    // roll sqlite's and roll mysql's are protected or not as a whole too, and go by their ids alone.
    if let Some(d) = p.databases {
        for (product, kind, control) in [("sqlite", "sqlite-database", d.sqlite.as_ref().map(|s| &s.control)), ("mysql", "mysql-database", d.mysql.as_ref().map(|m| &m.control))] {
            let Some(catalog) = control.map(|c| c.catalog.clone()) else { continue };
            let c2 = catalog.clone();
            r.look_fn(kind, move |id: &str| Ok(c2.find(id).map_err(|e| e.to_string())?.map(|d| d.id)));
            r.protected_whole_read(product, move |id: &str| catalog.protected_of(id).map_err(|e| e.to_string()));
        }
    }
    if let Some(nosql) = p.nosql {
        // NoSQL's `{id}` is "database" too, under its own product: one resolver per product kind.
        r.look_fn("nosql-database", move |id: &str| match nosql.get(id) {
            Ok(d) => Ok(Some(d.id)),
            Err(nosql_control::ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
    }
    if let Some(broker) = p.streams {
        r.look_fn("stream", move |id: &str| Ok(broker.look_up_stream(id).map_err(|e| e.to_string())?.map(|s| s.id.clone())));
    }
    if let Some(broker) = p.queues {
        r.named_fn("vhost", move |given: &str| vhost_names(&broker, given));
    }
    if let Some(search) = p.search {
        // A cluster by its id, also when a path names it.
        let s2 = search.clone();
        r.look_fn("cluster", move |id: &str| s2.store.id_of(id).map_err(|e| e.to_string()));
        // A person's own clusters stay theirs beside their projects (docs/members.md): their
        // session reaches each, and their tokens within it.
        let s3 = search.clone();
        r.owned_fn("search", move |user: &str| s3.store.owned_ids(user).map_err(|e| e.to_string()));
        // And who owns one, for "who can" (roll_access::reach).
        let s4 = search.clone();
        r.owner_fn("search", move |id: &str| s4.store.owner_of(id).ok().flatten().flatten());
        // A cluster has no environments: a developer's default reaches it whole unless it's
        // protected (its own mark), and only an admin or owner manages it.
        r.protected_whole_read("search", move |id: &str| search.store.protected_of(id).map_err(|e| e.to_string()));
    }
    if let Some(code) = p.code {
        r.repos(RepoNames(code.clone()));
        let c = code.clone();
        r.look_fn("default-branch", move |repo: &str| c.default_branch_of(repo).map_err(|e| e.to_string()));
        // The flow guard's (roll_access::flow): a write to a public repo sends data out, and so
        // does one to a private repo whose writes leave roll (a mirror, a public deploy). It
        // answers the place in words.
        let c = code.clone();
        r.by_fn("public-repo", move |repo: &str| c.repo_sends_out(repo));
        // Where a bot's text lands (roll_access::catalog::Lands): a session's repo, a public bot.
        let c = code.clone();
        r.by_fn("bot-session", move |id: &str| c.bot_session_repo(id));
        let c = code.clone();
        r.by_fn("public-bot", move |bot: &str| c.bot_is_public(bot).then(|| bot.to_string()));
        for kind in ["change", "thread", "work", "document"] {
            let code = code.clone();
            r.look_fn(kind, move |id: &str| code.look_up_repo_of(kind, id).map_err(|e| e.to_string()));
        }
        // What a person may do with a repo themselves, as roll code decides their own request:
        // read it (a repo roll apps builds from, `Access::acting_may` as them). roll code isn't a
        // member product, so their session holds no rule for it. Nothing else is answered here.
        let c = code.clone();
        r.person_reach_fn("code", move |person, repo, action| {
            let Some((owner, name)) = repo.split_once('/') else { return false };
            action == roll_auth::scope::Action::Read && c.session_caller(person).is_ok_and(|caller| c.readable(&caller, owner, name).is_ok())
        });
        // What a bot's turn may read of roll code (a repo its turn's grant lends: a service built
        // from it): what roll code lets the bot read now, never a list on the grant.
        let c = code.clone();
        r.turn_reach_fn("code", move |bot, grant, repo, action| action == roll_auth::scope::Action::Read && c.turn_reads_repo(bot, grant, repo));
        // Whether a bot's turn may cross into a space at all (an org's `personal_bots`): roll code's.
        let c = code.clone();
        r.turn_space = Some(Arc::new(move |bot: &str, grant: &str, namespace: &str| c.turn_may_work_in(bot, grant, namespace)));
    }
    // The flow guard's (roll_access::flow): a write to a bucket anyone outside its own storage
    // account reads sends data out, and so does a policy that would let them. Only the
    // metadata's owner has the store, so another node asks it (one signed hop); an answer that
    // doesn't come in time counts.
    if let Some(node) = p.storage {
        let n = node.clone();
        r.default_account_fn(move || {
            let node = n.clone();
            Box::pin(async move { node.default_account().await })
        });
        let n = node.clone();
        r.check_fn("public-bucket", move |name: String| {
            let node = n.clone();
            Box::pin(async move {
                match tokio::time::timeout(PUBLIC_BUCKET_WAIT, node.readers(&name)).await {
                    Ok(Ok(Some(s3_server::Readers::Anyone))) => Some(format!("public bucket {name}")),
                    Ok(Ok(Some(s3_server::Readers::Others))) => Some(format!("bucket {name}, which another storage account reads")),
                    Ok(Ok(Some(s3_server::Readers::Account) | None)) => None,
                    Ok(Err(e)) => Some(format!("bucket {name}, which roll couldn't check ({e})")),
                    Err(_) => Some(format!("bucket {name}, which roll couldn't check in time")),
                }
            })
        });
        // `{"bucket", "policy"}` (roll_access::catalog::Row::bucket_policy): the answer completes
        // "<tool>, …".
        r.check_fn("bucket-policy", move |asked: String| {
            let node = node.clone();
            Box::pin(async move {
                let v: serde_json::Value = serde_json::from_str(&asked).unwrap_or_default();
                let name = v["bucket"].as_str().unwrap_or_default().to_string();
                let doc = match &v["policy"] {
                    serde_json::Value::String(s) => s.clone(),
                    p => p.to_string(),
                };
                match tokio::time::timeout(PUBLIC_BUCKET_WAIT, node.policy_lets_others_read(&name, &doc)).await {
                    Ok(Ok(Some(true))) => Some(format!("whose policy lets another storage account read bucket {name}: what's written there is theirs to read")),
                    Ok(Ok(Some(false) | None)) => None,
                    Ok(Err(e)) => Some(format!("which sets bucket {name}'s policy, which roll couldn't check ({e})")),
                    Err(_) => Some(format!("which sets bucket {name}'s policy, which roll couldn't check in time")),
                }
            })
        });
    }
    // A package by its full name (`{owner}` and the decoded `{name}`), lowercase; an unknown one
    // is no resource (404).
    let pk = p.packages.0;
    r.look_fn("package", move |name: &str| pk.get().map_or(Ok(None), |p| p.full_name_of(name).map_err(|e| format!("{e:#}"))));
    if let Some(previews) = p.previews {
        // A preview is in its project (it's on no canvas): a member's role there reaches it.
        let pv = previews.clone();
        r.project_fn("previews", move |id: &str| match pv.store.row(id) {
            Ok(r) => Ok(Some(r.project_id)),
            Err(roll_previews::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
        // A preview's own environment is never protected (docs/members.md): a developer's default
        // reaches it.
        r.protected_fn("previews", |_, _| Some(false));
        // The flow guard's: a preview's change's repo (its Ask a bot comment, a note's work item).
        r.look_fn("preview-repo", move |id: &str| match previews.store.row(id) {
            Ok(r) => Ok(Some(r.repo)),
            Err(roll_previews::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
    }
    if let Some(apps) = p.apps {
        // A preview's own (ephemeral) environment is what rules call `preview`, so the "previews
        // only" preset reaches `pv-<id>` and not a hand-named one.
        let a = apps.clone();
        r.environment_read_fn("apps", move |id: &str, env: &str| Ok(apps_control::known(a.store.environment(id, env))?.filter(|e| e.ephemeral).map(|_| "preview".to_string())));
        // A service is in the project apps keeps it in (`services.project`), never where a canvas
        // card says: a move, or a transfer accepted by another owner, changes who reaches it in
        // the write that moves it. A deleted one stays its project's, for its restore.
        let a = apps.clone();
        r.project_fn("apps", move |id: &str| match a.store.service_any(id) {
            Ok((s, _)) => Ok(Some(s.project)),
            Err(apps_control::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
        // Whether an environment, or a service as a whole, is protected: roll apps' own answer
        // (docs/members.md), the one its second checks use too.
        let a = apps.clone();
        r.protected_read_fn("apps", move |id: &str, env: &str| a.read_env_protected(id, env));
        // Whether a change to an environment only stops its deploys: that's never held as one.
        let a = apps.clone();
        r.stops_fn("apps", move |id: &str, env: &str, put: &serde_json::Value| a.only_stops(id, env, put));
        let a = apps.clone();
        r.environments_of_fn("apps", move |services: &[String]| {
            let seen = |e: apps_control::store::EnvironmentSeen| EnvSeen { ruled: if e.preview { "preview".into() } else { e.name.clone() }, name: e.name, protected: Some(e.protected) };
            match a.environments_seen(services) {
                Ok(all) => all.into_iter().map(|(id, envs)| (id, Ok(envs.into_iter().map(seen).collect()))).collect(),
                Err(e) => services.iter().map(|id| (id.clone(), Err(e.to_string()))).collect(),
            }
        });
        let a = apps.clone();
        r.protected_whole_read("apps", move |id: &str| a.read_service_protected(id));
        // A transfer's accept is about the project it's offered to (admin there); its cancel
        // about the service, in the projects on both sides (either side's admin).
        let a = apps.clone();
        let transfer = move |tid: &str| apps_control::known(a.store.transfer(tid));
        let t = transfer.clone();
        r.in_projects_fn("apps-transfer", move |tid: &str| Ok(t(tid)?.map(|t| (t.to_project.clone(), vec![t.to_project]))));
        r.in_projects_fn("apps-transfer-sides", move |tid: &str| Ok(transfer(tid)?.map(|t| (t.service, vec![t.from_project, t.to_project]))));
        // The flow guard's (roll_access::flow, "A service's own deploy"), and what a routine's
        // standing approval answers: `<head sha> <live deployment>`, the pin roll apps checks
        // again, for `<service>/<env>` when a deploy of the environment's own branch puts only
        // what people put there live: roll apps says the environment qualifies (not a preview,
        // production, approvals or tags; settings as what's live went live with), it follows its
        // repo's default branch, and roll itself landed that head (a host's push isn't). Anything
        // it can't read isn't. (A blocking thread: the gate resolves off the runtime.)
        let code = p.code.cloned();
        let rt = tokio::runtime::Handle::current();
        r.by_fn("apps-own-deploy", move |key: &str| {
            let (service, env) = key.split_once('/')?;
            let code = code.as_ref()?;
            let state = match rt.block_on(apps.own_deploy_state(service, env)) {
                Ok(s) => s,
                Err(why) => {
                    tracing::debug!(service, env, why, "not a service's own deploy");
                    return None;
                }
            };
            match code.roll_landed_head(&state.repo, state.branch.as_deref()) {
                Ok(sha) => Some(format!("{sha} {}", state.active)),
                Err(why) => {
                    tracing::debug!(service, env, why, "not a service's own deploy");
                    None
                }
            }
        });
    }
    r
}

/// The API's public origin: the OAuth issuer and the MCP resource.
pub fn api_url(args: &crate::Args) -> String {
    args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port())).trim_end_matches('/').to_string()
}

/// `ROLL_TRUSTED_PROXIES`: CIDRs or addresses (a /32 or /128), comma separated. A wrong entry
/// stops rolld, so a typo never quietly means "trust nobody's header" or worse.
fn trusted_proxies() -> anyhow::Result<Vec<ipnet::IpNet>> {
    let Ok(v) = std::env::var("ROLL_TRUSTED_PROXIES") else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for entry in v.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let net = entry.parse::<ipnet::IpNet>().or_else(|_| entry.parse::<std::net::IpAddr>().map(ipnet::IpNet::from)).map_err(|_| anyhow::anyhow!("ROLL_TRUSTED_PROXIES: {entry:?} isn't an address or a CIDR"))?;
        out.push(net);
    }
    if !out.is_empty() && !crate::auth::edge() {
        tracing::warn!("ROLL_TRUSTED_PROXIES is set without ROLL_EDGE: X-Forwarded-For isn't read, so it has no effect");
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn open(args: &crate::Args, room: &Arc<budget::room::Room>, home: &std::path::Path, auth: &crate::auth::Auth, on: &[String], trial: &[String], products: Products<'_>, workspace: Arc<roll_workspace::Workspace>) -> anyhow::Result<Arc<Access>> {
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "access".into() },
        None => code_sql::Target::Sqlite(home.join("access.db")),
    };
    let pg = code_sql::PgOptions { max_connections: args.db_budget()?.workspace, ca: args.code.code_db_ca.clone(), ..Default::default() };
    let config = roll_access::Config {
        api_url: api_url(args),
        web_url: args.web_url.trim_end_matches('/').to_string(),
        locked: auth.enforcing(),
        audit_days: std::env::var("ROLL_ACCESS_AUDIT_DAYS").ok().and_then(|d| d.parse().ok()).filter(|d| *d > 0).unwrap_or(90),
        trust_forwarded_for: crate::auth::edge(),
        // The edge's own addresses (the load balancer's subnets): X-Forwarded-For only from them.
        trusted_proxies: trusted_proxies()?,
        metadata_allow_private: std::env::var("ROLL_ACCESS_METADATA_ALLOW_PRIVATE").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes")),
        products: on.to_vec(),
        trial: trial.to_vec(),
        // The audit log's hash chain and digests (docs/permissions.md, "Tamper evidence"): with
        // the deployment key only.
        audit_key: args.deployment_key().and_then(roll_access::audit_chain::AuditKey::with_keys),
        // MCP Events' webhook signing key (`v1a,`), sealed the same way; its own key.
        events_key: args.deployment_key().and_then(roll_access::events_key::EventsKey::with_keys),
        // What seals sinks', MCP Events webhooks' and the gateway's secrets (`sinks`, `event_hooks`,
        // `mcp_gateway` below): the reseal after a key rotation moves them with it.
        sealer: args.deployment_key().and_then(|k| code_review::secret::Sealer::with_keys(k).ok()),
        room: Some(room.clone()),
        ..Default::default()
    };
    if config.audit_key.is_none() {
        tracing::info!("the access audit log isn't chained or signed: it needs ROLL_SECRET_KEY");
    }
    let resolvers = resolvers(products, workspace.clone());
    let access = tokio::task::block_in_place(|| Access::open(&target, pg, config, resolvers))?;
    // People's sessions are their memberships' grants (docs/members.md); a membership change goes
    // in the audit log, and a removal revokes the person's tokens confined to the project (D7).
    let _ = access.workspace.set(workspace.clone());
    // An invite made with a token is checked against that token as it is when it's accepted.
    workspace.set_grants(access.clone() as Arc<dyn roll_auth::Grants>);
    let a = access.clone();
    workspace.on_event(Box::new(move |e| a.member_event(e).map_err(|e| e.to_string())));
    // The evaluator, and the audit log products' own events go to (`roll_auth::Audit::on(&ext).record(…)`).
    auth.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())), Arc::new(roll_access::audit::Products(access.clone())));
    // People's sessions from allowed networks only: the same client address the evaluator reads.
    let a = access.clone();
    auth.set_client_ip(Arc::new(move |req| roll_access::evaluate::client_ip(req, &a.config)));
    // Which storage account is the default one, before a request needs it.
    access.start_default_account();
    // A read region's replica (docs/secrets/multi-region.md) writes nothing: the home's nodes run
    // the work below. This node only decides requests.
    if crate::region::read_region(&args.region) {
        return Ok(access);
    }
    // What a crash left between a change and its event's effects, now and then; and the groups of
    // SSO connections that are gone (a removal that stopped before its groups went), from the
    // first tick at start.
    let ws = workspace.clone();
    tokio::spawn(async move {
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            let ws = ws.clone();
            // Up to 10,000 events a tick: what a big group's fan-out left, as well as crashes.
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = ws.sweep_groups() {
                    tracing::warn!(error = %e, "workspace: dropping a removed SSO connection's groups failed; tried again");
                }
                ws.drain_events(200)
            })
            .await;
        }
    });
    // Time-boxed elevations (docs/members-v1-1.md): each one's end in the audit log, and those whose
    // person left the project ended, every minute on every node (a claim keeps each row to one).
    // The grant reads `until` on every request, so a late sweep never extends one.
    let a = access.clone();
    tokio::spawn(async move {
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            let a = a.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a.sweep_elevations()).await {
                tracing::warn!(error = %e, "sweeping time-boxed elevations");
            }
        }
    });
    // A rotated deployment key: what only the previous one opens, sealed again with the current one
    // (roll_access::reseal), a few pages a minute on every node.
    access.start_reseal();
    // A tool whose server errors jumped: the admins mailed (one node, once in six hours per tool).
    let a = access.clone();
    tokio::spawn(async move {
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
        loop {
            tick.tick().await;
            if let Err(e) = a.activity_alerts().await {
                tracing::warn!(error = %e, "checking agent activity for failure jumps");
            }
        }
    });
    // The audit chain's hourly digest, retention's cut at a digest, and the digest key's rotation
    // on roll secrets' schedule (`ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS`). Every node looks every
    // five minutes; the digest's write is the claim, so one signs. MCP Events' signing key keeps
    // the same schedule (made at the first tick, before any delivery; the next one published two
    // days before it signs; the write is the claim).
    let a = access.clone();
    let rotate_days = std::env::var("ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS").ok().and_then(|d| d.parse::<i64>().ok()).unwrap_or(roll_access::audit_chain::ROTATE_DAYS).max(1);
    tokio::spawn(async move {
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
        loop {
            tick.tick().await;
            let a = a.clone();
            let b = a.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a.store.sweep_audit_chain(a.config.audit_days, rotate_days)).await {
                tracing::warn!(error = %e, "signing the access audit log");
            }
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || b.sweep_events_key(rotate_days)).await {
                tracing::warn!(error = %e, "MCP Events' signing key schedule");
            }
        }
    });
    // Old audit rows, decided approvals, spent codes and expired secrets go once an hour.
    let a = access.clone();
    tokio::spawn(async move {
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let a = a.clone();
            let days = a.config.audit_days;
            let a2 = a.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a2.store.prune(days)).await {
                tracing::warn!(error = %e, "pruning the access store");
            }
            // The checkup's new findings, for the operator's alert feed (one node an hour).
            let a3 = a.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a3.checkup_alerts()).await {
                tracing::warn!(error = %e, "looking for the checkup's new findings");
            }
            // Access reviews (the policy's `reviews`): sponsors told of what's due, missed ones
            // suspended. One write decides, so every node may look.
            let a4 = a.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a4.review_scan()).await {
                tracing::warn!(error = %e, "running access reviews");
            }
            // Tokens about to expire, once a day, where approvals go.
            if let Err(e) = a.expiry_digest().await {
                tracing::warn!(error = %e, "posting tokens about to expire");
            }
        }
    });
    Ok(access)
}

/// This server isn't put into service before it has read roll's policy once: `/healthz` (`drain`)
/// fails until then, and the next build, held beside the one serving, waits for the answer to turn
/// `true` before it says it's ready. So a build that can't understand the stored policy stops its
/// release at the first node, with the build before it still serving, instead of answering 503 to
/// everyone. Read once, it stays so: when a later read fails the last one stays in force
/// (`Access::policy_now`), and no node leaves the load balancer for it. Which repos its guardrails
/// name is waited for too, but for a minute at most: roll code's database never keeps a node away
/// from everything else (`Access::names_first`).
pub fn policy_first(access: &Arc<Access>, drain: Option<roll_edge::drain::Drain>) -> tokio::sync::watch::Receiver<bool> {
    if let Some(d) = &drain {
        d.set_waiting(Some("reading roll's policy"));
    }
    let (read, waits) = tokio::sync::watch::channel(false);
    let access = access.clone();
    tokio::spawn(async move {
        loop {
            let a = access.clone();
            let error = match tokio::task::spawn_blocking(move || a.policy_stored()).await {
                Ok(Ok(_)) => break,
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            };
            tracing::error!(%error, "not ready: this server can't read roll's policy, so it isn't put into service; it tries again in 5 s");
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        access.names_first().await;
        if let Some(d) = &drain {
            d.set_waiting(None);
        }
        read.send_replace(true);
    });
    waits
}

/// Audit sinks (roll_access::sinks): delivered through roll-net's private-address guard, without
/// redirects, in 10 seconds, reading at most 64 KiB of the answer; each sink's secret sealed with
/// the deployment key (`Args::deployment_key`). One node sweeps. Claims protect a batch across a handoff.
/// `ROLL_ACCESS_SINK_ALLOW_PRIVATE` lets a sink be plain http on a private address (local
/// development only).
pub fn sinks(access: &Arc<Access>, keys: Option<&roll_keyring::DeploymentKeys>, cluster: Arc<roll_cluster::Cluster>) {
    let Some(key) = keys else {
        tracing::info!("audit sinks are off: they need ROLL_SECRET_KEY");
        return;
    };
    let sealer = match code_review::secret::Sealer::with_keys(key) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "audit sinks are off");
            return;
        }
    };
    let allow_private = std::env::var("ROLL_ACCESS_SINK_ALLOW_PRIVATE").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let mut b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).no_proxy();
    if !allow_private {
        b = b.dns_resolver(roll_net::PublicOnly);
    }
    let Ok(client) = b.build() else { return };
    let _ = access.sinks.set(Arc::new(SinkPost { client, sealer, allow_private, aad: roll_access::reseal::SINK }));
    let a = access.clone();
    tokio::spawn(async move {
        let mut work = a.sink_worker();
        loop {
            let mut delay = code_sql::Worker::SAFETY;
            if cluster.singleton("access-audit-sinks") {
                if let Err(e) = a.sweep_sinks().await {
                    tracing::warn!(error = %e, "sweeping audit sinks");
                }
                delay = a.sink_delay().unwrap_or(std::time::Duration::from_secs(5));
            }
            work.wait(delay).await;
        }
    });
}

struct SinkPost {
    client: reqwest::Client,
    sealer: code_review::secret::Sealer,
    allow_private: bool,
    /// What each secret is sealed to, with its row's id: an audit sink's or an MCP Events
    /// subscription's, so one can't be opened as the other.
    aad: &'static str,
}

/// MCP Events' webhook callbacks (roll_access::event_subs): a transport of their own, as audit
/// sinks' is, since an agent chooses these URLs and an admin a sink's. `ROLL_MCP_EVENTS_ALLOW_PRIVATE`
/// lets a callback be plain http on a private address (local development only).
pub fn event_hooks(access: &Arc<Access>, keys: Option<&roll_keyring::DeploymentKeys>) {
    let Some(sealer) = keys.and_then(|k| code_review::secret::Sealer::with_keys(k).ok()) else {
        tracing::info!("MCP Events' webhooks are off: they need ROLL_SECRET_KEY");
        return;
    };
    let allow_private = std::env::var("ROLL_MCP_EVENTS_ALLOW_PRIVATE").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let mut b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).no_proxy();
    if !allow_private {
        b = b.dns_resolver(roll_net::PublicOnly);
    }
    let Ok(client) = b.build() else { return };
    let _ = access.event_hooks.set(Arc::new(SinkPost { client, sealer, allow_private, aad: roll_access::reseal::EVENT_SUB }));
}

impl roll_access::sinks::SinkTransport for SinkPost {
    fn check(&self, url: &str) -> Result<(), String> {
        // Its own words for a URL that doesn't parse; the rest are roll-otlp's ("a sink is …").
        reqwest::Url::parse(url).map_err(|_| "the sink isn't a URL".to_string())?;
        roll_otlp::check_url(url, self.allow_private, "a sink").map(drop)
    }

    fn seal(&self, id: &str, secret: &str) -> Result<String, String> {
        Ok(self.sealer.seal(&roll_access::reseal::aad(self.aad, id), secret))
    }

    fn open(&self, id: &str, sealed: &str) -> Result<String, String> {
        self.sealer.open(&roll_access::reseal::aad(self.aad, id), sealed).map_err(|e| e.to_string())
    }

    fn post(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<Vec<u8>, String>> {
        let answered = self.post_answered(url.clone(), headers, body);
        Box::pin(async move {
            let a = answered.await?;
            let status = reqwest::StatusCode::from_u16(a.status).map_or_else(|_| a.status.to_string(), |s| s.to_string());
            if (200..300).contains(&a.status) { Ok(a.body) } else { Err(format!("{} answered {status}", roll_otlp::host(&url))) }
        })
    }

    fn post_answered(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<roll_access::sinks::Answered, String>> {
        let client = self.client.clone();
        let check = self.check(&url);
        Box::pin(async move {
            check?;
            roll_otlp::post(&client, &url, &headers, body).await
        })
    }

    fn post_answer(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<(u16, Vec<u8>), String>> {
        let client = self.client.clone();
        let check = self.check(&url);
        Box::pin(async move {
            check.map_err(|_| "connection_refused".to_string())?;
            let mut req = client.post(&url).body(body);
            for (k, v) in headers {
                req = req.header(k, v);
            }
            // A category only (MCP Events' `lastError`): never the endpoint's words or the URL.
            let category = |e: &reqwest::Error| {
                if e.is_timeout() {
                    "timeout"
                } else if format!("{e:?}").to_ascii_lowercase().contains("certificate") || format!("{e:?}").to_ascii_lowercase().contains("tls") {
                    "tls_error"
                } else {
                    "connection_refused"
                }
            };
            let mut resp = req.send().await.map_err(|e| category(&e).to_string())?;
            let status = resp.status().as_u16();
            let mut answer = Vec::new();
            while answer.len() < 4 << 10 {
                match resp.chunk().await {
                    Ok(Some(c)) => answer.extend_from_slice(&c[..c.len().min((4 << 10) - answer.len())]),
                    _ => break,
                }
            }
            Ok((status, answer))
        })
    }

    fn get(&self, url: String) -> futures::future::BoxFuture<'static, Result<(u16, Vec<u8>), String>> {
        let client = self.client.clone();
        let check = self.check(&url);
        Box::pin(async move {
            check.map_err(|_| "connection_refused".to_string())?;
            let category = |e: &reqwest::Error| if e.is_timeout() { "timeout" } else { "connection_refused" };
            let mut resp = client.get(&url).header("accept", "application/json").send().await.map_err(|e| category(&e).to_string())?;
            let status = resp.status().as_u16();
            let mut answer = Vec::new();
            while answer.len() < 16 << 10 {
                match resp.chunk().await {
                    Ok(Some(c)) => answer.extend_from_slice(&c[..c.len().min((16 << 10) - answer.len())]),
                    _ => break,
                }
            }
            Ok((status, answer))
        })
    }
}

/// The MCP gateway (roll_mcp::gateway; docs/mcp.md, "Gateway"): upstream MCP servers fronted by
/// `/v1/mcp`. Its client resolves public addresses only and follows no redirect;
/// `ROLL_MCP_GATEWAY_ALLOW_PRIVATE` lets an upstream be plain http on a private address (local
/// development only). An upstream's credential is sealed with the deployment key
/// (`Args::deployment_key`), bound to the upstream's id; without the key upstreams take none. One in a
/// project may be a `roll://` reference instead, read through `secrets` (`secrets::ForMcp`).
/// Stdio servers run on roll apps (`stdio`: `apps::ForMcp`) when this node runs apps.
pub fn mcp_gateway(access: &Arc<Access>, keys: Option<&roll_keyring::DeploymentKeys>, secrets: Option<Arc<dyn roll_mcp::gateway::SecretRefs>>, stdio: Option<Arc<dyn roll_mcp::gateway::stdio::Apps>>, locked: bool, api_url: String, web_url: String) -> Option<Arc<roll_mcp::gateway::Gateway>> {
    let seal = match keys.map(code_review::secret::Sealer::with_keys) {
        Some(Ok(s)) => Some(Arc::new(UpstreamSeal(s)) as Arc<dyn roll_mcp::gateway::Seal>),
        Some(Err(e)) => {
            tracing::warn!(error = %e, "MCP upstreams take no credential");
            None
        }
        None => None,
    };
    let allow_private = std::env::var("ROLL_MCP_GATEWAY_ALLOW_PRIVATE").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    // The dashboard's origins, beside `web_url`: pages an upstream may never send a person to.
    let origins = std::env::var("ROLL_DASHBOARD_ORIGIN").unwrap_or_default().split(',').map(str::trim).filter(|o| !o.is_empty()).map(str::to_string).collect();
    match roll_mcp::gateway::Gateway::new(access.clone(), roll_mcp::gateway::Settings { allow_private, seal, secrets, locked, live_for: roll_mcp::gateway::LIVE_FOR, api_url, web_url, origins, stdio }) {
        Ok(g) => Some(g),
        Err(e) => {
            tracing::warn!(error = %e, "the MCP gateway is off");
            None
        }
    }
}

/// roll accounts' enterprise sign-ins, for the MCP gateway's upstreams that take them
/// (docs/mcp.md, "Through a person's enterprise sign-in"): the ID-JAG exchange at a connection's
/// provider, and whether a person's session came through it. Never a token in a log.
pub struct GatewayEnterprise(pub Arc<roll_accounts::Accounts>);

impl roll_mcp::gateway::Enterprise for GatewayEnterprise {
    fn id_jag<'a>(&'a self, ask: roll_mcp::gateway::IdJagAsk<'a>) -> roll_auth::BoxFuture<'a, Result<roll_mcp::gateway::IdJag, roll_mcp::gateway::EnterpriseRefusal>> {
        Box::pin(async move {
            use roll_accounts::ema::IdJagError as E;
            use roll_mcp::gateway::EnterpriseRefusal as R;
            let asked = roll_accounts::ema::IdJagAsk { user: ask.user, session: ask.session, connection: ask.connection, audience: ask.audience, resource: ask.resource, scope: ask.scope };
            match self.0.id_jag(asked).await {
                Ok(j) => Ok(roll_mcp::gateway::IdJag { assertion: roll_mcp::gateway::Secret::new(j.assertion.as_str()), session: j.session }),
                Err(E::NotSignedIn(why)) => Err(R::NotSignedIn(why)),
                Err(E::Refused(why)) => Err(R::Refused(why)),
                Err(E::Unreachable(why)) => Err(R::Unreachable(why)),
            }
        })
    }

    fn signed_in(&self, user: &str, session: Option<&str>, connection: &str) -> bool {
        self.0.sso_signed_in(user, session, connection).unwrap_or(false)
    }

    fn connection(&self, id: &str) -> Option<(String, bool)> {
        self.0.sso_connections().ok()?.into_iter().find(|c| c.id == id).map(|c| (c.name, c.ema))
    }
}

struct UpstreamSeal(code_review::secret::Sealer);

impl roll_mcp::gateway::Seal for UpstreamSeal {
    // `bound` is the upstream's id for its shared credential, and for a person's tokens the
    // person, the upstream and their issuer (roll_mcp::gateway's `connect`): the associated data.
    fn seal(&self, bound: &str, value: &str) -> Result<String, String> {
        Ok(self.0.seal(&roll_access::reseal::aad(roll_access::reseal::UPSTREAM, bound), value))
    }

    fn open(&self, bound: &str, sealed: &str) -> Result<String, String> {
        self.0.open(&roll_access::reseal::aad(roll_access::reseal::UPSTREAM, bound), sealed).map_err(|e| e.to_string())
    }
}

/// The operator's MCP inspector (roll_mcp::Inspector; docs/mcp.md, "Inspector"):
/// `ROLL_MCP_INSPECTOR_URL` is POSTed each tool call (`{"phase": "call", …}`) and its result
/// (`{"phase": "result", …}`) and answers `{"action": "allow" | "block" | "note", "reason"?}`, with
/// `Authorization: Bearer $ROLL_MCP_INSPECTOR_TOKEN` when set. The operator's own endpoint, so it
/// may be on a private network, but never followed through a redirect, and at most 64 KiB of its
/// answer read. One that doesn't answer in `ROLL_MCP_INSPECTOR_TIMEOUT_MS` (3,000 by default) or
/// answers otherwise blocks, unless `ROLL_MCP_INSPECTOR_FAIL=open`.
pub fn mcp_inspector() -> Option<Arc<dyn roll_mcp::Inspector>> {
    let url = std::env::var("ROLL_MCP_INSPECTOR_URL").ok().filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
    let timeout = std::env::var("ROLL_MCP_INSPECTOR_TIMEOUT_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(3_000).clamp(100, 30_000);
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_millis(timeout)).no_proxy().build().ok()?;
    let token = std::env::var("ROLL_MCP_INSPECTOR_TOKEN").ok().filter(|t| !t.is_empty());
    let fail_open = std::env::var("ROLL_MCP_INSPECTOR_FAIL").is_ok_and(|v| v.trim() == "open");
    tracing::info!(fail_open, "MCP tool calls and results go past the operator's inspector");
    Some(Arc::new(HttpInspector { client, url, token, fail_open }))
}

struct HttpInspector {
    client: reqwest::Client,
    url: String,
    token: Option<String>,
    fail_open: bool,
}

impl roll_mcp::Inspector for HttpInspector {
    fn inspect(&self, look: serde_json::Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = roll_mcp::Verdict> + Send>> {
        let (client, url, token, fail_open) = (self.client.clone(), self.url.clone(), self.token.clone(), self.fail_open);
        Box::pin(async move {
            let failed = |why: &str| if fail_open { roll_mcp::Verdict::Allow } else { roll_mcp::Verdict::Block(format!("the inspector {why}")) };
            let mut req = client.post(&url).json(&look);
            if let Some(t) = &token {
                req = req.bearer_auth(t);
            }
            let Ok(mut resp) = req.send().await else { return failed("didn't answer") };
            if !resp.status().is_success() {
                return failed("answered an error");
            }
            let mut body = Vec::new();
            while body.len() < 64 << 10 {
                match resp.chunk().await {
                    Ok(Some(c)) => body.extend_from_slice(&c),
                    Ok(None) => break,
                    Err(_) => return failed("didn't answer"),
                }
            }
            let Ok(answer) = serde_json::from_slice::<serde_json::Value>(&body) else { return failed("answered something else") };
            let reason = answer["reason"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(300).collect::<String>();
            match answer["action"].as_str() {
                Some("allow") => roll_mcp::Verdict::Allow,
                Some("block") => roll_mcp::Verdict::Block(if reason.is_empty() { "no reason given".into() } else { reason }),
                Some("note") if !reason.is_empty() => roll_mcp::Verdict::Note(reason),
                _ => failed("answered something else"),
            }
        })
    }
}

/// Approvals in chat: roll code's chat ops post and edit the cards, and send presses back to
/// roll-access (docs/permissions.md, "Approvals in chat").
pub fn chat(access: &Arc<Access>, code: &Arc<code_control::Code>) {
    let web = access.config.web_url.clone();
    let _ = access.chat.set(Arc::new(ChatCards { code: code.clone(), web }));
    let a = access.clone();
    code.on_access_decision(Arc::new(move |d: code_control::chatops::access::AccessDecision| {
        let a = a.clone();
        Box::pin(async move { a.decide_from_chat(d.approval, d.approve, d.by, d.install).await })
    }));
}

/// Leaked tokens: roll code reads what lands for roll grant secrets, and each live one is
/// revoked (docs/permissions.md, "Leaked tokens").
pub fn leaks(access: &Arc<Access>, code: &Arc<code_control::Code>) {
    let a = access.clone();
    code.on_leaked_secrets(Arc::new(move |text: String, at: String| {
        let found = roll_access::find_secrets(&text);
        if found.is_empty() {
            return 0;
        }
        a.revoke_leaked(&found, &at).map(|g| g.len()).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "revoking leaked tokens");
            0
        })
    }));
}

struct ChatCards {
    code: Arc<code_control::Code>,
    web: String,
}

/// The longest title a card gets (Discord cuts at 256).
const CARD_TITLE: usize = 250;

/// An approval as a chat card: who asks to do what and where, what would run, and the link. A title
/// too long is shortened, and said whole in the detail. One that shows less than the request does
/// ([`roll_access::partial`]) says so and has no yes on it.
fn card(web: &str, a: &roll_access::store::Approval) -> code_control::chatops::access::AccessCard {
    let title = roll_access::card_title(a);
    let query = a.query.as_deref().map(|q| format!("?{q}")).unwrap_or_default();
    let mut detail = format!("{} {}{query}", a.method, a.path);
    if let Some(t) = &a.tool {
        detail.push_str(&format!("  (MCP tool {t})"));
    }
    let partial = roll_access::partial(a);
    // Before what the request wrote: what Slack or Discord cuts, it cuts at the end.
    if partial {
        detail.push_str("\nNot all of it is shown here. Open it in roll to see what it does:");
    }
    detail.push_str(&format!("\n{}/dashboard/access/approvals?id={}", web.trim_end_matches('/'), a.id));
    let short = roll_access::shortened(&title, CARD_TITLE);
    if short != title {
        detail.push_str(&format!("\n{title}"));
    }
    // What the title leaves out: every resource when none is named, a folder, a key, and why a guard asks.
    for said in [roll_access::says_all(a)].into_iter().chain(roll_access::because(a)).filter(|s| !s.is_empty()) {
        detail.push_str(&format!("\n{said}"));
    }
    if !a.args.is_null() {
        let args = serde_json::to_string_pretty(&a.args).unwrap_or_default();
        let shown: String = args.chars().take(1500).collect();
        detail.push_str(&format!("\n{shown}{}", if shown.len() < args.len() { "\n… (cut)" } else { "" }));
    }
    let mention = |by: &str| by.strip_prefix("slack:").map_or(by.to_string(), |u| format!("<@{u}>"));
    // roll's policy asks several people: who has, and how many more.
    if a.state == "pending" && !a.gates.is_empty() {
        let more: usize = a.gates.iter().map(|g| usize::from(g.approvals).saturating_sub(g.approved)).sum();
        let by: Vec<String> = a.approved_by.iter().map(|b| mention(b)).collect();
        let so_far = match by.join(", ") {
            s if s.is_empty() => s,
            s if s.len() > 150 => format!("Approved by {} people; ", by.len()),
            s => format!("Approved by {s}; "),
        };
        detail = format!("{so_far}{more} more approval{} needed\n{detail}", if more == 1 { "" } else { "s" });
    }
    let approvers = if a.approved_by.is_empty() { a.decided_by.clone().unwrap_or_else(|| "someone".into()) } else { a.approved_by.join(", ") };
    let decided = match a.state.as_str() {
        "pending" => None,
        "approved" | "used" => Some((approvers, "approved".into())),
        "denied" => Some((a.decided_by.clone().unwrap_or_else(|| "someone".into()), "denied".into())),
        other => Some(("roll".into(), other.to_string())),
    };
    let decided = decided.map(|(by, what)| (by.split(", ").map(mention).collect::<Vec<_>>().join(", "), what));
    code_control::chatops::access::AccessCard {
        approval: a.id.clone(),
        title: short,
        detail,
        destructive: a.parts().iter().any(|p| matches!(p.action, "delete" | "deploy")),
        partial,
        decided,
    }
}

impl roll_access::ApprovalChat for ChatCards {
    fn post(&self, install: String, channel: String, a: roll_access::store::Approval) -> futures::future::BoxFuture<'static, Result<String, String>> {
        let (code, c) = (self.code.clone(), card(&self.web, &a));
        Box::pin(async move { code.post_access_card(&install, &channel, &c).await })
    }

    fn update(&self, install: String, channel: String, ts: String, a: roll_access::store::Approval) -> futures::future::BoxFuture<'static, Result<(), String>> {
        let (code, c) = (self.code.clone(), card(&self.web, &a));
        Box::pin(async move { code.update_access_card(&install, &channel, &ts, &c).await })
    }

    fn notice(&self, install: String, channel: String, text: String) -> futures::future::BoxFuture<'static, Result<(), String>> {
        let code = self.code.clone();
        Box::pin(async move { code.post_access_notice(&install, &channel, &text).await })
    }
}

/// roll code's MCP tools, fronted by `/v1/mcp` under product-prefixed names (`code_…`, `agents_…`).
/// roll-access's answer for roll code's searches across repos: which repos the request's grant may
/// read, decided as the gate's filter of the answer decides each of its items (`post_process`): the
/// grant's rules as the gate handed them on and the policy's guardrails for this caller, each repo
/// resolved as `Access::resource` resolves it (the product as the kind: its workspace projects too).
/// Never the person's session grant beside a token of theirs: the gate holds a token within it only
/// on a member product, and roll code isn't one (its rules hold none for roll code, so asking it
/// emptied every search a person's token made).
pub struct CodeReach(pub Arc<Access>);

impl code_control::GrantReach for CodeReach {
    fn reader(&self, ext: &axum::http::Extensions) -> Option<code_control::ext::RepoCheck> {
        use roll_auth::scope::{Action, Outcome, Target};
        let grant = roll_auth::Grant::on(ext)?.scope.clone();
        // Never read on this server: no repo is shown, as for one a guardrail might be about.
        let Ok(policy) = self.0.policy_now() else { return Some(Box::new(|_: &str| false)) };
        let admin = ext.get::<roll_auth::SignedIn>().is_some_and(|p| p.admin);
        let guard = roll_access::guardrails::Guard::new(&policy, ext.get::<roll_auth::AgentCall>().is_some(), policy.exempt_admins && admin);
        let access = self.0.clone();
        Some(Box::new(move |repo: &str| {
            let t = Target::One(access.resource("code", "code", repo));
            guard.keeps(&t, Action::Read) && grant.outcome(&t, Action::Read) == Outcome::Allow
        }))
    }
}

/// roll-access's answer for what roll previews writes into roll code for a grant (a bot asked on a
/// preview's change, a note's work item, a note resolved): whether the gate would let that grant
/// make roll code's own request for it now (`Access::acting_may`: the grant as it's stored, the
/// catalogue's row, the repo resolved as the gate resolves it, a person's token held within their
/// session only where the gate holds it). Never cached.
pub struct PreviewsGate(pub Arc<Access>);

#[async_trait::async_trait]
impl roll_previews::ports::Gate for PreviewsGate {
    async fn may(&self, grant: &str, agent: bool, method: &str, path: &str) -> bool {
        self.0.acting_may(grant, agent, method, path, None).await
    }
}

/// The MCP policy of roll code's own MCP server (`/v1/code/mcp`, code_control::mcp_flow and
/// mcp_policy): the policy's `flow_guard` and `flow_guard_acts`, `mcp_lockdown`, `mcp_read_only`,
/// `mcp_require_grant` and `agents_ask`, read as `/v1/mcp` reads them (`Access::policy_now`), and
/// each request's product and action as the catalogue gives them.
pub struct CodeFlow(pub Arc<Access>);

impl code_control::FlowPolicy for CodeFlow {
    /// Once read it's always answered (`Access::policy_now`), so what follows is asked of a policy.
    fn known(&self) -> bool {
        self.0.policy_now().is_ok()
    }

    fn on(&self) -> bool {
        self.0.policy_now().map_or(true, |p| p.flow_guard != roll_access::flow::FlowGuard::Off)
    }

    fn holds(&self, action: roll_auth::scope::Action) -> bool {
        self.0.policy_now().map_or(true, |p| p.flow_guard_acts.0.has(action))
    }

    fn about(&self, method: &str, path: &str, body: Option<&serde_json::Value>) -> Option<(&'static str, Vec<roll_auth::scope::Action>)> {
        let found = roll_access::catalog::by_path(method, path)?;
        let (row, params) = (found.row, found.params.unwrap_or_default());
        // Every one the gate would ask for: a repo made from GitHub is `admin`, and a write still.
        let raw = body.map(serde_json::Value::to_string);
        let raised = row.raised(method, &params, body, raw.as_deref().map(str::as_bytes), &axum::http::HeaderMap::new());
        let more = row.needs_too.map(|f| f(body.unwrap_or(&serde_json::Value::Null))).unwrap_or_default();
        Some((row.product, std::iter::once(row.action(method, &params, body)).chain(raised).chain(more).collect()))
    }

    fn lockdown(&self) -> bool {
        self.0.policy_now().map_or(true, |p| p.mcp_lockdown)
    }

    fn read_only(&self) -> bool {
        self.0.policy_now().map_or(true, |p| p.mcp_read_only)
    }

    fn require_grant(&self) -> bool {
        self.0.policy_now().map_or(true, |p| p.mcp_require_grant)
    }

    fn agents_ask(&self, product: &str, action: roll_auth::scope::Action) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        self.0.policy_now().map_or(true, |p| p.agent_asks(product, action, None, Some(now)))
    }
}

/// roll code's tools, fronted on `/v1/mcp`: `code` decides whether what a call read was public
/// (`code_control::mcp::call`).
pub struct CodeTools(pub std::sync::Arc<code_control::Code>);

/// roll code's tool name → the roll-wide one (roll-mcp's, which its own checks use too).
fn rename(name: &str) -> String {
    roll_mcp::fronted_name(name)
}

/// The catalogue's actions a roll code route can be (`roll_access::catalog`): its row's, or, when
/// its body decides (a land), any action, since the tool's body isn't known
/// here. A route with no row is the operator's and adds none.
fn route_actions(method: &str, route: &str) -> Vec<roll_auth::scope::Action> {
    use roll_access::catalog::Act;
    use roll_auth::scope::Action;
    let sample = route.split('/').map(|s| if s.starts_with('{') { "x" } else { s }).collect::<Vec<_>>().join("/");
    let Some(found) = roll_access::catalog::find(method, route, &sample) else { return Vec::new() };
    let row = found.row;
    let mut actions = match row.act {
        Act::Body(_) => Action::ALL.to_vec(),
        Act::ProductionIf(_) => vec![Action::Write, Action::Deploy],
        Act::Raw(_) => vec![Action::Write, Action::Delete],
        _ => vec![row.action(method, &found.params.unwrap_or_default(), None)],
    };
    if (row.admin_if.is_some() || row.admin_if_field.is_some()) && !actions.contains(&Action::Admin) {
        actions.push(Action::Admin);
    }
    actions
}

/// Every action a fronted roll code tool's routes can be (`code_control::mcp::ROUTES`), for
/// `_meta["roll/actions"]`: search mode runs it with the run tool its strongest needs, as it does
/// roll's own tools (docs/mcp.md, "Search mode").
fn code_tool_actions(name: &str) -> Vec<roll_auth::scope::Action> {
    let mut all = Vec::new();
    for (_, method, route) in code_control::mcp::ROUTES.iter().filter(|r| r.0 == name) {
        for a in route_actions(method, route) {
            if !all.contains(&a) {
                all.push(a);
            }
        }
    }
    all
}

/// Whether a route of a fronted roll code tool has a catalogue row that `f` holds for.
fn code_tool_row(name: &str, f: impl Fn(&roll_access::catalog::Row) -> bool) -> bool {
    code_control::mcp::ROUTES.iter().filter(|r| r.0 == name).any(|(_, method, route)| {
        let sample = route.split('/').map(|s| if s.starts_with('{') { "x" } else { s }).collect::<Vec<_>>().join("/");
        roll_access::catalog::find(method, route, &sample).is_some_and(|found| f(found.row))
    })
}

/// roll code's tools as `/v1/mcp` lists them ([`CodeTools`]).
fn code_tools() -> Vec<Value> {
    code_control::mcp::tools()
        .iter()
        .cloned()
        .map(|mut t| {
            use roll_auth::scope::Action;
            let name = t["name"].as_str().unwrap_or_default().to_string();
            let new = rename(&name);
            let product = if new.starts_with("agents_") { "agents" } else { "code" };
            t["name"] = Value::String(new);
            let actions = code_tool_actions(&name);
            let names: Vec<&str> = actions.iter().map(|a| a.as_str()).collect();
            t["_meta"] = serde_json::json!({ "roll/product": product, "roll/fronts": format!("roll code's {name}"), "roll/actions": names });
            // The flow guard holds it after outside text whatever the policy's acts (a bot's
            // instructions), or counts it as sending data out when where its text lands is public
            // (a row's `lands`): it keeps the approval argument.
            if code_tool_row(&name, |r| r.flow_holds.is_some()) {
                t["_meta"]["roll/flow_holds"] = Value::Bool(true);
            }
            if code_tool_row(&name, |r| r.lands.is_some()) {
                t["_meta"]["roll/lands"] = Value::Bool(true);
            }
            // As roll's own tools: a delete or a deploy (landing ships to the default branch) is
            // destructive for clients that read hints, and so is an agents tool that needs admin (a
            // machine's command).
            if actions.iter().any(|a| matches!(a, Action::Delete | Action::Deploy) || (product == "agents" && *a == Action::Admin)) {
                t["annotations"]["destructiveHint"] = Value::Bool(true);
            }
            if let Some(props) = t["inputSchema"]["properties"].as_object_mut() {
                props.insert("approval".into(), serde_json::json!({ "type": "string", "description": "apr_… from an approval_pending answer: waits, then runs" }));
            }
            t
        })
        .collect()
}

impl roll_mcp::ToolSet for CodeTools {
    fn tools(&self) -> Vec<Value> {
        code_tools()
    }

    fn call(&self, api: axum::Router, headers: axum::http::HeaderMap, extensions: axum::http::Extensions, name: String, mut args: Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> {
        let code = self.0.clone();
        Box::pin(async move {
            // Each listed name's roll code tool, named once.
            static ORIGINAL: std::sync::LazyLock<std::collections::HashMap<String, &'static str>> =
                std::sync::LazyLock::new(|| code_control::mcp::tools().iter().filter_map(|t| t["name"].as_str()).map(|n| (rename(n), n)).collect());
            let Some(original) = ORIGINAL.get(&name).map(|n| n.to_string()) else {
                return serde_json::json!({ "content": [{ "type": "text", "text": format!("unknown tool {name}") }], "isError": true });
            };
            if let Some(o) = args.as_object_mut() {
                o.remove("approval");
            }
            code_control::mcp::call(&code, &api, &headers, Some(&extensions), &original, &args).await
        })
    }
}

#[cfg(test)]
mod tests {
    /// People read a vhost's name, whichever of the two a request has, until it could be a stranger's.
    #[tokio::test]
    async fn a_vhost_goes_by_its_name_for_as_long_as_that_is_good() {
        let b = mq_core::Broker::start(Default::default(), mq_core::meta::MemMeta::new(), mq_core::log::MemStore::new()).await.unwrap();
        b.make_vhost(mq_core::vhost::VHostInfo { name: "shop".into(), ..Default::default() }, None).await.unwrap();
        let id = b.vhost_info("shop").unwrap().id.unwrap();
        for given in ["shop", id.as_str()] {
            assert_eq!(super::vhost_names(&b, given), Some(("shop".into(), Some(id.clone()))));
        }
        b.meta.put("vhost_ids", "opened", &serde_json::json!({ "at": 1 })).await.unwrap();
        b.apply_change("vhost_ids", "opened").await.unwrap();
        for given in ["shop", id.as_str()] {
            assert_eq!(super::vhost_names(&b, given), Some((id.clone(), None)));
        }
        assert_eq!(super::vhost_names(&b, "nowhere"), None);
    }

    /// A chat card has Approve on it only when it shows who asks to do what, to which thing, where. A
    /// long name is shortened in the title and said whole under it; what doesn't fit takes the yes away.
    #[test]
    fn a_card_that_cant_show_all_of_it_has_no_approve() {
        use roll_access::carries::Carried;
        let asked = |name: &str, args: serde_json::Value| roll_access::store::Approval {
            id: "apr_a".into(),
            grant_name: "ci".into(),
            product: "storage".into(),
            action: "delete".into(),
            resource: Some(name.into()),
            environment: Some("production".into()),
            method: "DELETE".into(),
            route: "/v1/things/{id}".into(),
            path: format!("/v1/things/{name}"),
            args,
            state: "pending".into(),
            ..Default::default()
        };
        let card = |a| super::card("https://roll.test", &roll_access::outward(a));
        let none = serde_json::Value::Null;
        // A bot's card is made of the same, with the path itself: the route names no thing in it.
        let bots = crate::platform::for_card(&roll_access::store::Approval { flow: Some("it read outside text".into()), ..asked("site", none.clone()) }).unwrap();
        assert_eq!((bots["partial"].as_bool(), bots["method"].as_str(), bots["path"].as_str()), (Some(false), Some("DELETE"), Some("/v1/things/site")), "{bots}");
        assert!(bots["because"].as_str().is_some_and(|b| b.contains("for an hour")), "{bots}");
        // What it does is said in the words of the tool that calls that route, and no other's.
        let does = |tool: &str| {
            let a = roll_access::store::Approval { tool: Some(tool.into()), product: "redis".into(), route: "/v1/redis/databases/{id}".into(), path: "/v1/redis/databases/rds_1".into(), ..asked("rds_1", none.clone()) };
            crate::platform::for_card(&a).unwrap()["does"].clone()
        };
        assert_eq!((does("redis_delete_database"), does("redis_command")), (serde_json::json!("Delete a Redis database"), none.clone()));
        let c = card(asked("site", none.clone()));
        assert!(!c.partial && c.title == "ci wants to delete storage site in production" && c.detail.contains("/v1/things/site"), "{c:?}");
        // Too long for a title: its end stays there, all of it is in the detail.
        let name = format!("{}-live", "b".repeat(120));
        let c = card(roll_access::store::Approval { grant_name: "g".repeat(150), ..asked(&name, none.clone()) });
        assert!(!c.partial && c.title.chars().count() <= 250 && c.title.contains('…') && c.title.ends_with("-live in production") && c.detail.contains(&format!("delete storage {name} in production")), "{c:?}");
        // What it can't show, or doesn't: no yes.
        let hidden = [
            asked("site", serde_json::json!({ "a": "x".repeat(1600), "force": true })),
            asked("site", serde_json::json!({ "sql": "[redacted, 40 bytes]" })),
            asked("a site\nApproved by ana", none.clone()),
            asked("site\u{202e}", none.clone()),
            roll_access::store::Approval { query: Some("name=site".into()), ..asked("site", none.clone()) },
            roll_access::store::Approval { carries: vec![Carried { says: "sent with roll-callback".into(), value: Some("https://a.test/done".into()) }], ..asked("site", none.clone()) },
        ];
        for a in hidden {
            let bots = crate::platform::for_card(&a).unwrap();
            assert_eq!(bots["partial"], true, "a bot's card, whoever makes it, says so too: {bots}");
            let c = card(a);
            assert!(c.partial && c.detail.contains("Open it in roll") && !c.title.contains('\n'), "{c:?}");
        }
        // What roll has words for is said in the title, with a yes.
        let c = card(roll_access::store::Approval { carries: vec![Carried { says: "in the storage account media".into(), value: None }], ..asked("site", none) });
        assert!(!c.partial && c.title.ends_with("; in the storage account media"), "{c:?}");
        // What the title doesn't say, and what a guard's yes lets through after it.
        let c = card(roll_access::store::Approval { summary: "asks to delete every storage resource in every environment for 1h".into(), flow: Some("it read outside text".into()), ..asked("site", serde_json::Value::Null) });
        assert!(!c.partial && c.detail.contains("every storage resource in every environment") && c.detail.contains("it read outside text. Approving lets this destination through for an hour"), "{c:?}");
        // One yes for several things: where each is, or no yes.
        let also: roll_auth::scope::Rule = serde_json::from_value(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_a" }], "environments": ["staging"], "actions": { "reveal": "allow" } })).unwrap();
        let two = |folder: &str| roll_access::store::Approval { also: Some(also.clone()), summary: format!("delete storage site, and reveal secrets prj_a in staging:{folder}"), ..asked("site", serde_json::Value::Null) };
        assert_eq!(crate::platform::for_card(&two("/db")).unwrap()["covers"], "delete storage site, and reveal secrets prj_a in staging:/db");
        let c = card(two("/db"));
        assert!(!c.partial && c.title.ends_with(", and reveal secrets prj_a in staging") && c.detail.ends_with("in staging:/db"), "{c:?}");
        let c = card(two(&format!("/{}", "b".repeat(2400))));
        assert!(c.partial && c.detail.find("approvals?id=apr_a") < c.detail.find("staging:/b"), "{c:?}");
    }

    #[test]
    fn code_tools_get_product_names() {
        assert_eq!(super::rename("search_code"), "code_search");
        assert_eq!(super::rename("land"), "code_land");
        assert_eq!(super::rename("list_agent_machines"), "agents_list_machines");
        assert_eq!(super::rename("respond_agent_request"), "agents_respond_request");
    }

    /// docs/mcp.md, "Search mode": every fronted roll code tool carries the catalogue's actions of
    /// the routes it calls, so search mode runs a delete, deploy, admin or reveal one only with
    /// roll_run_destructive, as it does roll's own; a route's own action is never missing, and
    /// every route it calls has a row (or is the operator's alone).
    #[test]
    fn fronted_code_tools_carry_their_routes_actions() {
        use roll_access::catalog;
        use roll_mcp::search::Risk;
        let tools = super::code_tools();
        assert_eq!(tools.len(), code_control::mcp::tools().len());
        for t in &tools {
            let name = t["_meta"]["roll/fronts"].as_str().unwrap().trim_start_matches("roll code's ");
            let listed: Vec<&str> = t["_meta"]["roll/actions"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
            let routes: Vec<_> = code_control::mcp::ROUTES.iter().filter(|r| r.0 == name).collect();
            assert!(!routes.is_empty(), "{name} calls no route in code_control::mcp::ROUTES");
            let mut risky = false;
            for (_, method, route) in routes {
                let sample = route.split('/').map(|s| if s.starts_with('{') { "x" } else { s }).collect::<Vec<_>>().join("/");
                let Some(found) = catalog::find(method, route, &sample) else {
                    assert!(catalog::OPERATOR_ONLY.iter().any(|(r, _)| r == route), "{name}: {method} {route} has no catalogue row");
                    continue;
                };
                let own = match found.row.act {
                    catalog::Act::Body(_) => None,
                    _ => Some(found.row.action(method, &[], None)),
                };
                risky |= own.is_none_or(|a| matches!(a.as_str(), "delete" | "deploy" | "admin" | "reveal"));
                if let Some(a) = own {
                    assert!(listed.contains(&a.as_str()), "{name}: {method} {route} is {} in the catalogue, the tool says {listed:?}", a.as_str());
                }
            }
            if risky {
                assert_eq!(Risk::of(t), Risk::Destructive, "{name} ({listed:?}) runs only with roll_run_destructive");
            }
            assert!(!(t["annotations"]["readOnlyHint"] == true && t["annotations"]["destructiveHint"] == true), "{name} is read-only and destructive");
        }
        // The review's cases (2026-12-12): admin and deploy tools never run with roll_run.
        let run = |n: &str| Risk::of(tools.iter().find(|t| t["name"] == n).unwrap_or_else(|| panic!("no {n}"))).run();
        for n in ["code_set_bot_access", "code_make_bot", "code_enqueue_change", "code_land", "agents_publish_thread"] {
            assert_eq!(run(n), roll_mcp::search::RUN_DESTRUCTIVE, "{n}");
        }
        assert_eq!(run("code_read_file"), roll_mcp::search::RUN_READ);
        let land = tools.iter().find(|t| t["name"] == "code_land").unwrap();
        assert_eq!(land["annotations"]["destructiveHint"], true, "landing ships to the default branch");
    }

    /// A metadata-only connection hides roll code's data tools by their fronted names: each is one
    /// roll code fronts (`search_code` is `code_search`; `search` and `fetch` keep theirs).
    #[test]
    fn metadata_mode_names_code_tools_that_exist() {
        let names: Vec<String> = code_control::mcp::tools().iter().map(|t| super::rename(t["name"].as_str().unwrap())).collect();
        for n in roll_mcp::tools::CODE_DATA {
            assert!(names.iter().any(|m| m == n), "roll_mcp::tools::CODE_DATA names {n}, which roll code doesn't front");
        }
    }

    /// roll code's own MCP server keeps the flow guard's marks itself (code_control::mcp_flow): the
    /// same tools mark, for the same hour, and its refusal says what roll-access's would.
    #[test]
    fn code_mcp_flow_guard_mirrors_roll_access() {
        use code_control::mcp_flow as ours;
        let sorted = |names: Vec<String>| {
            let mut n = names;
            n.sort();
            n
        };
        let fronted = |names: &[&str]| sorted(names.iter().map(|n| super::rename(n)).collect());
        let theirs = |names: &[&str]| sorted(names.iter().map(|n| n.to_string()).collect());
        assert_eq!(fronted(ours::DATA), theirs(roll_mcp::tools::CODE_DATA));
        assert_eq!(fronted(ours::TRANSCRIPTS), theirs(roll_mcp::tools::CODE_TRANSCRIPTS));
        assert_eq!((ours::WINDOW_MS, ours::REFUSED), (roll_access::flow::WINDOW_MS, roll_access::flow::REFUSED));
        assert_eq!(ours::why("u", "p", "c"), roll_access::flow::why("u", "p", "c"));
        assert_eq!(ours::why_acts("u", "c"), roll_access::flow::why_acts("u", "c"));
        assert_eq!(ours::why_held("u", "c"), roll_access::flow::why_held("u", "c"));
        // The routes held whatever the policy's acts: roll code's own, as the catalogue marks them.
        let theirs: Vec<(String, String, String)> = roll_access::catalog::rows()
            .iter()
            .filter_map(|r| r.flow_holds.filter(|_| r.route.starts_with("/v1/code/")).map(|w| (r.method.to_string(), r.route.to_string(), w.to_string())))
            .collect();
        let ours: Vec<(String, String, String)> = ours::HELD.iter().map(|(m, r, w)| (m.to_string(), r.to_string(), w.to_string())).collect();
        assert_eq!(ours, theirs);
        // The routes whose text lands somewhere anyone reads: roll code's own, as the catalogue
        // marks them (a turn's message to a teammate is roll code's alone: no grant sends one).
        let mut theirs: Vec<&str> = roll_access::catalog::rows().iter().filter(|r| r.lands.is_some() && r.route.starts_with("/v1/code/")).map(|r| r.route).collect();
        let mut ours: Vec<&str> = ours::LANDS.iter().filter(|(_, _, p)| *p != ours::Place::Turn).map(|(_, r, _)| *r).collect();
        for v in [&mut theirs, &mut ours] {
            v.sort();
            v.dedup();
        }
        assert_eq!(ours, theirs);
        // Its refusal of what the policy's agents_ask covers names the gate's kind, in its words.
        use code_control::mcp_policy as policy;
        let kind = roll_access::decided::AskKind::AgentsAsk;
        assert_eq!((serde_json::json!(policy::AGENTS_ASK), policy::AGENTS_ASK_WHY), (serde_json::to_value(kind).unwrap(), kind.words()));
    }

    /// What roll code's own MCP server is told a request needs (`agents_ask` and the flow guard):
    /// all of it, not only the strongest.
    #[test]
    fn roll_codes_mcp_server_is_told_every_action() {
        use code_control::FlowPolicy;
        use roll_auth::scope::Action::{Admin, Write};
        let dir = tempfile::tempdir().unwrap();
        let access = roll_access::Access::open(&code_sql::Target::Sqlite(dir.path().join("access.db")), Default::default(), Default::default(), Default::default()).unwrap();
        let flow = super::CodeFlow(access);
        let github = serde_json::json!({ "owner": "acme", "name": "web", "source": { "installation": 1, "full_name": "acme/web" } });
        assert_eq!(flow.about("POST", "/v1/code/repos", Some(&github)), Some(("code", vec![Admin, Write])));
        let everywhere = serde_json::json!({ "text": "we deploy on Fridays" });
        assert_eq!(flow.about("POST", "/v1/code/agents/acme/bots/rollie/memory", Some(&everywhere)), Some(("agents", vec![Admin, Write])));
        assert_eq!(flow.about("POST", "/v1/code/repos/acme/web/work", Some(&serde_json::json!({ "title": "x" }))), Some(("code", vec![Write])));
    }

    /// A workflow may need roll code's tools by their fronted names: each is one roll code has.
    #[test]
    fn workflows_need_code_tools_that_exist() {
        let names: Vec<String> = code_control::mcp::tools().iter().map(|t| super::rename(t["name"].as_str().unwrap())).collect();
        for n in roll_mcp::prompts::FRONTED {
            assert!(names.iter().any(|m| m == n), "roll_mcp::prompts::FRONTED names {n}, which roll code doesn't front");
        }
    }

    /// An output schema (roll-mcp's output-schemas.json, learned by the sweep) names a tool roll
    /// lists, as itself or as roll code's fronted name, and describes an object.
    #[test]
    fn output_schemas_name_listed_tools() {
        let mut names: Vec<String> = code_control::mcp::tools().iter().map(|t| super::rename(t["name"].as_str().unwrap())).collect();
        names.extend(roll_mcp::tools::all().iter().map(|t| t.name.to_string()));
        for n in roll_mcp::output::names() {
            assert!(names.iter().any(|m| m == n), "output-schemas.json has {n}, which no tool is: rerun `pnpm test:mcp-sweep --record`");
            assert_eq!(roll_mcp::output::schema(n).unwrap()["type"], "object", "{n}'s output schema");
        }
    }
}

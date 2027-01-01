//! `roll projects …` and `roll invites …`: a workspace project's members, invites and roles
//! (docs/members.md). Accepting an invite is a signed-in person's own, so `roll invites` opens the
//! dashboard for it.

use crate::{Api, ago, s};
use anyhow::bail;
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Projects {
    /// A project's members (`list`, `invite`, `set-role`, `remove`).
    #[command(subcommand)]
    Members(Members),
    /// Leave a project (its last owner can't).
    Leave {
        /// A workspace project (id or name); default: your one project.
        #[arg(long, short)]
        project: Option<String>,
    },
    /// A project's pending invites (`list`, `revoke`).
    #[command(subcommand)]
    Invites(ProjectInvites),
    /// The built-in roles and what each may do.
    Roles,
    /// A project's time-boxed elevation policy: shown, or changed with any flag (an admin's).
    ///   roll projects elevation-policy -p shop --enable --approvals 1 --approver role:admin --max 8h
    ElevationPolicy(Box<ElevationPolicy>),
    /// Share one thing of a project (a database, a search cluster, an app) with another project,
    /// without the rest. It stays where it is, and you go on paying for it.
    ///   roll projects share postgres prj_orders --with analytics --access use
    Share {
        /// postgres, redis, sqlite, mysql, search, mcp_upstream or service (an app).
        kind: String,
        /// Its id.
        id: String,
        /// The other project (id or name): one you're an admin of.
        #[arg(long)]
        with: String,
        /// view: its people see it. use: they read and write it too, by their role in their project.
        #[arg(long, default_value = "view", value_parser = ["view", "use"])]
        access: String,
        /// The project it belongs to (id or name); default: the one it's in.
        #[arg(long, short)]
        project: Option<String>,
    },
    /// Stop sharing one thing with a project.
    Unshare {
        kind: String,
        id: String,
        #[arg(long)]
        with: String,
        #[arg(long, short)]
        project: Option<String>,
    },
}

#[derive(clap::Args)]
pub struct ElevationPolicy {
    #[arg(long, short)]
    project: Option<String>,
    /// Let members ask (off until an admin turns it on).
    #[arg(long, conflicts_with = "disable")]
    enable: bool,
    #[arg(long)]
    disable: bool,
    /// Approvals an elevation needs (1–10).
    #[arg(long)]
    approvals: Option<u8>,
    /// Approvals when it reaches a protected environment, or names none (1–10).
    #[arg(long)]
    protected_approvals: Option<u8>,
    /// Who approves, replacing the list: role:admin, role:owner, group:grp_…, usr_… (repeat it).
    #[arg(long = "approver")]
    approvers: Vec<String>,
    /// The longest elevation: 15m, 1h, 4h, 8h or 1d.
    #[arg(long)]
    max: Option<String>,
    /// What may be asked for: developer, admin.
    #[arg(long, value_delimiter = ',')]
    roles: Vec<String>,
}

// `roll access`: one home for reading and changing access (docs/permissions.md, "One CLI home").
// `who-can`, `policy`, `audit` and `sinks` were `roll token who-can`, `roll token policy`,
// `roll mcp audit` and `roll mcp sinks`, which still work, hidden from help.
#[derive(Subcommand)]
pub enum Access {
    /// Ask for a role on a project for a while, with a reason. Asking takes your session: this
    /// opens the dashboard's request sheet filled in. With --wait, it then waits (with your login)
    /// until it starts or is denied.
    ///   roll access request -p shop --role admin --env production --for 1h --reason "rotate the leaked key" --wait
    Request {
        #[arg(long, short)]
        project: Option<String>,
        /// developer or admin.
        #[arg(long, default_value = "admin")]
        role: String,
        /// One environment (none: every environment).
        #[arg(long)]
        env: Option<String>,
        /// 15m, 1h, 4h, 8h or 1d (within the project's policy).
        #[arg(long = "for", default_value = "1h")]
        length: String,
        /// Why: the approvers read it.
        #[arg(long)]
        reason: String,
        /// Wait until it starts or is denied (at most a day).
        #[arg(long)]
        wait: bool,
    },
    /// Your elevations, and those you may decide (state: pending, active, ended, denied, expired).
    #[command(alias = "list", alias = "ls")]
    Elevations {
        #[arg(long, short)]
        project: Option<String>,
        /// Only your own.
        #[arg(long)]
        mine: bool,
        #[arg(long)]
        state: Option<String>,
    },
    /// End an elevation now (or withdraw one still waiting).
    End {
        id: String,
        #[arg(long)]
        why: Option<String>,
    },
    /// What a change would do to the last days' requests (admin): each request whose decision
    /// would differ. Changes nothing.
    ///   roll access simulate --token tok_x --rules rules.json --days 14
    ///   roll access simulate --policy policy.json      (any of never, agents_ask, flow_guard, unusual)
    ///   roll access simulate --policy policy.json --replace
    /// A policy file's lists (never, agents_ask) are added to the policy's; --replace replaces them.
    Simulate {
        /// The token whose rules change (with --rules).
        #[arg(long, requires = "rules", conflicts_with = "policy")]
        token: Option<String>,
        /// A JSON file of the token's new rules.
        #[arg(long, requires = "token")]
        rules: Option<std::path::PathBuf>,
        /// A JSON file of a policy change: never, agents_ask, flow_guard or unusual. Its lists'
        /// entries are added to the policy's (with --replace, they replace them).
        #[arg(long, required_unless_present = "token")]
        policy: Option<std::path::PathBuf>,
        /// The policy file's lists replace the policy's (removals included), rather than adding to them.
        #[arg(long, requires = "policy")]
        replace: bool,
        /// Days of requests to replay (1-90).
        #[arg(long, default_value_t = 7)]
        days: i64,
        /// Rows to read at most.
        #[arg(long)]
        max: Option<usize>,
    },
    WhoCan(crate::access::WhoCan),
    Policy(Box<crate::access::AccessPolicy>),
    Audit(Box<crate::access::Audit>),
    Sinks(crate::access::Sinks),
    /// People's credentials (an admin's).
    #[command(subcommand)]
    People(AccessPeople),
}

#[derive(Subcommand)]
pub enum AccessPeople {
    /// Cut a person off at once without disabling them: every token, `roll login`, MCP connection
    /// and machine client of theirs is revoked, their pending approvals close, their sessions end,
    /// and so do their own sign-ins to the MCP gateway's upstreams, their roll code tokens and
    /// their agent machines' links. Safe to run again.
    ///   roll access people revoke ada --why "laptop stolen"
    Revoke {
        /// A `usr_…` id or a handle.
        user: String,
        /// Why: it's on every revoked token and in the audit log.
        #[arg(long)]
        why: String,
        /// Leave their sessions signed in (only their credentials end).
        #[arg(long)]
        keep_sessions: bool,
    },
}

#[derive(Subcommand)]
pub enum Members {
    /// Who is in the project, with their roles.
    #[command(alias = "ls")]
    List {
        #[arg(long, short)]
        project: Option<String>,
    },
    /// Invite an email address: they accept by signing in (the link is printed once).
    Invite {
        email: String,
        /// viewer, developer, admin or owner (never more than your own role).
        #[arg(long, default_value = "developer")]
        role: String,
        /// A developer's environments, where the role applies in full (default: every environment
        /// that isn't protected).
        #[arg(long = "env", value_delimiter = ',')]
        environments: Vec<String>,
        #[arg(long, short)]
        project: Option<String>,
    },
    /// Change a member's role (a `usr_…` id or a handle).
    SetRole {
        user: String,
        #[arg(long)]
        role: String,
        #[arg(long = "env", value_delimiter = ',')]
        environments: Vec<String>,
        #[arg(long, short)]
        project: Option<String>,
    },
    /// Take a member out of the project: their tokens confined to it are revoked.
    #[command(alias = "rm")]
    Remove {
        user: String,
        #[arg(long, short)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ProjectInvites {
    #[command(alias = "ls")]
    List {
        #[arg(long, short)]
        project: Option<String>,
    },
    /// Revoke a pending invite (`pin_…`): its link stops working.
    Revoke {
        id: String,
        #[arg(long, short)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum Invites {
    /// Where your invites wait: the dashboard (they're your session's, never a token's).
    #[command(alias = "ls")]
    List,
    /// Accept an invite: opens it in the dashboard, where you sign in.
    Accept { token: String },
    /// Decline an invite: opens it in the dashboard.
    Decline { token: String },
}

/// A project by id or name; none named: the caller's only project.
async fn project_id(api: &Api, p: Option<&str>) -> anyhow::Result<String> {
    if let Some(p) = p.filter(|p| p.starts_with("prj_")) {
        return Ok(p.to_string());
    }
    let all = api.get("/v1/workspace/projects").await?;
    let list: Vec<&Value> = all.as_array().into_iter().flatten().collect();
    match (p, list.as_slice()) {
        (Some(name), _) => match list.iter().find(|x| x["name"] == name) {
            Some(x) => Ok(s(&x["id"])),
            None => bail!("no workspace project {name}"),
        },
        (None, [one]) => Ok(s(&one["id"])),
        (None, []) => bail!("you're in no workspace project"),
        (None, many) => bail!("say which project with --project: {}", many.iter().map(|p| s(&p["name"])).collect::<Vec<_>>().join(", ")),
    }
}

/// The project (id or name) that `kind id` is shared from: `p`, or the one whose canvas it's on as its own.
async fn source_of(api: &Api, p: Option<&str>, kind: &str, id: &str) -> anyhow::Result<String> {
    if p.is_some() {
        return project_id(api, p).await;
    }
    let all = api.get("/v1/workspace/projects").await?;
    let own = |c: &Value| c["kind"] == kind && c["ref"] == id && c["shared_from"].is_null();
    match all.as_array().into_iter().flatten().find(|x| x["resources"].as_array().into_iter().flatten().any(own)) {
        Some(x) => Ok(s(&x["id"])),
        None => bail!("no project of yours has {kind} {id}: say which with --project"),
    }
}

/// A member by `usr_…` id or handle.
async fn user_id(api: &Api, project: &str, user: &str) -> anyhow::Result<String> {
    if user.starts_with("usr_") {
        return Ok(user.to_string());
    }
    let ms = api.get(&format!("/v1/workspace/projects/{project}/members")).await?;
    match ms.as_array().into_iter().flatten().find(|m| m["handle"] == user) {
        Some(m) => Ok(s(&m["user"])),
        None => bail!("{user} isn't a member of this project"),
    }
}

fn envs(e: Vec<String>) -> Value {
    if e.is_empty() { Value::Null } else { json!(e) }
}

fn print_member(m: &Value) {
    let envs = m["environments"].as_array().map(|e| e.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default();
    let note = if m["inactive"].as_bool() == Some(true) { "  (can't sign in)" } else { "" };
    println!("{:<20} {:<10} {:<24} {} {}{note}", s(&m["handle"]), s(&m["role"]), envs, s(&m["user"]), ago(m["added_at"].as_i64().unwrap_or(0)));
}

/// The dashboard's invites page for `token` (`ROLL_WEB_URL`, else the API's own origin).
fn invites_page(api: &Api, token: Option<&str>) -> String {
    let web = std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| api.base.clone());
    let web = web.trim_end_matches('/');
    match token {
        Some(t) => format!("{web}/dashboard/invites?token={t}"),
        None => format!("{web}/dashboard/invites"),
    }
}

pub async fn projects(api: &Api, as_json: bool, cmd: Projects) -> anyhow::Result<()> {
    let out = match cmd {
        Projects::Members(Members::List { project }) => {
            let p = project_id(api, project.as_deref()).await?;
            let v = api.get(&format!("/v1/workspace/projects/{p}/members")).await?;
            if !as_json {
                v.as_array().into_iter().flatten().for_each(print_member);
                return Ok(());
            }
            v
        }
        Projects::Members(Members::Invite { email, role, environments, project }) => {
            let p = project_id(api, project.as_deref()).await?;
            let v = api.post(&format!("/v1/workspace/projects/{p}/invites"), json!({ "email": email, "role": role, "environments": envs(environments) })).await?;
            if !as_json {
                println!("invited {} as {} ({}): the link works once, for 7 days, for that address only:\n{}", s(&v["email"]), s(&v["role"]), s(&v["id"]), s(&v["url"]));
                return Ok(());
            }
            v
        }
        Projects::Members(Members::SetRole { user, role, environments, project }) => {
            let p = project_id(api, project.as_deref()).await?;
            let u = user_id(api, &p, &user).await?;
            let v = api.call(reqwest::Method::PATCH, &format!("/v1/workspace/projects/{p}/members/{u}"), Some(json!({ "role": role, "environments": envs(environments) }))).await?;
            if !as_json {
                print_member(&v);
                return Ok(());
            }
            v
        }
        Projects::Members(Members::Remove { user, project }) => {
            let p = project_id(api, project.as_deref()).await?;
            let u = user_id(api, &p, &user).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/workspace/projects/{p}/members/{u}"), None).await?;
            if !as_json {
                println!("removed {user}");
                return Ok(());
            }
            json!({ "removed": u })
        }
        Projects::Leave { project } => {
            let p = project_id(api, project.as_deref()).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/workspace/projects/{p}/members/me"), None).await?;
            if !as_json {
                println!("left {p}");
                return Ok(());
            }
            json!({ "left": p })
        }
        Projects::Invites(ProjectInvites::List { project }) => {
            let p = project_id(api, project.as_deref()).await?;
            let v = api.get(&format!("/v1/workspace/projects/{p}/invites")).await?;
            if !as_json {
                for i in v.as_array().into_iter().flatten() {
                    println!("{:<18} {:<32} {:<10} {}", s(&i["id"]), s(&i["email"]), s(&i["role"]), ago(i["created_at"].as_i64().unwrap_or(0)));
                }
                return Ok(());
            }
            v
        }
        Projects::Invites(ProjectInvites::Revoke { id, project }) => {
            let p = project_id(api, project.as_deref()).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/workspace/projects/{p}/invites/{id}"), None).await?;
            if !as_json {
                println!("revoked {id}");
                return Ok(());
            }
            json!({ "revoked": id })
        }
        Projects::Share { kind, id, with, access, project } => {
            let p = source_of(api, project.as_deref(), &kind, &id).await?;
            let to = project_id(api, Some(&with)).await?;
            let v = api.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{p}/resources/{kind}/{}/shares/{to}", crate::apps::enc(&id)), Some(json!({ "access": access }))).await?;
            if !as_json {
                println!("{kind} {id} is shared with {} ({})", s(&v["name"]), s(&v["access"]));
                return Ok(());
            }
            v
        }
        Projects::Unshare { kind, id, with, project } => {
            let p = source_of(api, project.as_deref(), &kind, &id).await?;
            let to = project_id(api, Some(&with)).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/workspace/projects/{p}/resources/{kind}/{}/shares/{to}", crate::apps::enc(&id)), None).await?;
            if !as_json {
                println!("{kind} {id} isn't shared with {with} any more: change its password if somebody there copied it");
                return Ok(());
            }
            json!({ "kind": kind, "ref": id, "with": to })
        }
        Projects::ElevationPolicy(e) => {
            let p = project_id(api, e.project.as_deref()).await?;
            let path = format!("/v1/workspace/projects/{p}/elevation-policy");
            let mut v = api.get(&path).await?;
            let changes = e.enable || e.disable || e.approvals.is_some() || e.protected_approvals.is_some() || !e.approvers.is_empty() || e.max.is_some() || !e.roles.is_empty();
            if changes {
                if e.enable || e.disable {
                    v["enabled"] = json!(e.enable);
                }
                if let Some(n) = e.approvals {
                    v["approvals"] = json!(n);
                }
                if let Some(n) = e.protected_approvals {
                    v["protected_approvals"] = json!(n);
                }
                if !e.approvers.is_empty() {
                    v["approvers"] = json!(e.approvers);
                }
                if let Some(m) = e.max {
                    v["max_for"] = json!(m);
                }
                if !e.roles.is_empty() {
                    v["roles"] = json!(e.roles);
                }
                v = api.call(reqwest::Method::PUT, &path, Some(v)).await?;
            }
            if !as_json {
                println!("elevation: {}", if v["enabled"] == true { "on" } else { "off" });
                println!("approvals: {} ({} where protected)", v["approvals"], v["protected_approvals"]);
                println!("approvers: {}", v["approvers"].as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(", "));
                println!("longest:   {}", s(&v["max_for"]));
                println!("roles:     {}", v["roles"].as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(", "));
                return Ok(());
            }
            v
        }
        Projects::Roles => {
            let v = api.get("/v1/workspace/roles").await?;
            if !as_json {
                for r in v["roles"].as_array().into_iter().flatten() {
                    let what: Vec<String> = r["rules"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|rule| {
                            let actions: Vec<String> = rule["actions"].as_object().map(|a| a.keys().cloned().collect()).unwrap_or_default();
                            let only = match (&rule["environments"], rule["unprotected"].as_bool()) {
                                (Value::Array(e), _) => format!(" in {}", e.iter().map(s).collect::<Vec<_>>().join(",")),
                                (_, Some(true)) => " where not protected".into(),
                                _ => String::new(),
                            };
                            format!("{}: {}{only}", s(&rule["product"]), actions.join(" "))
                        })
                        .collect();
                    println!("{:<10} {}", s(&r["role"]), what.join("; "));
                }
                return Ok(());
            }
            v
        }
    };
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

pub(crate) fn web(api: &Api) -> String {
    std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| api.base.clone()).trim_end_matches('/').to_string()
}

fn print_elevation(e: &Value) {
    let at = e["environment"].as_str().map(|v| format!(" ({v})")).unwrap_or_default();
    let when = match e["state"].as_str() {
        Some("active") => format!("until {}", until(e["until"].as_i64().unwrap_or(0))),
        // A token's ask: its person confirms it, signed in, before approvers see it.
        Some("unconfirmed") => format!("confirm it in your session: {}", s(&e["confirm_url"])),
        Some("pending") => {
            let gates: Vec<String> = e["gates"].as_array().into_iter().flatten().map(|g| format!("{}/{}", g["approved"], g["approvals"])).collect();
            format!("approvals {}", gates.join(", "))
        }
        _ => String::new(),
    };
    println!("{:<22} {:<8} {:<10} {:<9} {}{at} for {}  {when}", s(&e["id"]), s(&e["state"]), s(&e["handle"]), s(&e["role"]), s(&e["project"]), s(&e["for"]));
}

fn until(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(|| ms.to_string(), |t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

pub async fn access(api: &Api, as_json: bool, cmd: Access) -> anyhow::Result<()> {
    match cmd {
        Access::WhoCan(args) => crate::access::who_can(api, as_json, args).await?,
        Access::Policy(args) => crate::access::policy(api, as_json, *args).await?,
        Access::Audit(args) => crate::access::audit(api, as_json, *args).await?,
        Access::Sinks(args) => crate::access::sinks(api, as_json, args).await?,
        Access::Request { project, role, env, length, reason, wait } => {
            let p = project_id(api, project.as_deref()).await?;
            let mut q = url::form_urlencoded::Serializer::new(String::new());
            q.append_pair("elevate", &role).append_pair("for", &length).append_pair("reason", &reason);
            if let Some(e) = &env {
                q.append_pair("env", e);
            }
            let url = format!("{}/dashboard/projects/{p}/members?{}", web(api), q.finish());
            let started = chrono::Utc::now().timestamp_millis() - 5_000;
            if as_json && !wait {
                println!("{}", json!({ "url": url }));
                return Ok(());
            }
            println!("Asking takes your session: open the request, check it and send it:\n{url}\n(your sessions and roll login use an elevation; your other tokens don't)");
            if !wait {
                return Ok(());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25 * 3600);
            let mut id: Option<String> = None;
            loop {
                let list = api.get(&format!("/v1/access/elevations?mine=1&project={p}")).await?;
                let mine = list.as_array().into_iter().flatten().find(|e| match &id {
                    Some(id) => e["id"] == id.as_str(),
                    None => e["created_at"].as_i64().unwrap_or(0) >= started && e["role"] == role.as_str() && e["environment"].as_str() == env.as_deref(),
                });
                if let Some(e) = mine {
                    id = Some(s(&e["id"]));
                    if e["state"] != "pending" {
                        if as_json {
                            println!("{}", serde_json::to_string_pretty(e)?);
                        } else {
                            print_elevation(e);
                        }
                        if e["state"] != "active" {
                            bail!("{} is {}{}", s(&e["id"]), s(&e["state"]), e["denied_why"].as_str().map(|w| format!(": {w}")).unwrap_or_default());
                        }
                        return Ok(());
                    }
                }
                if std::time::Instant::now() >= deadline {
                    bail!("still waiting after a day");
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        }
        Access::Elevations { project, mine, state } => {
            let mut path = "/v1/access/elevations?limit=100".to_string();
            if let Some(p) = project {
                path.push_str(&format!("&project={}", project_id(api, Some(&p)).await?));
            }
            if mine {
                path.push_str("&mine=1");
            }
            if let Some(st) = state {
                path.push_str(&format!("&state={st}"));
            }
            let v = api.get(&path).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                v.as_array().into_iter().flatten().for_each(print_elevation);
            }
        }
        Access::People(AccessPeople::Revoke { user, why, keep_sessions }) => {
            let id = if user.starts_with("usr_") {
                user.clone()
            } else {
                let all = api.get("/v1/accounts/users").await?;
                let found = all.as_array().into_iter().flatten().find(|u| u["handle"] == user.as_str()).map(|u| s(&u["id"]));
                found.ok_or_else(|| anyhow::anyhow!("nobody has the handle {user}"))?
            };
            let out = api.post(&format!("/v1/access/people/{id}/revoke"), json!({ "why": why, "sessions": !keep_sessions })).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            let e = &out["ended"];
            let n = |k: &str| e[k].as_u64().unwrap_or(0);
            println!("{id}: revoked {} token(s), {} connection(s) and {} machine client(s); closed {} approval(s)", n("tokens"), n("connections"), n("machine_clients"), n("approvals"));
            if let Some(k) = e["sessions"].as_u64() {
                println!("ended {k} session(s)");
            }
            if let Some(k) = e["upstream_sign_ins"].as_u64() {
                println!("ended {k} sign-in(s) to MCP servers roll fronts");
            }
            if let Some(k) = e["code_tokens"].as_u64() {
                println!("revoked {k} roll code token(s)");
            }
            if let Some(k) = e["machine_links"].as_u64() {
                println!("closed {k} agent machine link(s)");
            }
        }
        Access::End { id, why } => {
            api.call(reqwest::Method::DELETE, &format!("/v1/access/elevations/{id}"), Some(json!({ "why": why }))).await?;
            if as_json {
                println!("{}", json!({ "ended": id }));
            } else {
                println!("ended {id}");
            }
        }
        Access::Simulate { token, rules, policy, replace, days, max } => {
            let file = |p: &std::path::Path| -> anyhow::Result<Value> {
                let text = std::fs::read_to_string(p).map_err(|e| anyhow::anyhow!("reading {}: {e}", p.display()))?;
                serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{} isn't JSON: {e}", p.display()))
            };
            let mut body = match (token, rules, policy) {
                (Some(t), Some(r), None) => json!({ "token": t, "rules": file(&r)? }),
                (None, None, Some(p)) => json!({ "policy": file(&p)?, "replace": replace }),
                _ => bail!("--token with --rules, or --policy"),
            };
            body["days"] = json!(days);
            if let Some(m) = max {
                body["max"] = json!(m);
            }
            let out = api.post("/v1/access/simulate", body).await?;
            if as_json {
                println!("{out}");
            } else {
                print_simulation(&out);
            }
        }
    }
    Ok(())
}

/// A what-if's answer: how a policy file's lists were applied, each request whose decision would
/// change, then the totals.
fn print_simulation(out: &Value) {
    match out["lists"].as_str() {
        Some("added") => println!("never and agents_ask: the file's entries are added to the policy's (--replace replaces the lists)"),
        Some("replaced") => println!("never and agents_ask: the file's lists replace the policy's"),
        _ => {}
    }
    for r in out["rows"].as_array().into_iter().flatten() {
        let who = r["grant"].as_str().or(r["user"].as_str()).unwrap_or("-");
        let resource = r["resource"].as_str().map(|x| format!(" {x}")).unwrap_or_default();
        println!("{}  {}  {}{resource}  {}  {} -> {}  {}", crate::access::date(r["at"].as_i64().unwrap_or(0)), who, s(&r["route"]), s(&r["action"]), s(&r["was"]), s(&r["would_be"]), s(&r["audit_id"]));
    }
    let t = &out["totals"];
    println!(
        "{} requests in {} days: {} would change ({} gained, {} lost, {} may: their decision turns on what the log didn't keep){}",
        t["replayed"],
        out["days"],
        t["changed"],
        t["gained"],
        t["lost"],
        t["may"],
        if out["capped"] == true { "; capped: older requests weren't read (--max)" } else { "" }
    );
}

pub async fn invites(api: &Api, as_json: bool, cmd: Invites) -> anyhow::Result<()> {
    let (url, what) = match &cmd {
        Invites::List => (invites_page(api, None), "your invites"),
        Invites::Accept { token } => (invites_page(api, Some(token)), "the invite (accepting it takes signing in as its address)"),
        Invites::Decline { token } => (invites_page(api, Some(token)), "the invite, to decline it"),
    };
    if as_json {
        println!("{}", json!({ "url": url }));
    } else {
        println!("Open {what}:\n{url}");
    }
    Ok(())
}

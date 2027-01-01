//! `roll org …`: orgs (docs/orgs.md), the people in them, their invites and base permissions,
//! and moving a project or a repo into one. Answering an invite is a signed-in person's own, so
//! `roll org accept` opens the dashboard for it.

use crate::{Api, ago, s};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Org {
    /// The orgs you're in, with your role.
    #[command(alias = "ls")]
    List,
    /// Make an org: its name is in one namespace with people's handles, and you're its owner.
    Create {
        name: String,
        #[arg(long)]
        display_name: Option<String>,
    },
    /// An org's settings and your role in it.
    Show { org: String },
    /// Change an org (an admin's; renaming is an owner's, and its old URLs redirect).
    ///   roll org set acme --base-repo write --base-project developer
    Set {
        org: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        display_name: Option<String>,
        /// What every member may do to the org's repos: none, read, write or admin.
        #[arg(long)]
        base_repo: Option<String>,
        /// Every member's role on the org's projects: none, viewer, developer or admin.
        #[arg(long)]
        base_project: Option<String>,
        /// Whether members' own machines (their agents' laptops and sandboxes) can work on the
        /// org's repos, as far as each member reaches them: on (the default) or off.
        #[arg(long, value_parser = ["on", "off"])]
        member_machines: Option<String>,
    },
    /// Delete an org (an owner's): only once it holds no repos and no projects.
    Delete { org: String },
    /// An org's members, with their roles.
    Members { org: String },
    /// Invite someone by handle or email (`--role member`, `admin` or `owner`; never more than
    /// your own). They accept it signed in.
    Invite {
        org: String,
        /// A handle, or an email address.
        who: String,
        #[arg(long, default_value = "member")]
        role: String,
    },
    /// An org's pending invites.
    Invites { org: String },
    /// Revoke a pending invite (`oin_…`).
    RevokeInvite { org: String, id: String },
    /// Answer an invite to an org (from its link, or its `oin_…` id): opens the dashboard.
    Accept { invite: String },
    /// Change a member's role (a `usr_…` id or a handle).
    SetRole {
        org: String,
        user: String,
        #[arg(long)]
        role: String,
    },
    /// Take someone out of an org (an admin's; an owner only by an owner).
    #[command(alias = "rm")]
    Remove { org: String, user: String },
    /// Leave an org (its last owner can't).
    Leave { org: String },
    /// The org one is affiliated with, and the orgs affiliated with it.
    Affiliated { org: String },
    /// Affiliate two orgs, or change what that does. Where the other org's owners have to agree,
    /// it asks them. `--new` makes `other`, affiliated with `org`.
    ///   roll org affiliate acme rocket --new
    ///   roll org affiliate acme rocket --pays on --access admins
    Affiliate {
        org: String,
        other: String,
        /// Make `other`: unless you say otherwise, `org` pays for it and its people are in it.
        #[arg(long, conflicts_with = "under")]
        new: bool,
        /// `org` is affiliated with `other`, rather than `other` with `org`.
        #[arg(long)]
        under: bool,
        /// Both orgs' pages say so: on or off.
        #[arg(long, value_parser = ["on", "off"])]
        public: Option<String>,
        /// The one the other is affiliated with pays for both: on or off.
        #[arg(long, value_parser = ["on", "off"])]
        pays: Option<String>,
        /// Which of its people are in the affiliated org too, with the same role: none, admins
        /// (its owners and admins) or everyone.
        #[arg(long, value_parser = ["none", "admins", "everyone"])]
        access: Option<String>,
    },
    /// End what two orgs have, or take back or refuse an ask (`oaf_…`).
    Unaffiliate { org: String, other: String },
    /// Say yes to another org's ask (`oaf_…`, from `roll org affiliated`).
    AcceptAffiliation { org: String, ask: String },
    /// Let everyone in an org into a project (id or name), or change what they may do there. It
    /// stays yours, and you go on paying for it.
    ///   roll org share shop acme --role viewer
    Share {
        project: String,
        org: String,
        /// viewer, developer or admin (never more than your own role).
        #[arg(long, default_value = "developer")]
        role: String,
        /// A developer's environments (default: every environment that isn't protected).
        #[arg(long = "env", value_delimiter = ',')]
        environments: Vec<String>,
    },
    /// Stop sharing a project with an org: from the project's side, or from the org's for one who
    /// runs the org and not the project.
    Unshare { project: String, org: String },
    /// Move a workspace project (id or name) into an org you administer.
    TransferProject { project: String, org: String },
    /// Move a repo (`owner/name`) to an org you manage.
    TransferRepo { repo: String, org: String },
}

fn print_org(o: &Value) {
    let role = o["role"].as_str().unwrap_or("-");
    println!("{:<24} {:<8} repos:{:<6} projects:{:<10} {} members  {}", s(&o["name"]), role, s(&o["base_repo_permission"]), s(&o["base_project_role"]), o["members"], s(&o["id"]));
}

fn print_member(m: &Value) {
    let note = if m["inactive"].as_bool() == Some(true) { "  (can't sign in)" } else { "" };
    println!("{:<20} {:<8} {} {}{note}", s(&m["handle"]), s(&m["role"]), s(&m["user"]), ago(m["added_at"].as_i64().unwrap_or(0)));
}

/// What a link between two orgs does, in words.
fn terms(a: &Value) -> String {
    let mut out = vec![if a["public"] == true { "shown publicly" } else { "not shown publicly" }.to_string()];
    if a["pays"] == true {
        out.push("one bill".into());
    }
    match a["access"].as_str() {
        Some("admins") => out.push("owners and admins have access".into()),
        Some("everyone") => out.push("everyone has access".into()),
        _ => {}
    }
    out.join(", ")
}

fn print_affiliated(v: &Value) {
    if v["parent"].is_object() {
        println!("affiliated with {}: {}", s(&v["parent"]["name"]), terms(&v["parent"]));
    }
    for o in v["orgs"].as_array().into_iter().flatten() {
        println!("{:<24} {} members  {}", s(&o["name"]), o["members"], terms(o));
    }
    for a in v["asks"].as_array().into_iter().flatten() {
        println!("{:<20} {} {}: {}", s(&a["id"]), if a["sent"] == true { "you asked" } else { "asked by" }, s(&a["name"]), terms(a));
    }
    if v["parent"].is_null() && ["orgs", "asks"].iter().all(|k| v[k].as_array().is_none_or(Vec::is_empty)) {
        println!("no affiliated orgs");
    }
}

/// A member by `usr_…` id or handle.
async fn user_id(api: &Api, org: &str, user: &str) -> anyhow::Result<String> {
    if user.starts_with("usr_") {
        return Ok(user.to_string());
    }
    let ms = api.get(&format!("/v1/orgs/{org}/members")).await?;
    match ms.as_array().into_iter().flatten().find(|m| m["handle"] == user) {
        Some(m) => Ok(s(&m["user"])),
        None => anyhow::bail!("{user} isn't in {org}"),
    }
}

/// A workspace project by id or name.
async fn project_id(api: &Api, p: &str) -> anyhow::Result<String> {
    if p.starts_with("prj_") {
        return Ok(p.to_string());
    }
    let all = api.get("/v1/workspace/projects").await?;
    match all.as_array().into_iter().flatten().find(|x| x["name"] == p) {
        Some(x) => Ok(s(&x["id"])),
        None => anyhow::bail!("no workspace project {p}"),
    }
}

pub async fn org(api: &Api, as_json: bool, cmd: Org) -> anyhow::Result<()> {
    let (out, said): (Value, Option<String>) = match cmd {
        Org::List => {
            let v = api.get("/v1/orgs").await?;
            if !as_json {
                v.as_array().into_iter().flatten().for_each(print_org);
                return Ok(());
            }
            (v, None)
        }
        Org::Create { name, display_name } => {
            let v = api.post("/v1/orgs", json!({ "name": name, "display_name": display_name })).await?;
            let said = format!("made {} ({}): you're its owner", s(&v["name"]), s(&v["id"]));
            (v, Some(said))
        }
        Org::Show { org } => {
            let v = api.get(&format!("/v1/orgs/{org}")).await?;
            if !as_json {
                print_org(&v);
                return Ok(());
            }
            (v, None)
        }
        Org::Set { org, name, display_name, base_repo, base_project, member_machines } => {
            let member_machines = member_machines.map(|v| v == "on");
            let body = json!({ "name": name, "display_name": display_name, "base_repo_permission": base_repo, "base_project_role": base_project, "member_machines": member_machines });
            let body = Value::Object(body.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect());
            let v = api.call(Method::PATCH, &format!("/v1/orgs/{org}"), Some(body)).await?;
            if !as_json {
                print_org(&v);
                return Ok(());
            }
            (v, None)
        }
        Org::Delete { org } => {
            api.call(Method::DELETE, &format!("/v1/orgs/{org}"), None).await?;
            (json!({ "deleted": org }), Some(format!("deleted {org}")))
        }
        Org::Members { org } => {
            let v = api.get(&format!("/v1/orgs/{org}/members")).await?;
            if !as_json {
                v.as_array().into_iter().flatten().for_each(print_member);
                return Ok(());
            }
            (v, None)
        }
        Org::Invite { org, who, role } => {
            let body = if who.contains('@') { json!({ "email": who, "role": role }) } else { json!({ "handle": who, "role": role }) };
            let v = api.post(&format!("/v1/orgs/{org}/invites"), body).await?;
            let said = format!("invited {who} to {org} as {} ({}): they accept it signed in, at\n{}", s(&v["role"]), s(&v["id"]), s(&v["url"]));
            (v, Some(said))
        }
        Org::Invites { org } => {
            let v = api.get(&format!("/v1/orgs/{org}/invites")).await?;
            if !as_json {
                for i in v.as_array().into_iter().flatten() {
                    let who = i["handle"].as_str().or(i["email"].as_str()).unwrap_or("");
                    println!("{:<22} {:<32} {:<8} {}", s(&i["id"]), who, s(&i["role"]), ago(i["created_at"].as_i64().unwrap_or(0)));
                }
                return Ok(());
            }
            (v, None)
        }
        Org::RevokeInvite { org, id } => {
            api.call(Method::DELETE, &format!("/v1/orgs/{org}/invites/{id}"), None).await?;
            (json!({ "revoked": id }), Some(format!("revoked {id}")))
        }
        Org::Accept { invite } => {
            let web = std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| api.base.clone());
            let key = invite.rsplit("org_invite=").next().unwrap_or(&invite).to_string();
            let url = format!("{}/dashboard/invites?org_invite={key}", web.trim_end_matches('/'));
            (json!({ "url": url }), Some(format!("answer it signed in: {url}")))
        }
        Org::SetRole { org, user, role } => {
            let u = user_id(api, &org, &user).await?;
            let v = api.call(Method::PATCH, &format!("/v1/orgs/{org}/members/{u}"), Some(json!({ "role": role }))).await?;
            if !as_json {
                print_member(&v);
                return Ok(());
            }
            (v, None)
        }
        Org::Remove { org, user } => {
            let u = user_id(api, &org, &user).await?;
            api.call(Method::DELETE, &format!("/v1/orgs/{org}/members/{u}"), None).await?;
            (json!({ "removed": u }), Some(format!("removed {user} from {org}")))
        }
        Org::Leave { org } => {
            api.call(Method::DELETE, &format!("/v1/orgs/{org}/members/me"), None).await?;
            (json!({ "left": org }), Some(format!("left {org}")))
        }
        Org::Affiliated { org } => {
            let v = api.get(&format!("/v1/orgs/{org}/affiliated")).await?;
            if !as_json {
                print_affiliated(&v);
                return Ok(());
            }
            (v, None)
        }
        Org::Affiliate { org, other, new, under, public, pays, access } => {
            let on = |v: Option<String>| v.map(|v| v == "on");
            let mut body = serde_json::Map::new();
            for (k, v) in [("public", on(public).map(Value::from)), ("pays", on(pays).map(Value::from)), ("access", access.map(Value::from))] {
                body.extend(v.map(|v| (k.to_string(), v)));
            }
            if new {
                body.insert("name".into(), json!(other));
                let v = api.post(&format!("/v1/orgs/{org}/affiliated"), Value::Object(body)).await?;
                let said = format!("made {} ({}), affiliated with {org}", s(&v["name"]), s(&v["id"]));
                (v, Some(said))
            } else {
                // Left out when they're affiliated already: which way round is known then.
                if under {
                    body.insert("as".into(), json!("parent"));
                }
                let v = api.call(Method::PUT, &format!("/v1/orgs/{org}/affiliated/{other}"), Some(Value::Object(body))).await?;
                let said = match v["ask"].as_object() {
                    Some(a) => format!("asked {other}'s owners ({}): {}", s(&a["id"]), terms(&v["ask"])),
                    None => format!("{org} and {other} are affiliated: {}", terms(&v["affiliation"])),
                };
                (v, Some(said))
            }
        }
        Org::Unaffiliate { org, other } => {
            let ask = if other.starts_with("oaf_") { "asks/" } else { "" };
            api.call(Method::DELETE, &format!("/v1/orgs/{org}/affiliated/{ask}{other}"), None).await?;
            (json!({ "ended": other }), Some(if ask.is_empty() { format!("{org} and {other} aren't affiliated any more") } else { format!("{other} is closed") }))
        }
        Org::AcceptAffiliation { org, ask } => {
            let v = api.post(&format!("/v1/orgs/{org}/affiliated/asks/{ask}/accept"), json!({})).await?;
            if !as_json {
                print_affiliated(&v);
                return Ok(());
            }
            (v, None)
        }
        Org::Share { project, org, role, environments } => {
            let p = project_id(api, &project).await?;
            let environments = if environments.is_empty() { Value::Null } else { json!(environments) };
            let v = api.call(Method::PUT, &format!("/v1/workspace/projects/{p}/orgs/{org}"), Some(json!({ "role": role, "environments": environments }))).await?;
            let said = format!("{project} is shared with {} ({})", s(&v["name"]), s(&v["role"]));
            (v, Some(said))
        }
        Org::Unshare { project, org } => {
            let all = api.get("/v1/workspace/projects").await?;
            let Some(p) = all.as_array().into_iter().flatten().find(|x| x["name"] == project.as_str() || x["id"] == project.as_str()) else { anyhow::bail!("no workspace project {project}") };
            let id = s(&p["id"]);
            let path = match p["role"].as_str() {
                Some("viewer" | "developer") => format!("/v1/orgs/{org}/shared/{id}"),
                _ => format!("/v1/workspace/projects/{id}/orgs/{org}"),
            };
            api.call(Method::DELETE, &path, None).await?;
            (json!({ "project": id, "org": org }), Some(format!("{project} isn't shared with {org} any more")))
        }
        Org::TransferProject { project, org } => {
            let p = project_id(api, &project).await?;
            let v = api.post(&format!("/v1/workspace/projects/{p}/transfer"), json!({ "org": org })).await?;
            (v, Some(format!("{project} is {org}'s now")))
        }
        Org::TransferRepo { repo, org } => {
            let Some((owner, name)) = repo.split_once('/') else { anyhow::bail!("a repo is owner/name, not {repo}") };
            let v = api.post(&format!("/v1/code/repos/{owner}/{name}/transfer"), json!({ "owner": org })).await?;
            let said = format!("{repo} is {} now", s(&v["full_name"]));
            (v, Some(said))
        }
    };
    match said {
        Some(line) if !as_json => println!("{line}"),
        _ => println!("{}", serde_json::to_string_pretty(&out)?),
    }
    Ok(())
}

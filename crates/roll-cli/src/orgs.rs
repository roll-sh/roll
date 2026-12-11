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

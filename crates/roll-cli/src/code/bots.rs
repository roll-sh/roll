//! `roll code bot list|create|show|edit|delete`: an owner's bots over the HTTP API
//! (docs/code/http-api.md, "Bots"; the design is docs/code/bots.md).

use super::{Client, enc, pretty};
use crate::{ago, s};
use anyhow::{Context, bail};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{Map, Value, json};
use std::io::Read;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum BotCmd {
    /// An owner's bots: what each is doing and where it runs.
    List { owner: String },
    /// Make a bot (an org's admins; a person makes their own).
    Create {
        /// owner/handle
        bot: String,
        /// The name people see (default: the handle).
        #[arg(long)]
        name: Option<String>,
        /// One line on what it's for.
        #[arg(long)]
        role: Option<String>,
        /// The agent CLI it runs: claude, codex…
        #[arg(long, default_value = "claude")]
        provider: String,
        #[arg(long)]
        model: Option<String>,
        /// Where it runs: `sandbox`, `sandbox:<small|medium|large>` or `machine:<id>`.
        #[arg(long, default_value = "sandbox")]
        home: String,
        /// A repo it may work in, `owner/repo` (write) or `owner/repo:read`. Repeat.
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// Its instructions.
        #[arg(long, conflicts_with = "instructions_file")]
        instructions: Option<String>,
        /// Its instructions from a file (`-` for stdin).
        #[arg(long)]
        instructions_file: Option<PathBuf>,
        /// Only the owner's members see it (default: public).
        #[arg(long)]
        members_only: bool,
    },
    /// A bot: its settings and access.
    Show {
        /// owner/handle
        bot: String,
    },
    /// Change a bot. `--repo` replaces its access with the repos given.
    Edit {
        /// owner/handle
        bot: String,
        /// A new handle.
        #[arg(long)]
        handle: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// `sandbox`, `sandbox:<size>` or `machine:<id>`.
        #[arg(long)]
        home: Option<String>,
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// A bot that may summon it (`owner/handle`). Repeat; replaces the list.
        #[arg(long = "allow")]
        allow: Vec<String>,
        #[arg(long, conflicts_with = "members_only")]
        public: bool,
        #[arg(long)]
        members_only: bool,
    },
    /// Delete a bot: stops its sessions and revokes its tokens; its audit stays.
    Delete {
        /// owner/handle
        bot: String,
    },
}

fn split(bot: &str) -> anyhow::Result<(&str, &str)> {
    match bot.split_once('/') {
        Some((o, h)) if !o.is_empty() && !h.is_empty() && !h.contains('/') => Ok((o, h)),
        _ => bail!("name the bot as owner/handle, e.g. acme/rev"),
    }
}

fn path(bot: &str) -> anyhow::Result<String> {
    let (o, h) = split(bot)?;
    Ok(format!("/v1/code/agents/{}/bots/{}", enc(o), enc(h)))
}

fn home(v: &str) -> anyhow::Result<Value> {
    Ok(match v.split_once(':') {
        None if v == "sandbox" => json!({ "kind": "sandbox" }),
        Some(("sandbox", size)) => json!({ "kind": "sandbox", "size": size }),
        Some(("machine", id)) if !id.is_empty() => json!({ "kind": "machine", "id": id }),
        _ => bail!("--home is sandbox, sandbox:<small|medium|large> or machine:<id>"),
    })
}

fn access(repos: &[String]) -> Value {
    json!(
        repos
            .iter()
            .map(|r| match r.rsplit_once(':') {
                Some((repo, "read")) => json!({ "repo": repo, "level": "read" }),
                Some((repo, "write")) => json!({ "repo": repo, "level": "write" }),
                _ => json!({ "repo": r, "level": "write" }),
            })
            .collect::<Vec<_>>()
    )
}

fn line(b: &Value) {
    let state = if b["state"] == "active" { s(&b["display"]) } else { s(&b["state"]) };
    let busy = b["busy"].as_u64().filter(|n| *n > 0).map(|n| format!(" ({n} busy)")).unwrap_or_default();
    println!("@{:<20} {:<10} {:<8} {}{busy}  {}", s(&b["handle"]), state, s(&b["provider"]), s(&b["home"]["label"]), s(&b["role"]));
}

fn show(b: &Value, access: &Value) {
    println!("@{}/{}  {}", s(&b["owner"]), s(&b["handle"]), s(&b["display_name"]));
    if let Some(r) = b["role"].as_str().filter(|r| !r.is_empty()) {
        println!("  {r}");
    }
    let model = b["model"].as_str().map(|m| format!(" ({m})")).unwrap_or_default();
    let online = if b["home"]["kind"] == "machine" && b["home_online"] == false { ", offline" } else { "" };
    println!("  runs     {}{model} on {}{online}", s(&b["provider"]), s(&b["home"]["label"]));
    println!("  state    {}, {}, {} busy", s(&b["state"]), s(&b["display"]), s(&b["busy"]));
    println!("  seen by  {}", if b["visibility"] == "public" { "anyone" } else { "members" });
    if b["personal"] == true {
        println!("  personal bot of {}", s(&b["owner_user"]));
    }
    let repos: Vec<String> = access.as_array().into_iter().flatten().map(|a| format!("{} ({})", s(&a["repo"]), s(&a["level"]))).collect();
    println!("  access   {}", if repos.is_empty() { "none yet: roll code bot edit --repo owner/repo".into() } else { repos.join(", ") });
    let allow: Vec<String> = b["allow"].as_array().into_iter().flatten().map(s).collect();
    if !allow.is_empty() {
        println!("  allow    {}", allow.join(", "));
    }
    println!("  made     {} by {}", ago(b["created_at"].as_i64().unwrap_or(0)), s(&b["created_by"]));
}

pub async fn bot(c: &Client<'_>, json_out: bool, cmd: BotCmd) -> anyhow::Result<()> {
    match cmd {
        BotCmd::List { owner } => {
            let v = c.get(&format!("/v1/code/agents/{}/bots", enc(&owner))).await?;
            if json_out {
                return pretty(&v);
            }
            let bots = v.as_array().cloned().unwrap_or_default();
            if bots.is_empty() {
                println!("{owner} has no bots: make one with `roll code bot create {owner}/<handle>`");
            }
            bots.iter().for_each(line);
        }
        BotCmd::Create { bot, name, role, provider, model, home: at, repos, instructions, instructions_file, members_only } => {
            let (owner, handle) = split(&bot)?;
            let instructions = match (instructions, instructions_file) {
                (Some(t), _) => t,
                (None, Some(f)) if f.as_os_str() == "-" => {
                    let mut t = String::new();
                    std::io::stdin().read_to_string(&mut t).context("reading the instructions from stdin")?;
                    t
                }
                (None, Some(f)) => std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?,
                (None, None) => String::new(),
            };
            let mut b = json!({
                "handle": handle, "provider": provider, "home": home(&at)?, "instructions": instructions, "access": access(&repos),
                "visibility": if members_only { "members" } else { "public" },
            });
            for (k, v) in [("display_name", name), ("role", role), ("model", model)] {
                if let Some(v) = v {
                    b[k] = v.into();
                }
            }
            let v = c.post(&format!("/v1/code/agents/{}/bots", enc(owner)), b).await?;
            if json_out {
                return pretty(&v);
            }
            line(&v);
            eprintln!("made @{owner}/{}. Mention it on a change or an issue to ask it something.", s(&v["handle"]));
        }
        BotCmd::Show { bot } => {
            let p = path(&bot)?;
            let (b, a) = (c.get(&p).await?, c.get(&format!("{p}/access")).await?);
            if json_out {
                return pretty(&json!({ "bot": b, "access": a }));
            }
            show(&b, &a);
        }
        BotCmd::Edit { bot, handle, name, role, provider, model, home: at, repos, allow, public, members_only } => {
            let p = path(&bot)?;
            let mut b = Map::new();
            for (k, v) in [("handle", handle), ("display_name", name), ("role", role), ("provider", provider), ("model", model)] {
                if let Some(v) = v {
                    b.insert(k.into(), v.into());
                }
            }
            if let Some(at) = at {
                b.insert("home".into(), home(&at)?);
            }
            if !allow.is_empty() {
                b.insert("allow".into(), json!(allow));
            }
            if public || members_only {
                b.insert("visibility".into(), if public { "public" } else { "members" }.into());
            }
            if b.is_empty() && repos.is_empty() {
                bail!("nothing to change: pass --handle, --name, --role, --provider, --model, --home, --repo, --allow, --public or --members-only");
            }
            let mut v = if b.is_empty() { c.get(&p).await? } else { c.patch(&p, Value::Object(b)).await? };
            // A new handle moves the bot's path.
            let p = format!("{}/{}", p.rsplit_once('/').map_or(p.as_str(), |(base, _)| base), enc(&s(&v["handle"])));
            let a = if repos.is_empty() { c.get(&format!("{p}/access")).await? } else { c.call(Method::PUT, &format!("{p}/access"), Some(access(&repos))).await? };
            if !repos.is_empty() {
                v = c.get(&p).await?;
            }
            if json_out {
                return pretty(&json!({ "bot": v, "access": a }));
            }
            show(&v, &a);
        }
        BotCmd::Delete { bot } => {
            c.call(Method::DELETE, &path(&bot)?, None).await?;
            if json_out {
                return pretty(&json!({ "deleted": bot }));
            }
            println!("deleted {bot}: its sessions stopped and its tokens no longer work");
        }
    }
    Ok(())
}

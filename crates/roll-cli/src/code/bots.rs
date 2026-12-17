//! `roll code bot list|create|show|edit|delete|ask|sessions|stop|instructions|memory|schedule|settings|pool`: an owner's bots over the HTTP
//! API (docs/code/http-api.md, "Bots"; the design is docs/code/bots.md §11).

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
        /// Limit access to `owner/repo` (write) or `owner/repo:read`. Repeat. Defaults to Full access.
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// Start with no repositories.
        #[arg(long, conflicts_with = "repos")]
        no_repos: bool,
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
        /// Follow current and future repositories within each asker's permissions.
        #[arg(long, conflicts_with_all = ["repos", "no_repos"])]
        full_access: bool,
        /// Remove access to all repositories.
        #[arg(long, conflicts_with = "repos")]
        no_repos: bool,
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
    /// Ask a bot something: in your chat with it, or on a change or an issue (its open session
    /// there gets the message). Follows the turn until it ends and prints its answer.
    Ask {
        /// owner/handle
        bot: String,
        message: String,
        /// A change: its id or `owner/repo#N`.
        #[arg(long, conflicts_with = "work")]
        change: Option<String>,
        /// An issue: its id or `owner/repo#N`.
        #[arg(long)]
        work: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Print the session (or chat) and return without following the turn.
        #[arg(long)]
        no_wait: bool,
    },
    /// A bot's work on changes and issues, newest first (your chat is `ask`'s).
    Sessions {
        /// owner/handle
        bot: String,
        /// Only the open ones.
        #[arg(long)]
        open: bool,
    },
    /// Stop a session (or, with none, your chat): its running turn is interrupted, and it says
    /// what it kept.
    Stop {
        /// owner/handle
        bot: String,
        /// The session (`bss_…`); without one, your chat.
        session: Option<String>,
    },
    /// Emergency stop (§5.9): every open session of a bot (`owner/handle`) or of all an owner's
    /// bots (`owner`) stops, and no new turn starts until it's off. Any member pulls it; only an
    /// admin turns it off (`--off`).
    Estop {
        /// owner/handle, or owner
        target: String,
        /// Turn it off.
        #[arg(long)]
        off: bool,
    },
    /// A bot's instructions: prints them, or puts a new revision (`--edit` opens $EDITOR).
    Instructions {
        /// owner/handle
        bot: String,
        /// Edit them in $EDITOR and save a new revision.
        #[arg(long, conflicts_with = "file")]
        edit: bool,
        /// Save a new revision from a file (`-` for stdin).
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// What a bot remembers, newest first; `rm` forgets one, `add` adds one.
    Memory {
        /// owner/handle
        bot: String,
        /// Only this repo's (`owner/repo`).
        #[arg(long)]
        repo: Option<String>,
        #[command(subcommand)]
        act: Option<MemoryCmd>,
    },
    /// A bot's scheduled asks (§5.1): its schedules by default. Each run is an unattended turn
    /// within the rights of the person who set it up, checked every time it runs.
    Schedule {
        /// owner/handle
        bot: String,
        #[command(subcommand)]
        act: Option<ScheduleCmd>,
    },
    /// An owner's bot settings (§3.1): how its bots pay, and its rules. `--set key=value` changes
    /// one (its admins), e.g. `--set default_credential=endpoint --set default_endpoint=ep`.
    Settings {
        owner: String,
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
    },
    /// An org's pool of its members' subscriptions for its bots (§6.3): its status by default.
    Pool {
        owner: String,
        #[command(subcommand)]
        act: Option<PoolCmd>,
    },
}

#[derive(Subcommand)]
pub enum PoolCmd {
    /// The pool and its accounts (an admin sees every account, a member their own).
    Status,
    /// Set the pool up on one of the org's machines, whose config.toml names the proxy, or one of
    /// its sandboxes, whose image carries it (its admins).
    Create {
        /// The machine's id (a sandbox's machine too).
        #[arg(long)]
        machine: String,
    },
    /// Add your own account (claude, codex or antigravity). Sign in at the link it prints, then
    /// paste the address the provider sends you to: it isn't shown, and it's sealed to the pool's
    /// machine before it leaves this one.
    Add { provider: String },
    /// Take an account out of the pool (`pac_…`): the pool's machine deletes its sign-in.
    Remove { id: String },
    /// Lend at most `percent` of each of your account's windows to the pool (1 to 100).
    Cap { id: String, percent: u8 },
}

#[derive(Subcommand)]
pub enum ScheduleCmd {
    /// Ask the bot `message` on a cron schedule (five fields, at least 15 minutes apart), e.g.
    /// `add "0 9 * * 1-5" "triage new issues"`.
    Add {
        cron: String,
        message: String,
        /// An IANA timezone the cron reads in (default UTC).
        #[arg(long)]
        timezone: Option<String>,
    },
    /// Change one (`bsc_…`): you become the person it runs for.
    Edit {
        id: String,
        #[arg(long)]
        cron: Option<String>,
        #[arg(long)]
        message: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        /// Turn it on (`true`) or off (`false`).
        #[arg(long)]
        enabled: Option<bool>,
    },
    /// Remove one (`bsc_…`).
    Rm { id: String },
    /// Run one now (`bsc_…`): a turn in your chat with the bot; prints it.
    Run { id: String },
}

fn schedule_line(v: &Value) {
    let next = match v["next_run_at"].as_i64().and_then(|at| chrono::DateTime::from_timestamp(at, 0)) {
        Some(at) => format!("next {}", at.format("%Y-%m-%d %H:%M UTC")),
        None => "off".to_string(),
    };
    println!("{}  {} {}  {next}  {}", s(&v["id"]), s(&v["cron"]), s(&v["timezone"]), s(&v["message"]).lines().next().unwrap_or_default());
    if let Some(note) = v["note"].as_str() {
        println!("  {note}");
    }
}

#[derive(Subcommand)]
pub enum MemoryCmd {
    /// Forget one (`bmm_…`).
    Rm { id: String },
    /// Add a note (its admins).
    Add {
        text: String,
        /// The repo it's about (`owner/repo`); everywhere without.
        #[arg(long)]
        repo: Option<String>,
    },
}

/// `--set key=value`s as a settings body: `true`/`false`, `null` and numbers as themselves.
fn settings_body(set: &[String]) -> anyhow::Result<Value> {
    let mut body = Map::new();
    for kv in set {
        let Some((k, v)) = kv.split_once('=') else { bail!("--set takes key=value, not {kv}") };
        let v = match v {
            "true" => json!(true),
            "false" => json!(false),
            "null" | "" => Value::Null,
            n if n.parse::<i64>().is_ok() => json!(n.parse::<i64>()?),
            other => json!(other),
        };
        body.insert(k.trim().to_string(), v);
    }
    Ok(Value::Object(body))
}

/// `text` edited in $EDITOR (or $VISUAL, else vi): what was saved.
fn edit_in_editor(text: &str) -> anyhow::Result<String> {
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
    let file = std::env::temp_dir().join(format!("roll-instructions-{}.md", std::process::id()));
    std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
    let mut words = editor.split_whitespace();
    let program = words.next().context("$EDITOR is empty")?;
    let status = std::process::Command::new(program).args(words).arg(&file).status().with_context(|| format!("running {editor}"));
    let saved = std::fs::read_to_string(&file);
    let _ = std::fs::remove_file(&file);
    if !status?.success() {
        bail!("{editor} exited with an error: nothing saved");
    }
    Ok(saved?)
}

fn memory_line(m: &Value) {
    let source = match m["source"]["kind"].as_str() {
        Some("turn") => format!("from {}", s(&m["source"]["session"])),
        _ => format!("by {}", s(&m["source"]["user"])),
    };
    let edited = m["edited_by"].as_str().map(|e| format!(", edited by {e}")).unwrap_or_default();
    let place = m["repo"].as_str().unwrap_or("everywhere");
    let private = if m["private"] == true { " (private)" } else { "" };
    println!("{}  {place}{private}  {source}{edited}\n  {}", s(&m["id"]), s(&m["text"]).replace('\n', "\n  "));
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
    let mode = if b["access_mode"] == "full" { "Full access" } else { "Selected repositories" };
    println!("  access   {mode} ({})", repos.len());
    for repo in repos {
        println!("           {repo}");
    }
    let allow: Vec<String> = b["allow"].as_array().into_iter().flatten().map(s).collect();
    if !allow.is_empty() {
        println!("  allow    {}", allow.join(", "));
    }
    println!("  made     {} by {}", ago(b["created_at"].as_i64().unwrap_or(0)), s(&b["created_by"]));
}

/// A fresh idempotency key for one `ask` (the same key returns the same record).
fn key() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    format!("cli-{}-{nanos:x}", std::process::id())
}

fn session_line(v: &Value) {
    let subject = match v["subject"]["kind"].as_str() {
        Some("chat") => "chat".to_string(),
        _ => format!("{}#{}", s(&v["subject"]["repo"]), s(&v["subject"]["number"])),
    };
    let open = if v["open"] == true { "open" } else { "ended" };
    println!("{:<20} {:<9} {:<6} {:<24} {}", s(&v["id"]), s(&v["display"]), open, subject, ago(v["updated_at"].as_i64().unwrap_or(0)));
}

/// Ask a bot for work on a subject (`body` has it): a new session, or, with its session there
/// open already, a message to that one; the session and its turn.
async fn work_turn(c: &Client<'_>, p: &str, body: Value) -> anyhow::Result<(String, String)> {
    let (status, v) = c.send(Method::POST, &format!("{p}/sessions"), Some(body.clone())).await?;
    if status.is_success() {
        let turn = v["turns"].as_array().and_then(|t| t.last()).map(|t| s(&t["id"])).unwrap_or_default();
        return Ok((s(&v["id"]), turn));
    }
    if v["code"] == "session_open"
        && let Some(open) = v["error"].as_str().and_then(|e| e.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).find(|w| w.starts_with("bss_")))
    {
        let mut m = json!({ "message": body["message"], "key": body["key"] });
        if !body["model"].is_null() {
            m["model"] = body["model"].clone();
        }
        let t = c.post(&format!("{p}/sessions/{}/messages", enc(open)), m).await?;
        return Ok((open.to_string(), s(&t["id"])));
    }
    bail!("{}", super::err(status, &v))
}

/// Follow `turn` of the session at `p` until it ends, printing what it's doing as it changes;
/// its last state.
async fn follow(c: &Client<'_>, p: &str, turn: &str) -> anyhow::Result<Value> {
    let mut said = String::new();
    loop {
        let v = c.get(p).await?;
        let t = v["turns"].as_array().into_iter().flatten().find(|t| t["id"] == turn).cloned().unwrap_or(Value::Null);
        let state = s(&t["state"]);
        let now = match v["live"]["step"]["arg"].as_str() {
            Some(arg) if matches!(state.as_str(), "running") => format!("{state}: {} {arg}", s(&v["live"]["step"]["kind"])),
            _ => state.clone(),
        };
        if now != said {
            eprintln!("  {now}");
            said = now;
        }
        if matches!(state.as_str(), "done" | "failed" | "stopped" | "refused") {
            return Ok(t);
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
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
        BotCmd::Create { bot, name, role, provider, model, home: at, repos, no_repos, instructions, instructions_file, members_only } => {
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
                "handle": handle, "provider": provider, "home": home(&at)?, "instructions": instructions,
                "visibility": if members_only { "members" } else { "public" },
            });
            if no_repos || !repos.is_empty() {
                b["access"] = access(&repos);
            }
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
        BotCmd::Edit { bot, handle, name, role, provider, model, home: at, repos, full_access, no_repos, allow, public, members_only } => {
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
            let change_access = full_access || no_repos || !repos.is_empty();
            if b.is_empty() && !change_access {
                bail!("nothing to change: pass --handle, --name, --role, --provider, --model, --home, --full-access, --no-repos, --repo, --allow, --public or --members-only");
            }
            let mut v = if b.is_empty() { c.get(&p).await? } else { c.patch(&p, Value::Object(b)).await? };
            // A new handle moves the bot's path.
            let p = format!("{}/{}", p.rsplit_once('/').map_or(p.as_str(), |(base, _)| base), enc(&s(&v["handle"])));
            let a = if change_access {
                let body = if full_access { json!({ "mode": "full" }) } else { access(&repos) };
                let saved = c.call(Method::PUT, &format!("{p}/access"), Some(body)).await?;
                v = c.get(&p).await?;
                saved
            } else {
                c.get(&format!("{p}/access")).await?
            };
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
        BotCmd::Ask { bot, message, change, work, model, no_wait } => {
            let p = path(&bot)?;
            let subject = match (change, work) {
                (Some(r), _) => Some(json!({ "kind": "change", "id": s(&c.item("changes", &r).await?.1["id"]) })),
                (None, Some(r)) => Some(json!({ "kind": "work", "id": s(&c.item("work", &r).await?.1["id"]) })),
                (None, None) => None,
            };
            let key = key();
            let mut body = json!({ "message": message, "key": key });
            if let Some(m) = &model {
                body["model"] = json!(m);
            }
            let (session, turn, sp) = match subject {
                // No subject: a message in the caller's chat with the bot.
                None => {
                    let t = c.post(&format!("{p}/chat"), body).await?;
                    (s(&t["session"]), s(&t["id"]), format!("{p}/chat"))
                }
                Some(subject) => {
                    body["subject"] = subject;
                    let (session, turn) = work_turn(c, &p, body).await?;
                    let sp = format!("{p}/sessions/{}", enc(&session));
                    (session, turn, sp)
                }
            };
            if no_wait {
                let v = c.get(&sp).await?;
                if json_out {
                    return pretty(&v);
                }
                println!("{session}");
                return Ok(());
            }
            eprintln!("{session}");
            let t = follow(c, &sp, &turn).await?;
            if json_out {
                return pretty(&t);
            }
            if t["state"] != "done" {
                bail!("the turn {}: {}", s(&t["state"]), t["reason_text"].as_str().or(t["reason"].as_str()).unwrap_or("no reason given"));
            }
            println!("{}", t["reply"].as_str().or(t["reason_text"].as_str()).unwrap_or("done"));
        }
        BotCmd::Sessions { bot, open } => {
            let q = if open { "?open=1" } else { "" };
            let v = c.get(&format!("{}/sessions{q}", path(&bot)?)).await?;
            if json_out {
                return pretty(&v);
            }
            let list = v.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no work yet: ask it on a change with `roll code bot ask {bot} --change owner/repo#N \"…\"`");
            }
            list.iter().for_each(session_line);
        }
        BotCmd::Stop { bot, session } => {
            let p = path(&bot)?;
            let v = match session {
                Some(session) => c.post(&format!("{p}/sessions/{}/stop", enc(&session)), json!({})).await?,
                None => c.post(&format!("{p}/chat/stop"), json!({})).await?,
            };
            if json_out {
                return pretty(&v);
            }
            session_line(&v);
        }
        BotCmd::Estop { target, off } => {
            let p = match target.contains('/') {
                true => format!("{}/estop", path(&target)?),
                false => format!("/v1/code/agents/{}/bots/estop", enc(&target)),
            };
            let v = c.post(&p, json!({ "on": !off })).await?;
            if json_out {
                return pretty(&v);
            }
            match (off, target.contains('/')) {
                (true, _) => println!("{target}: emergency stop off; new turns start again"),
                (false, true) => println!("{target}: stopped; its sessions are stopping and nothing new starts"),
                (false, false) => println!("{target}'s bots: stopped; their sessions are stopping and nothing new starts"),
            }
        }
        BotCmd::Instructions { bot, edit, file } => {
            let p = format!("{}/instructions", path(&bot)?);
            let now = c.get(&p).await?;
            let text = match (edit, file) {
                (true, _) => Some(edit_in_editor(now["text"].as_str().unwrap_or_default())?),
                (false, Some(f)) if f.as_os_str() == "-" => {
                    let mut t = String::new();
                    std::io::stdin().read_to_string(&mut t).context("reading the instructions from stdin")?;
                    Some(t)
                }
                (false, Some(f)) => Some(std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?),
                (false, None) => None,
            };
            let v = match text {
                Some(t) => c.call(Method::PUT, &p, Some(json!({ "text": t, "base_rev": now["rev"] }))).await?,
                None => now,
            };
            if json_out {
                return pretty(&v);
            }
            eprintln!("revision {} by {}, {}", s(&v["rev"]), s(&v["edited_by"]), ago(v["created_at"].as_i64().unwrap_or(0)));
            print!("{}", s(&v["text"]));
        }
        BotCmd::Memory { bot, repo, act } => {
            let p = format!("{}/memory", path(&bot)?);
            match act {
                Some(MemoryCmd::Rm { id }) => {
                    c.call(Method::DELETE, &format!("{p}/{}", enc(&id)), None).await?;
                    if json_out {
                        return pretty(&json!({ "deleted": id }));
                    }
                    println!("forgot {id}");
                }
                Some(MemoryCmd::Add { text, repo }) => {
                    let v = c.post(&p, json!({ "text": text, "repo": repo })).await?;
                    if json_out {
                        return pretty(&v);
                    }
                    memory_line(&v);
                }
                None => {
                    let q = repo.map(|r| format!("?repo={}", enc(&r))).unwrap_or_default();
                    let v = c.get(&format!("{p}{q}")).await?;
                    if json_out {
                        return pretty(&v);
                    }
                    let list = v.as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        println!("nothing remembered yet");
                    }
                    list.iter().for_each(memory_line);
                }
            }
        }
        BotCmd::Schedule { bot, act } => {
            let p = format!("{}/schedules", path(&bot)?);
            let v = match act {
                None => c.get(&p).await?,
                Some(ScheduleCmd::Add { cron, message, timezone }) => c.post(&p, json!({ "cron": cron, "message": message, "timezone": timezone.unwrap_or_else(|| "UTC".into()) })).await?,
                Some(ScheduleCmd::Edit { id, cron, message, timezone, enabled }) => {
                    let mut body = Map::new();
                    for (k, v) in [("cron", cron.map(Value::from)), ("message", message.map(Value::from)), ("timezone", timezone.map(Value::from)), ("enabled", enabled.map(Value::from))] {
                        if let Some(v) = v {
                            body.insert(k.into(), v);
                        }
                    }
                    c.call(Method::PATCH, &format!("{p}/{}", enc(&id)), Some(Value::Object(body))).await?
                }
                Some(ScheduleCmd::Rm { id }) => {
                    c.call(Method::DELETE, &format!("{p}/{}", enc(&id)), None).await?;
                    if json_out {
                        return pretty(&json!({ "deleted": id }));
                    }
                    println!("removed {id}");
                    return Ok(());
                }
                Some(ScheduleCmd::Run { id }) => {
                    let v = c.post(&format!("{p}/{}/run", enc(&id)), json!({ "key": key() })).await?;
                    if json_out {
                        return pretty(&v);
                    }
                    println!("{} {} in {}", s(&v["id"]), s(&v["state"]), s(&v["session"]));
                    return Ok(());
                }
            };
            if json_out {
                return pretty(&v);
            }
            match v.as_array() {
                Some(list) if list.is_empty() => println!("no schedules"),
                Some(list) => list.iter().for_each(schedule_line),
                None => schedule_line(&v),
            }
        }
        BotCmd::Settings { owner, set } => {
            let p = format!("/v1/code/agents/{}/bots/settings", enc(&owner));
            let v = match set.is_empty() {
                true => c.get(&p).await?,
                false => c.call(Method::PUT, &p, Some(settings_body(&set)?)).await?,
            };
            if json_out {
                return pretty(&v);
            }
            for (k, val) in v.as_object().into_iter().flatten() {
                println!("{k}: {}", if val.is_null() { "-".to_string() } else { s(val) });
            }
        }
        BotCmd::Pool { owner, act } => pool(c, json_out, &owner, act.unwrap_or(PoolCmd::Status)).await?,
    }
    Ok(())
}

/// The one plain line where a pool is made and where an account is added (docs/code/bots.md §6.3).
const POOL_TERMS: &str = "Pooled subscription sign-ins are outside the providers' terms (read 2026-12-06), and a provider can limit or close an account in the pool.";

async fn pool(c: &Client<'_>, json_out: bool, owner: &str, act: PoolCmd) -> anyhow::Result<()> {
    let p = format!("/v1/code/agents/{}/bots/pool", enc(owner));
    match act {
        PoolCmd::Status => {
            let v = c.get(&p).await?;
            if json_out {
                return pretty(&v);
            }
            pool_show(&v);
        }
        PoolCmd::Create { machine } => {
            eprintln!("{POOL_TERMS}");
            let v = c.post(&p, json!({ "host": { "kind": "machine", "id": machine } })).await?;
            if json_out {
                return pretty(&v);
            }
            pool_show(&v);
        }
        PoolCmd::Add { provider } => {
            let seal_key = s(&c.get(&p).await?["seal_key"]);
            if seal_key.is_empty() {
                bail!("the pool's machine hasn't connected with a roll that seals keys yet: try again once it's online");
            }
            let started = c.post(&format!("{p}/signins"), json!({ "provider": provider })).await?;
            let id = s(&started["id"]);
            eprintln!("{POOL_TERMS}\n");
            eprintln!("Sign in at this link, in any browser:\n\n  {}\n", s(&started["url"]));
            eprintln!("The provider then sends you to an address that may not load: copy it from the address bar.");
            let address = crate::secrets::read_secret("the address", false)?;
            let address = address.trim();
            anyhow::ensure!(!address.is_empty(), "no address given: nothing sent");
            let sealed = agent_proto::seal::seal_with(&seal_key, &agent_proto::pool::signin_context(&id), address).map_err(|e| anyhow::anyhow!("sealing the address: {e}"))?;
            let mut v = c.post(&format!("{p}/signins/{}/finish", enc(&id)), json!({ "sealed": sealed })).await?;
            for _ in 0..30 {
                if v["state"] != "wait" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                v = c.get(&format!("{p}/signins/{}", enc(&id))).await?;
            }
            if json_out {
                return pretty(&v);
            }
            match v["state"].as_str() {
                Some("ok") => println!("added {} ({}), lending {}% of each window", s(&v["account"]["label"]), s(&v["account"]["id"]), s(&v["account"]["cap_percent"])),
                Some("error") => bail!("the sign-in failed: {}", s(&v["error"])),
                _ => bail!("the pool's machine hasn't finished the sign-in yet: see `roll code bot pool {owner}` in a moment"),
            }
        }
        PoolCmd::Remove { id } => {
            c.call(Method::DELETE, &format!("{p}/accounts/{}", enc(&id)), None).await?;
            if json_out {
                return pretty(&json!({ "removed": id }));
            }
            println!("removed {id} from the pool");
        }
        PoolCmd::Cap { id, percent } => {
            let v = c.patch(&format!("{p}/accounts/{}", enc(&id)), json!({ "cap_percent": percent })).await?;
            if json_out {
                return pretty(&v);
            }
            pool_account_line(&v);
        }
    }
    Ok(())
}

fn pool_show(v: &Value) {
    let error = v["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default();
    println!("pool on {}: {}{error}", s(&v["host"]["label"]), s(&v["state"]));
    println!("  routing  {}, when limited: {}", s(&v["strategy"]), s(&v["when_limited"]));
    println!("  live     {} of {}", s(&v["live"]), s(&v["live_limit"]));
    let accounts = v["accounts"].as_array().cloned().unwrap_or_default();
    if accounts.is_empty() {
        println!("  no accounts yet: roll code bot pool <org> add claude");
    }
    accounts.iter().for_each(pool_account_line);
}

fn pool_account_line(a: &Value) {
    let windows: Vec<String> = a["health"]["windows"].as_array().into_iter().flatten().map(|w| format!("{} {}%", s(&w["id"]), s(&w["used_percent"]))).collect();
    let on = if a["enabled"] == true { "" } else { " (off)" };
    println!("{:<20} {:<28} {:<10} cap {}%{on}  {}", s(&a["id"]), s(&a["label"]), s(&a["health"]["state"]), s(&a["cap_percent"]), windows.join(", "));
}

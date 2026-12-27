//! `roll agent machine …`: the owner's machines' roles, colours, tags and lifetimes
//! (docs/code/agents.md, "Roles") through `/v1/code/agents/{owner}/machines…`, with an owner
//! token (`--token` or ROLL_CODE_TOKEN).

use crate::login::RollAuth as _;
use anyhow::{Context, bail};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{Map, Value, json};

#[derive(clap::Args)]
pub struct Machines {
    /// Whose machines (an owner's name).
    #[arg(long, env = "ROLL_OWNER")]
    owner: String,
    /// An owner token (rlc_…).
    #[arg(long, env = "ROLL_CODE_TOKEN", hide_env_values = true)]
    token: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the machines: each one's role, colour, tags and when a temporary one goes.
    List,
    /// Update a sandbox by machine name or id. Restarts the sandbox and gateway. Keeps home and disk volumes, discards memory and temporary files.
    Update { machine: String },
    /// Set a machine's role, colour, tags or lifetime (by name or id).
    Set {
        machine: String,
        /// management, gateway, development, checks, temporary, or any other words (`none` clears it).
        #[arg(long)]
        role: Option<String>,
        /// blue, sky, teal, green, lime, yellow, red, pink, violet or slate (`auto` clears it).
        #[arg(long)]
        color: Option<String>,
        /// A tag to filter by; again for more. Replaces its tags.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Clear its tags.
        #[arg(long, conflicts_with = "tags")]
        no_tags: bool,
        /// Make it temporary: `24h` or `3d` after it was last used, or a time (`2026-12-24T18:00:00Z`, `2026-12-24`).
        #[arg(long, conflicts_with = "keep")]
        expires: Option<String>,
        /// Keep it: it's no longer temporary.
        #[arg(long)]
        keep: bool,
    },
}

/// `--expires` as the API takes it: `{"idle_minutes": N}`, `{"idle_hours": N}` or `{"at": <unix ms>}`.
fn lifetime(s: &str) -> anyhow::Result<Value> {
    let s = s.trim();
    if let Some(n) = s.strip_suffix('m').and_then(|n| n.parse::<u32>().ok()) {
        return Ok(json!({ "idle_minutes": n }));
    }
    if let Some(n) = s.strip_suffix('h').and_then(|n| n.parse::<u32>().ok()) {
        return Ok(json!({ "idle_hours": n }));
    }
    if let Some(n) = s.strip_suffix('d').and_then(|n| n.parse::<u32>().ok()) {
        return Ok(json!({ "idle_hours": n.saturating_mul(24) }));
    }
    let at = chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.timestamp_millis())
        .or_else(|_| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map(|d| d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc().timestamp_millis()))
        .with_context(|| format!("--expires {s:?}: say `30m` (a sandbox), `24h`, `3d`, or a time like 2026-12-24T18:00:00Z"))?;
    Ok(json!({ "at": at }))
}

/// The body of `PATCH …/machines/{machine}`.
fn patch(role: Option<String>, color: Option<String>, tags: Vec<String>, no_tags: bool, expires: Option<String>, keep: bool) -> anyhow::Result<Value> {
    let mut b = Map::new();
    if let Some(r) = role {
        b.insert("role".into(), if r.eq_ignore_ascii_case("none") { Value::Null } else { json!(r) });
    }
    if let Some(c) = color {
        b.insert("color".into(), if c.eq_ignore_ascii_case("auto") { Value::Null } else { json!(c.to_lowercase()) });
    }
    if no_tags || !tags.is_empty() {
        b.insert("tags".into(), json!(tags));
    }
    if let Some(e) = expires {
        b.insert("temporary".into(), lifetime(&e)?);
    }
    if keep {
        b.insert("temporary".into(), Value::Null);
    }
    if b.is_empty() {
        bail!("say what to set: --role, --color, --tag, --no-tags, --expires or --keep");
    }
    Ok(Value::Object(b))
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn when(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64).map_or_else(|| ms.to_string(), |t| t.format("%Y-%m-%d %H:%M UTC").to_string())
}

fn line(m: &Value) -> String {
    let a = &m["appearance"];
    let tags = a["tags"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")).unwrap_or_default();
    let mut s = format!(
        "{}  {:<16} {:<12} {:<7} {}",
        m["id"].as_str().unwrap_or("-"),
        m["name"].as_str().unwrap_or("-"),
        a["role"].as_str().unwrap_or("-"),
        a["color"].as_str().unwrap_or("auto"),
        if tags.is_empty() { "-".into() } else { tags }
    );
    if let Some(at) = m["temporary"]["expires_at"].as_u64() {
        s.push_str(&format!("  goes {}", when(at)));
        if let Some(w) = m["temporary"]["waiting"].as_str() {
            s.push_str(&format!(" (waiting: {w})"));
        }
    }
    s
}

pub async fn run(base: &str, json_out: bool, m: Machines) -> anyhow::Result<()> {
    let base = base.trim_end_matches('/');
    let http = crate::http().build().expect("an HTTP client");
    let token = m.token.filter(|t| !t.is_empty());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (http, token) = (&http, &token);
        async move {
            let mut req = http.request(method, format!("{base}{path}"));
            if let Some(t) = token {
                req = req.roll_auth(t);
            }
            if let Some(b) = body {
                req = req.json(&b);
            }
            let res = req.send().await.with_context(|| format!("can't reach {base}"))?;
            let status = res.status();
            let v: Value = res.json().await.unwrap_or(Value::Null);
            if !status.is_success() {
                bail!("{}", v["error"].as_str().map_or_else(|| format!("HTTP {status}"), str::to_string));
            }
            Ok::<_, anyhow::Error>(v)
        }
    };
    let root = format!("/v1/code/agents/{}/machines", enc(&m.owner));
    let all = call(Method::GET, root.clone(), None).await?;
    let out = match m.cmd {
        Cmd::List => {
            if !json_out {
                for x in all.as_array().into_iter().flatten() {
                    println!("{}", line(x));
                }
                return Ok(());
            }
            all
        }
        Cmd::Update { machine } => {
            let machines = all.as_array().context("missing machines")?;
            let found = match machines.iter().find(|x| x["id"] == machine) {
                Some(x) => x,
                None => {
                    let mut matches = machines.iter().filter(|x| x["name"] == machine);
                    let x = matches.next().with_context(|| format!("no machine {machine:?}"))?;
                    if matches.next().is_some() {
                        bail!("several machines named {machine:?}, use the machine id");
                    }
                    x
                }
            };
            let root = format!("/v1/code/agents/{}/sandboxes", enc(&m.owner));
            let list = call(Method::GET, root.clone(), None).await?;
            let sandbox = list["sandboxes"].as_array().into_iter().flatten().find(|s| s["machine"] == found["id"])
                .with_context(|| format!("{machine:?} isn't a sandbox"))?;
            let id = sandbox["id"].as_str().context("missing sandbox id")?;
            let v = call(Method::POST, format!("{root}/{}/update", enc(id)), None).await?;
            if !json_out {
                if let Some(e) = v["error"].as_str() {
                    bail!("{e}");
                }
                let status = if v["image_failed"] == true {
                    bail!("{machine}: update failed, the sandbox kept its previous image");
                } else if v["image_pending"] == true {
                    if v["status"] == "stopped" { "updating on next start" } else { "updating" }
                } else if v["update_available"] == true {
                    "update available"
                } else {
                    "up to date"
                };
                println!("{machine}: {status}");
                return Ok(());
            }
            v
        }
        Cmd::Set { machine, role, color, tags, no_tags, expires, keep } => {
            let body = patch(role, color, tags, no_tags, expires, keep)?;
            let found = all.as_array().into_iter().flatten().find(|x| x["id"] == machine.as_str() || x["name"] == machine.as_str());
            let id = found.and_then(|x| x["id"].as_str()).with_context(|| format!("no machine {machine:?}"))?;
            let v = call(Method::PATCH, format!("{root}/{}", enc(id)), Some(body)).await?;
            if !json_out {
                println!("{}", line(&v));
                return Ok(());
            }
            v
        }
    };
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expires_reads_hours_days_and_times() {
        assert_eq!(lifetime("30m").unwrap(), json!({ "idle_minutes": 30 }));
        assert_eq!(lifetime("24h").unwrap(), json!({ "idle_hours": 24 }));
        assert_eq!(lifetime("3d").unwrap(), json!({ "idle_hours": 72 }));
        assert_eq!(lifetime("2026-12-24T18:00:00Z").unwrap(), json!({ "at": 1_798_135_200_000i64 }));
        assert_eq!(lifetime("2026-12-24").unwrap(), json!({ "at": 1_798_070_400_000i64 }));
        assert!(lifetime("soon").is_err());
        assert_eq!(patch(Some("none".into()), None, vec![], true, None, true).unwrap(), json!({ "role": null, "tags": [], "temporary": null }));
    }
}

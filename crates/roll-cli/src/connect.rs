//! `roll connect <key>`: this computer's coding tools pointed at an owner's model gateway through
//! its public address (docs/code/gateway.md, "The public address"), with the key the dashboard's
//! Connect made for it.
//!
//! - The key's gateway is asked of roll (`GET <ROLL_GATEWAY_URL>/v1/connect`, the key as a bearer
//!   token): its address and the key's name. Nothing is changed for a key roll doesn't know.
//! - Claude Code: `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` in `~/.claude/settings.json`'s
//!   `env` (the file then readable by its owner only).
//! - Codex: `[model_providers.roll]` in `~/.codex/config.toml` (Responses at `<address>/v1`) and
//!   `model_provider = "roll"`; its key comes from `ROLL_GATEWAY_KEY`, which `~/.roll/gateway.env`
//!   (0600) holds and the shell's startup file reads (a marked block).
//! - opencode, when it's here: a `roll` provider in `~/.config/opencode/opencode.json` with the
//!   gateway's Claude models, its key from the same variable.
//!
//! Every change is written down (`~/.roll/connect-undo.json`, 0600) before the next, and
//! `roll connect --undo` puts each one back: a key's earlier value, a file roll made removed, the
//! rest of every file as it is now. Connecting again undoes the last connect first. The key never
//! goes on a command line roll runs, in a log, or in an error.

use anyhow::{Context, bail};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Args)]
pub struct Connect {
    /// The key Connect in the dashboard made for this computer (`rgk_…`). Left out, or `-`: read
    /// from stdin, not shown.
    key: Option<String>,
    /// Put back everything `roll connect` changed on this computer.
    #[arg(long, conflicts_with = "key")]
    undo: bool,
    /// Where roll's model gateways are.
    #[arg(long, env = "ROLL_GATEWAY_URL", default_value = "https://gateway.roll.sh", hide_env_values = true)]
    gateway: String,
}

/// The environment variable Codex and opencode read the key from.
pub const KEY_ENV: &str = "ROLL_GATEWAY_KEY";
const BLOCK_START: &str = "# >>> roll connect >>>";
const BLOCK_END: &str = "# <<< roll connect <<<";

/// What `roll connect` changed, to put back.
#[derive(Serialize, Deserialize, Default)]
struct Record {
    url: String,
    changes: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    /// Keys set in a JSON file, each with its value before (none: it wasn't there).
    Json { path: PathBuf, set: Vec<(Vec<String>, Option<Value>)>, created: bool, mode: Option<u32> },
    /// Codex's config: `[model_providers.roll]` added, and the top-level `model_provider` line it had.
    Codex { path: PathBuf, model_provider: Option<String>, created: bool },
    /// A file roll wrote whole (none before).
    File { path: PathBuf },
    /// A marked block in a shell's startup file.
    Block { path: PathBuf, created: bool },
}

impl Change {
    fn path(&self) -> &Path {
        match self {
            Change::Json { path, .. } | Change::Codex { path, .. } | Change::File { path } | Change::Block { path, .. } => path,
        }
    }
}

/// What `roll connect` found on this computer.
pub struct Here {
    pub home: PathBuf,
    pub on_path: fn(&str) -> bool,
    /// The login shell's name (`zsh`, `bash`, `fish`, …).
    pub shell: Option<String>,
}

impl Here {
    fn from_env() -> anyhow::Result<Here> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).context("no home directory (HOME)")?;
        let shell = std::env::var("SHELL").ok().and_then(|s| Path::new(&s).file_name().map(|n| n.to_string_lossy().into_owned()));
        Ok(Here { home, on_path: crate::mcp_install::on_path, shell })
    }

    fn record(&self) -> PathBuf {
        self.home.join(".roll/connect-undo.json")
    }
}

#[derive(Deserialize)]
struct Lookup {
    url: String,
    name: String,
}

pub async fn run(json_out: bool, c: Connect) -> anyhow::Result<()> {
    let here = Here::from_env()?;
    if c.undo {
        let lines = undo(&here)?;
        if json_out {
            println!("{}", json!({ "undone": lines }));
        } else if lines.is_empty() {
            println!("roll connect changed nothing here.");
        } else {
            println!("Put back:");
            for l in &lines {
                println!("  {l}");
            }
        }
        return Ok(());
    }
    let key = match c.key.filter(|k| k != "-") {
        Some(k) => Zeroizing::new(k),
        None => crate::secrets::read_secret("The gateway key", false)?,
    };
    let key = Zeroizing::new(key.trim().to_string());
    if !roll_auth::credentials::checksum_ok(&key) || !key.starts_with(roll_auth::credentials::GATEWAY_KEY_PREFIX) {
        bail!("that isn't a roll gateway key (rgk_…, from Connect in the gateway's window): nothing changed");
    }
    let http = crate::http().timeout(std::time::Duration::from_secs(20)).build()?;
    let base = c.gateway.trim_end_matches('/');
    let r = http.get(format!("{base}/v1/connect")).bearer_auth(key.as_str()).send().await.with_context(|| format!("asking {base} where the key's gateway is"))?;
    if r.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("roll doesn't know this key (revoked, or its gateway removed): nothing changed");
    }
    if !r.status().is_success() {
        bail!("{base} answered {}: nothing changed", r.status());
    }
    let found: Lookup = r.json().await.context("reading the key's gateway")?;
    let url = checked_url(&found.url, base)?;
    let models = claude_models(&http, &url, &key).await;
    let (changed, skipped) = connect(&here, &url, &key, &models)?;
    if json_out {
        println!("{}", json!({ "url": url, "name": found.name, "changed": changed, "skipped": skipped }));
        return Ok(());
    }
    println!("Connected to {url} as {}.", found.name);
    for l in &changed {
        println!("  changed: {l}");
    }
    for l in &skipped {
        println!("  {l}");
    }
    if changed.is_empty() {
        println!("Found no Claude Code, Codex or opencode here. Point a tool at {url} with the key as its API key.");
    } else {
        println!("Open a new terminal for the change to the shell to take. Undo it all with: roll connect --undo");
    }
    Ok(())
}

/// The gateway's address roll gave, if it's one: http(s), no path, on the same scheme as roll's.
fn checked_url(url: &str, base: &str) -> anyhow::Result<String> {
    let u = url::Url::parse(url).context("roll answered an address that isn't one")?;
    let b = url::Url::parse(base).context("ROLL_GATEWAY_URL isn't a URL")?;
    if u.scheme() != b.scheme() || !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() || u.path() != "/" || u.query().is_some() {
        bail!("roll answered an address roll connect doesn't use ({url}): nothing changed");
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// The gateway's Claude models, as the key may use them (for opencode, which lists a provider's).
async fn claude_models(http: &reqwest::Client, url: &str, key: &str) -> Vec<String> {
    let Ok(r) = http.get(format!("{url}/v1/models")).bearer_auth(key).header("anthropic-version", "2023-06-01").send().await else { return Vec::new() };
    let Ok(v) = r.json::<Value>().await else { return Vec::new() };
    let mut ids: Vec<String> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).filter(|id| id.starts_with("claude")).map(str::to_string).collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Sets this computer's tools up for `url` with `key`: what changed, and what was left and why.
pub fn connect(here: &Here, url: &str, key: &str, models: &[String]) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    if here.record().exists() {
        undo(here)?;
    }
    let mut record = Record { url: url.to_string(), changes: Vec::new() };
    let (mut changed, mut skipped) = (Vec::new(), Vec::new());
    let claude = here.home.join(".claude").is_dir() || (here.on_path)("claude");
    let codex = here.home.join(".codex").is_dir() || (here.on_path)("codex");
    let opencode = here.home.join(".config/opencode").is_dir() || (here.on_path)("opencode");

    if claude {
        let path = crate::mcp_install::claude_settings(&here.home);
        let sets = [(vec!["env", "ANTHROPIC_BASE_URL"], json!(url)), (vec!["env", "ANTHROPIC_AUTH_TOKEN"], json!(key))];
        match json_set(&path, &sets) {
            Ok(c) => {
                record.changes.push(c);
                save(here, &record)?;
                changed.push(format!("Claude Code ({}: ANTHROPIC_BASE_URL and ANTHROPIC_AUTH_TOKEN)", path.display()));
            }
            Err(e) => skipped.push(format!("skipped Claude Code: {e:#}")),
        }
    }
    let needs_env = codex || opencode;
    if codex {
        let path = here.home.join(".codex/config.toml");
        match codex_set(&path, url) {
            Ok(c) => {
                record.changes.push(c);
                save(here, &record)?;
                changed.push(format!("Codex ({}: [model_providers.roll], model_provider = \"roll\"; its key from {KEY_ENV})", path.display()));
            }
            Err(e) => skipped.push(format!("skipped Codex: {e:#}")),
        }
    }
    if opencode {
        let path = here.home.join(".config/opencode/opencode.json");
        if models.is_empty() {
            skipped.push("skipped opencode: the gateway named no Claude model for this key".into());
        } else {
            let listed: serde_json::Map<String, Value> = models.iter().map(|m| (m.clone(), json!({ "name": m }))).collect();
            let provider = json!({
                "npm": "@ai-sdk/anthropic",
                "name": "roll gateway",
                "options": { "baseURL": format!("{url}/v1"), "apiKey": format!("{{env:{KEY_ENV}}}") },
                "models": listed,
            });
            match json_set(&path, &[(vec!["provider", "roll"], provider)]) {
                Ok(c) => {
                    record.changes.push(c);
                    save(here, &record)?;
                    changed.push(format!("opencode ({}: the roll provider; its key from {KEY_ENV})", path.display()));
                }
                Err(e) => skipped.push(format!("skipped opencode: {e:#}")),
            }
        }
    }
    if needs_env && record.changes.iter().any(|c| !c.path().ends_with(".claude/settings.json")) {
        let env = here.home.join(".roll/gateway.env");
        write_private(&env, &format!("{KEY_ENV}={key}\n"))?;
        record.changes.push(Change::File { path: env.clone() });
        save(here, &record)?;
        changed.push(format!("{} ({KEY_ENV}, readable by you only)", env.display()));
        match shell_block(here) {
            Ok(Some(c)) => {
                changed.push(format!("{} (reads {})", c.path().display(), env.display()));
                record.changes.push(c);
                save(here, &record)?;
            }
            Ok(None) => skipped.push(format!("your shell isn't zsh, bash or fish: have it set {KEY_ENV} from {}", env.display())),
            Err(e) => skipped.push(format!("your shell's startup file: {e:#}; have it set {KEY_ENV} from {}", env.display())),
        }
    }
    if record.changes.is_empty() {
        let _ = std::fs::remove_file(here.record());
    }
    Ok((changed, skipped))
}

/// Puts back everything the last `roll connect` changed (newest first): what was put back.
pub fn undo(here: &Here) -> anyhow::Result<Vec<String>> {
    let path = here.record();
    let record: Record = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} isn't roll connect's", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut done = Vec::new();
    for c in record.changes.iter().rev() {
        let p = c.path().display().to_string();
        match c {
            Change::Json { path, set, created, mode } => json_unset(path, set, *created, *mode)?,
            Change::Codex { path, model_provider, created } => codex_unset(path, model_provider.as_deref(), *created)?,
            Change::File { path } => match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
            Change::Block { path, created } => block_unset(path, *created)?,
        }
        done.push(p);
    }
    std::fs::remove_file(&path)?;
    Ok(done)
}

fn save(here: &Here, record: &Record) -> anyhow::Result<()> {
    write_private(&here.record(), &format!("{}\n", serde_json::to_string_pretty(record)?))
}

/// A file only its owner reads (created so: never readable by others even for a moment).
fn write_private(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("roll-tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    {
        use std::io::Write as _;
        let mut f = o.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o7777)
}
#[cfg(not(unix))]
fn mode_of(_: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}

fn read_json(path: &Path) -> anyhow::Result<Option<Value>> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(Some(json!({}))),
        Ok(t) => {
            let v: Value = serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("{} isn't JSON ({e}): left as it is", path.display()))?;
            if !v.is_object() {
                bail!("{} isn't a JSON object: left as it is", path.display());
            }
            Ok(Some(v))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The object at `path` inside `doc`, made as needed; none when something on the way isn't one.
fn object_at<'a>(doc: &'a mut Value, path: &[String]) -> Option<&'a mut serde_json::Map<String, Value>> {
    let mut at = doc.as_object_mut()?;
    for k in path {
        at = at.entry(k.clone()).or_insert_with(|| json!({})).as_object_mut()?;
    }
    Some(at)
}

/// Sets each key path in a JSON file (made if it isn't there), remembering what each held; the file
/// is then readable by its owner only (it holds the key).
fn json_set(path: &Path, sets: &[(Vec<&str>, Value)]) -> anyhow::Result<Change> {
    let existing = read_json(path)?;
    let created = existing.is_none();
    let mut doc = existing.unwrap_or_else(|| json!({}));
    let mut was = Vec::new();
    for (keys, value) in sets {
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        let (last, parents) = keys.split_last().context("an empty key")?;
        let Some(obj) = object_at(&mut doc, parents) else { bail!("{}'s {} isn't an object: left as it is", path.display(), parents.join(".")) };
        was.push((keys.clone(), obj.insert(last.clone(), value.clone())));
    }
    let mode = mode_of(path);
    crate::mcp_install::write(path, &format!("{}\n", serde_json::to_string_pretty(&doc)?))?;
    set_mode(path, 0o600)?;
    Ok(Change::Json { path: path.to_path_buf(), set: was, created, mode })
}

fn json_unset(path: &Path, set: &[(Vec<String>, Option<Value>)], created: bool, mode: Option<u32>) -> anyhow::Result<()> {
    let Some(mut doc) = read_json(path)? else { return Ok(()) };
    for (keys, before) in set.iter().rev() {
        let Some((last, parents)) = keys.split_last() else { continue };
        let Some(obj) = object_at(&mut doc, parents) else { continue };
        match before {
            Some(v) => {
                obj.insert(last.clone(), v.clone());
            }
            None => {
                obj.remove(last);
            }
        }
        // Objects roll made on the way, now empty, go too.
        for depth in (1..=parents.len()).rev() {
            let (up, name) = (&parents[..depth - 1], &parents[depth - 1]);
            if let Some(o) = object_at(&mut doc, up)
                && o.get(name).and_then(Value::as_object).is_some_and(|m| m.is_empty())
            {
                o.remove(name);
            }
        }
    }
    if created && doc.as_object().is_some_and(|o| o.is_empty()) {
        std::fs::remove_file(path)?;
        return Ok(());
    }
    crate::mcp_install::write(path, &format!("{}\n", serde_json::to_string_pretty(&doc)?))?;
    if let Some(m) = mode {
        set_mode(path, m)?;
    }
    Ok(())
}

/// The top-level `model_provider = …` line of a Codex config: (its index, the line).
fn top_level_line(text: &str, name: &str) -> Option<(usize, String)> {
    for (i, l) in text.lines().enumerate() {
        let t = l.trim_start();
        if t.starts_with('[') {
            return None;
        }
        if let Some(rest) = t.strip_prefix(name)
            && rest.trim_start().starts_with('=')
        {
            return Some((i, l.to_string()));
        }
    }
    None
}

fn codex_set(path: &Path, url: &str) -> anyhow::Result<Change> {
    let (text, created) = match std::fs::read_to_string(path) {
        Ok(t) => (t, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), true),
        Err(e) => return Err(e.into()),
    };
    let parsed: toml::Table = text.parse().map_err(|e| anyhow::anyhow!("{} isn't TOML ({e}): left as it is", path.display()))?;
    if parsed.get("model_providers").and_then(|m| m.get("roll")).is_some() {
        bail!("{} has a [model_providers.roll] of its own: left as it is", path.display());
    }
    let ours = "model_provider = \"roll\"";
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let before = match top_level_line(&text, "model_provider") {
        Some((i, line)) => {
            lines[i] = ours.to_string();
            Some(line)
        }
        None => {
            lines.insert(0, ours.to_string());
            None
        }
    };
    let mut next = lines.join("\n");
    if !next.ends_with('\n') {
        next.push('\n');
    }
    let section = format!(
        "\n[model_providers.roll]\nname = \"roll gateway\"\nbase_url = {}\nenv_key = \"{KEY_ENV}\"\nwire_api = \"responses\"\n",
        toml::Value::String(format!("{url}/v1"))
    );
    next.push_str(&section);
    next.parse::<toml::Table>().map_err(|e| anyhow::anyhow!("{} would no longer be TOML ({e}): left as it is", path.display()))?;
    crate::mcp_install::write(path, &next)?;
    Ok(Change::Codex { path: path.to_path_buf(), model_provider: before, created })
}

fn codex_unset(path: &Path, before: Option<&str>, created: bool) -> anyhow::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let Some(mut text) = crate::mcp_install::without_sections(&text, "model_providers", &["roll".to_string()]) else {
        bail!("{} names [model_providers.roll] in a way roll can't take out: take it out yourself", path.display());
    };
    if let Some((i, line)) = top_level_line(&text, "model_provider")
        && line.trim() == "model_provider = \"roll\""
    {
        let mut lines: Vec<&str> = text.lines().collect();
        match before {
            Some(b) => lines[i] = b,
            None => {
                lines.remove(i);
            }
        }
        text = lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
    }
    let text = text.trim_end_matches('\n').to_string();
    if created && text.trim().is_empty() {
        std::fs::remove_file(path)?;
        return Ok(());
    }
    crate::mcp_install::write(path, &format!("{text}\n"))
}

/// The shell's startup file gets a marked block reading `~/.roll/gateway.env`.
fn shell_block(here: &Here) -> anyhow::Result<Option<Change>> {
    let (path, body) = match here.shell.as_deref() {
        Some("zsh") => (here.home.join(".zshrc"), "[ -f \"$HOME/.roll/gateway.env\" ] && { set -a; . \"$HOME/.roll/gateway.env\"; set +a; }"),
        Some("bash") => (here.home.join(".bashrc"), "[ -f \"$HOME/.roll/gateway.env\" ] && { set -a; . \"$HOME/.roll/gateway.env\"; set +a; }"),
        Some("fish") => (
            here.home.join(".config/fish/conf.d/roll-gateway.fish"),
            "test -f ~/.roll/gateway.env; and for line in (cat ~/.roll/gateway.env); set -gx (string split -m1 = $line); end",
        ),
        _ => return Ok(None),
    };
    let (text, created) = match std::fs::read_to_string(&path) {
        Ok(t) => (t, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), true),
        Err(e) => return Err(e.into()),
    };
    let gap = if text.is_empty() || text.ends_with("\n\n") { "" } else if text.ends_with('\n') { "\n" } else { "\n\n" };
    crate::mcp_install::write(&path, &format!("{text}{gap}{BLOCK_START}\n{body}\n{BLOCK_END}\n"))?;
    Ok(Some(Change::Block { path, created }))
}

fn block_unset(path: &Path, created: bool) -> anyhow::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let (Some(start), Some(end)) = (text.find(BLOCK_START), text.find(BLOCK_END)) else { return Ok(()) };
    if end < start {
        return Ok(());
    }
    let after = &text[end + BLOCK_END.len()..];
    let after = after.strip_prefix('\n').unwrap_or(after);
    // The block came after a blank line (`shell_block`'s gap): that goes with it.
    let head = &text[..start];
    let next = format!("{}{after}", head.strip_suffix('\n').unwrap_or(head));
    if created && next.trim().is_empty() {
        std::fs::remove_file(path)?;
        return Ok(());
    }
    crate::mcp_install::write(path, &next)
}

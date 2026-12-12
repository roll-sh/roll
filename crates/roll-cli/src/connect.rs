//! `roll connect`: this computer's coding tools pointed at an owner's model gateway through its
//! public address (docs/code/gateway.md, "The public address"), with the key the dashboard's
//! Connect made for it. The key is asked for (not shown) or read from stdin, never an argument, so
//! it stays out of the shell's history and the process list.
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
//! Files are written whole through a new file made readable by its owner only (so a key is never
//! in a file others can read, even for a moment) and moved into place; a file that's a link is
//! written through to where it points (the link stays), and a file that was there is copied to
//! `~/.roll/connect-backups/` first. Every change is written down (`~/.roll/connect-undo.json`,
//! 0600) before the next, and `roll connect --undo` puts each one back, but only where it's still
//! what `roll connect` set: anything changed since is left as it is, and said so. Connecting again
//! undoes the last connect first. The key never goes on a command line, in a log, or in an error.

use anyhow::{Context, bail};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Args)]
pub struct Connect {
    /// Put back what `roll connect` changed on this computer (what's been changed since is left).
    #[arg(long)]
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

/// A key path set in a JSON file: what it held before (none: it wasn't there), and the SHA-256 of
/// what `roll connect` set (so undo can tell it's still that, without keeping the key here).
#[derive(Serialize, Deserialize)]
struct Set {
    keys: Vec<String>,
    before: Option<Value>,
    ours: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    /// Keys set in a JSON file.
    Json { path: PathBuf, set: Vec<Set>, created: bool, mode: Option<u32> },
    /// Codex's config: `[model_providers.roll]` added (at `base_url`), and the top-level
    /// `model_provider` line it had.
    Codex { path: PathBuf, model_provider: Option<String>, created: bool, base_url: String },
    /// A file roll wrote whole (none before), the SHA-256 of what it wrote.
    File { path: PathBuf, ours: String },
    /// A marked block in a shell's startup file, holding `body`.
    Block { path: PathBuf, created: bool, body: String },
}

impl Change {
    fn path(&self) -> &Path {
        match self {
            Change::Json { path, .. } | Change::Codex { path, .. } | Change::File { path, .. } | Change::Block { path, .. } => path,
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

    fn backups(&self) -> PathBuf {
        self.home.join(".roll/connect-backups")
    }
}

/// What an undo did: what it put back, and what it left because it changed since.
#[derive(Default)]
pub struct Undone {
    pub put_back: Vec<String>,
    pub left: Vec<String>,
}

#[derive(Deserialize)]
struct Lookup {
    url: String,
    name: String,
}

pub async fn run(json_out: bool, c: Connect) -> anyhow::Result<()> {
    let here = Here::from_env()?;
    if c.undo {
        let u = undo(&here)?;
        if json_out {
            println!("{}", json!({ "undone": u.put_back, "left": u.left }));
            return Ok(());
        }
        if u.put_back.is_empty() && u.left.is_empty() {
            println!("roll connect changed nothing here.");
        }
        if !u.put_back.is_empty() {
            println!("Put back:");
            for l in &u.put_back {
                println!("  {l}");
            }
        }
        if !u.left.is_empty() {
            println!("Left as it is (changed since roll connect set it):");
            for l in &u.left {
                println!("  {l}");
            }
        }
        return Ok(());
    }
    let key = crate::secrets::read_secret("The gateway key (rgk_…, from New key in the gateway's Connect)", false)?;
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
    let (mut changed, mut skipped) = (Vec::new(), Vec::new());
    if here.record().exists() {
        for l in undo(here)?.left {
            skipped.push(format!("left as it is from the last roll connect (changed since): {l}"));
        }
    }
    let mut record = Record { url: url.to_string(), changes: Vec::new() };
    let claude = here.home.join(".claude").is_dir() || (here.on_path)("claude");
    let codex = here.home.join(".codex").is_dir() || (here.on_path)("codex");
    let opencode = here.home.join(".config/opencode").is_dir() || (here.on_path)("opencode");

    if claude {
        let path = crate::mcp_install::claude_settings(&here.home);
        let sets = [(vec!["env", "ANTHROPIC_BASE_URL"], json!(url)), (vec!["env", "ANTHROPIC_AUTH_TOKEN"], json!(key))];
        match json_set(here, &path, &sets) {
            Ok((c, backup)) => {
                record.changes.push(c);
                save(here, &record)?;
                changed.push(format!("Claude Code ({}: ANTHROPIC_BASE_URL and ANTHROPIC_AUTH_TOKEN){}", path.display(), backed_up(backup)));
            }
            Err(e) => skipped.push(format!("skipped Claude Code: {e:#}")),
        }
    }
    let needs_env = codex || opencode;
    if codex {
        let path = here.home.join(".codex/config.toml");
        match codex_set(here, &path, url) {
            Ok((c, backup)) => {
                record.changes.push(c);
                save(here, &record)?;
                changed.push(format!("Codex ({}: [model_providers.roll], model_provider = \"roll\"; its key from {KEY_ENV}){}", path.display(), backed_up(backup)));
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
            match json_set(here, &path, &[(vec!["provider", "roll"], provider)]) {
                Ok((c, backup)) => {
                    record.changes.push(c);
                    save(here, &record)?;
                    changed.push(format!("opencode ({}: the roll provider; its key from {KEY_ENV}){}", path.display(), backed_up(backup)));
                }
                Err(e) => skipped.push(format!("skipped opencode: {e:#}")),
            }
        }
    }
    if needs_env && record.changes.iter().any(|c| !c.path().ends_with(".claude/settings.json")) {
        let env = here.home.join(".roll/gateway.env");
        let text = Zeroizing::new(format!("{KEY_ENV}={key}\n"));
        write_file(&env, &text, Mode::Private)?;
        record.changes.push(Change::File { path: env.clone(), ours: fingerprint(&text) });
        save(here, &record)?;
        changed.push(format!("{} ({KEY_ENV}, readable by you only)", env.display()));
        match shell_block(here) {
            Ok(Some((c, backup))) => {
                changed.push(format!("{} (reads {}){}", c.path().display(), env.display(), backed_up(backup)));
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

fn backed_up(backup: Option<PathBuf>) -> String {
    backup.map(|b| format!(", as it was in {}", b.display())).unwrap_or_default()
}

/// Puts back what the last `roll connect` changed (newest first), where it's still what roll
/// connect set: what was put back, and what was left because it changed since.
pub fn undo(here: &Here) -> anyhow::Result<Undone> {
    let path = here.record();
    let record: Record = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} isn't roll connect's", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Undone::default()),
        Err(e) => return Err(e.into()),
    };
    let mut u = Undone::default();
    for c in record.changes.iter().rev() {
        let p = c.path().display().to_string();
        let left = match c {
            Change::Json { path, set, created, mode } => json_unset(path, set, *created, *mode)?,
            Change::Codex { path, model_provider, created, base_url } => codex_unset(path, model_provider.as_deref(), *created, base_url)?,
            Change::File { path, ours } => match std::fs::read_to_string(path).map(Zeroizing::new) {
                Ok(t) if fingerprint(&t) == *ours => {
                    std::fs::remove_file(path)?;
                    Vec::new()
                }
                Ok(_) => vec![String::new()],
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(e.into()),
            },
            Change::Block { path, created, body } => block_unset(path, *created, body)?,
        };
        if left.is_empty() {
            u.put_back.push(p);
        } else {
            u.left.extend(left.into_iter().map(|what| if what.is_empty() { p.clone() } else { format!("{p}: {what}") }));
        }
    }
    std::fs::remove_file(&path)?;
    Ok(u)
}

fn save(here: &Here, record: &Record) -> anyhow::Result<()> {
    write_file(&here.record(), &format!("{}\n", serde_json::to_string_pretty(record)?), Mode::Private)
}

/// The SHA-256 of what `roll connect` wrote somewhere, hex.
fn fingerprint(text: &str) -> String {
    use roll_crypto::sha2::Digest as _;
    roll_crypto::sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn value_fingerprint(v: &Value) -> String {
    fingerprint(&Zeroizing::new(v.to_string()))
}

/// Who may read a file roll writes.
#[derive(Clone, Copy)]
enum Mode {
    /// Its owner only (0600): it holds a key.
    Private,
    /// As it was (0644 when it's new).
    Keep,
}

/// Where a write to `path` goes: `path`, or where it points when it's a link (the link stays a link).
/// A link to nothing is refused.
fn resolved(path: &Path) -> anyhow::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path).map_err(|_| anyhow::anyhow!("{} is a link to a file that isn't there: left as it is", path.display())),
        _ => Ok(path.to_path_buf()),
    }
}

/// Copies `path` as it is (if it's there) to `~/.roll/connect-backups/` (readable by its owner only):
/// where it went.
fn back_up(here: &Here, path: &Path) -> anyhow::Result<Option<PathBuf>> {
    let text = match std::fs::read(resolved(path)?) {
        Ok(t) => Zeroizing::new(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let rel = path.strip_prefix(&here.home).unwrap_or(path);
    let name: String = rel.to_string_lossy().chars().map(|c| if c == '/' || c == '\\' || c == ':' { '%' } else { c }).collect();
    let to = here.backups().join(name.trim_start_matches('%'));
    write_bytes(&to, &text, Mode::Private)?;
    Ok(Some(to))
}

/// Writes `text` to `path` (through a link to where it points): a new file, made readable by its
/// owner only before anything is in it, then given `mode` and moved into place.
fn write_file(path: &Path, text: &str, mode: Mode) -> anyhow::Result<()> {
    write_bytes(path, text.as_bytes(), mode)
}

fn write_bytes(path: &Path, bytes: &[u8], mode: Mode) -> anyhow::Result<()> {
    let path = resolved(path)?;
    let dir = path.parent().context("a file with no folder")?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().context("a file with no name")?.to_string_lossy().into_owned();
    let tmp = dir.join(format!(".{name}.roll-tmp"));
    let _ = std::fs::remove_file(&tmp);
    let was = mode_of(&path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    let written = (|| -> anyhow::Result<()> {
        use std::io::Write as _;
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if let Mode::Keep = mode {
            set_mode(&tmp, was.unwrap_or(0o644))?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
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
/// is then readable by its owner only (it holds the key). Where the file was backed up.
fn json_set(here: &Here, path: &Path, sets: &[(Vec<&str>, Value)]) -> anyhow::Result<(Change, Option<PathBuf>)> {
    let existing = read_json(path)?;
    let created = existing.is_none();
    let mut doc = existing.unwrap_or_else(|| json!({}));
    let mut was = Vec::new();
    for (keys, value) in sets {
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        let (last, parents) = keys.split_last().context("an empty key")?;
        let Some(obj) = object_at(&mut doc, parents) else { bail!("{}'s {} isn't an object: left as it is", path.display(), parents.join(".")) };
        let before = obj.insert(last.clone(), value.clone());
        was.push(Set { keys: keys.clone(), before, ours: value_fingerprint(value) });
    }
    let mode = mode_of(path);
    let backup = back_up(here, path)?;
    write_file(path, &Zeroizing::new(format!("{}\n", serde_json::to_string_pretty(&doc)?)), Mode::Private)?;
    Ok((Change::Json { path: path.to_path_buf(), set: was, created, mode }, backup))
}

/// Puts each key path back where it still holds what roll connect set: the ones left.
fn json_unset(path: &Path, set: &[Set], created: bool, mode: Option<u32>) -> anyhow::Result<Vec<String>> {
    let Some(mut doc) = read_json(path)? else { return Ok(Vec::new()) };
    let mut left = Vec::new();
    for s in set.iter().rev() {
        let Some((last, parents)) = s.keys.split_last() else { continue };
        let Some(obj) = object_at(&mut doc, parents) else { continue };
        if obj.get(last).map(value_fingerprint).as_deref() != Some(s.ours.as_str()) {
            if obj.contains_key(last) {
                left.push(s.keys.join("."));
            }
            continue;
        }
        match &s.before {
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
        std::fs::remove_file(resolved(path)?)?;
        return Ok(left);
    }
    write_file(path, &Zeroizing::new(format!("{}\n", serde_json::to_string_pretty(&doc)?)), Mode::Private)?;
    if let Some(m) = mode {
        set_mode(&resolved(path)?, m)?;
    }
    Ok(left)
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

/// The `[model_providers.roll]` roll connect writes for `base_url`.
fn codex_section(base_url: &str) -> toml::Table {
    let mut t = toml::Table::new();
    t.insert("name".into(), "roll gateway".into());
    t.insert("base_url".into(), base_url.into());
    t.insert("env_key".into(), KEY_ENV.into());
    t.insert("wire_api".into(), "responses".into());
    t
}

fn codex_set(here: &Here, path: &Path, url: &str) -> anyhow::Result<(Change, Option<PathBuf>)> {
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
    let base_url = format!("{url}/v1");
    let s = codex_section(&base_url);
    let section = format!("\n[model_providers.roll]\nname = {}\nbase_url = {}\nenv_key = {}\nwire_api = {}\n", s["name"], s["base_url"], s["env_key"], s["wire_api"]);
    next.push_str(&section);
    next.parse::<toml::Table>().map_err(|e| anyhow::anyhow!("{} would no longer be TOML ({e}): left as it is", path.display()))?;
    let backup = back_up(here, path)?;
    write_file(path, &next, Mode::Keep)?;
    Ok((Change::Codex { path: path.to_path_buf(), model_provider: before, created, base_url }, backup))
}

fn codex_unset(path: &Path, before: Option<&str>, created: bool, base_url: &str) -> anyhow::Result<Vec<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut left = Vec::new();
    let parsed: Option<toml::Table> = text.parse().ok();
    let section = parsed.as_ref().and_then(|t| t.get("model_providers")).and_then(|m| m.get("roll"));
    let mut text = match section {
        Some(s) if s.as_table() == Some(&codex_section(base_url)) => match crate::mcp_install::without_sections(&text, "model_providers", &["roll".to_string()]) {
            Some(t) => t,
            None => bail!("{} names [model_providers.roll] in a way roll can't take out: take it out yourself", path.display()),
        },
        Some(_) => {
            left.push("[model_providers.roll]".to_string());
            text
        }
        None => text,
    };
    if let Some((i, line)) = top_level_line(&text, "model_provider")
        && line.trim() == "model_provider = \"roll\""
        && left.is_empty()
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
    } else if top_level_line(&text, "model_provider").is_some_and(|(_, l)| l.trim() != "model_provider = \"roll\"") {
        left.push("model_provider".to_string());
    }
    let text = text.trim_end_matches('\n').to_string();
    if created && text.trim().is_empty() {
        std::fs::remove_file(resolved(path)?)?;
        return Ok(left);
    }
    write_file(path, &format!("{text}\n"), Mode::Keep)?;
    Ok(left)
}

/// The shell's startup file gets a marked block reading `~/.roll/gateway.env`.
fn shell_block(here: &Here) -> anyhow::Result<Option<(Change, Option<PathBuf>)>> {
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
    let backup = back_up(here, &path)?;
    write_file(&path, &format!("{text}{gap}{BLOCK_START}\n{body}\n{BLOCK_END}\n"), Mode::Keep)?;
    Ok(Some((Change::Block { path, created, body: body.to_string() }, backup)))
}

fn block_unset(path: &Path, created: bool, body: &str) -> anyhow::Result<Vec<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let (Some(start), Some(end)) = (text.find(BLOCK_START), text.find(BLOCK_END)) else { return Ok(Vec::new()) };
    if end < start {
        return Ok(Vec::new());
    }
    if text[start + BLOCK_START.len()..end].trim() != body {
        return Ok(vec!["the roll connect block".into()]);
    }
    let after = &text[end + BLOCK_END.len()..];
    let after = after.strip_prefix('\n').unwrap_or(after);
    // The block came after a blank line (`shell_block`'s gap): that goes with it.
    let head = &text[..start];
    let next = format!("{}{after}", head.strip_suffix('\n').unwrap_or(head));
    if created && next.trim().is_empty() {
        std::fs::remove_file(resolved(path)?)?;
        return Ok(Vec::new());
    }
    write_file(path, &next, Mode::Keep)?;
    Ok(Vec::new())
}

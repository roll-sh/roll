//! `roll mcp install`: roll's MCP server added to the agents installed here, as Stripe's
//! `stripe agent setup` does. Each client connects with OAuth (it asks you to sign in), never a
//! token, so nothing secret is written. A file is merged, never replaced: an entry named `roll`
//! that's there already is left alone (and said so), and anything else in the file stays.
//! Claude Code is told through its own `claude mcp add`; Cursor, VS Code (1.146's
//! `~/.copilot/mcp-config.json`) and Codex (`~/.codex/config.toml`) by their files. In search mode
//! Claude Code also gets [`CLAUDE_ASK`] in its settings' `permissions.ask`.

use crate::access::Client;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// What installing in one client did (or, dry, would do).
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Added(String),
    Already(String),
    Skipped(String),
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::Added(s) => write!(f, "added: {s}"),
            Outcome::Already(s) => write!(f, "already there: {s}"),
            Outcome::Skipped(s) => write!(f, "skipped: {s}"),
        }
    }
}

/// Where this machine's clients keep their config, and how to reach Claude Code's CLI.
pub struct Here<'a> {
    pub home: PathBuf,
    /// Whether a program is on PATH.
    pub on_path: &'a dyn Fn(&str) -> bool,
    /// Run `claude` with these arguments; whether it succeeded.
    pub claude: &'a dyn Fn(&[&str]) -> bool,
}

/// The clients found here (each one's own sign: its CLI or its config directory).
pub fn found(here: &Here<'_>) -> Vec<Client> {
    let mut out = Vec::new();
    if (here.on_path)("claude") {
        out.push(Client::ClaudeCode);
    }
    if here.home.join(".cursor").is_dir() {
        out.push(Client::Cursor);
    }
    if here.home.join(".copilot").is_dir() || (here.on_path)("code") {
        out.push(Client::Vscode);
    }
    if here.home.join(".codex").is_dir() || (here.on_path)("codex") {
        out.push(Client::Codex);
    }
    out
}

/// Add roll's server at `url` to `client` (`dry`: only say what would change).
pub fn install(here: &Here<'_>, client: Client, url: &str, dry: bool) -> anyhow::Result<Outcome> {
    match client {
        Client::ClaudeCode => {
            if !(here.on_path)("claude") {
                return Ok(Outcome::Skipped("Claude Code: no claude on PATH".into()));
            }
            // Search mode's destructive runs ask first, whoever added the server.
            let asks = if url.contains("tools=search") { claude_asks(&here.home, dry) } else { String::new() };
            if (here.claude)(&["mcp", "get", "roll"]) {
                return Ok(Outcome::Already(format!("Claude Code has a server named roll (claude mcp remove roll to replace it){asks}")));
            }
            if !dry && !(here.claude)(&["mcp", "add", "--transport", "http", "--scope", "user", "roll", url]) {
                anyhow::bail!("claude mcp add failed");
            }
            Ok(Outcome::Added(format!("Claude Code (claude mcp add --scope user roll {url}; it asks you to sign in){asks}")))
        }
        Client::Cursor | Client::Vscode => json_file(&file(&here.home, client), url, client, &[], dry),
        Client::Codex => codex(&file(&here.home, client), url, &[], dry),
        Client::ClaudeDesktop => Ok(Outcome::Skipped(format!("Claude Desktop connects in Settings → Connectors → Add custom connector: {url}"))),
        Client::Json => Ok(Outcome::Skipped("json is a config to print (roll mcp config json), not a client".into())),
    }
}

/// The file a client keeps its MCP servers in (Claude Code's user scope is `~/.claude.json`;
/// Claude Desktop's is its config file, by platform).
pub fn file(home: &Path, client: Client) -> PathBuf {
    match client {
        Client::ClaudeCode => home.join(".claude.json"),
        Client::Cursor => home.join(".cursor/mcp.json"),
        Client::Vscode => home.join(".copilot/mcp-config.json"),
        Client::Codex => home.join(".codex/config.toml"),
        Client::ClaudeDesktop if cfg!(target_os = "macos") => home.join("Library/Application Support/Claude/claude_desktop_config.json"),
        Client::ClaudeDesktop if cfg!(windows) => std::env::var_os("APPDATA").map_or_else(|| home.join("AppData/Roaming"), PathBuf::from).join("Claude/claude_desktop_config.json"),
        Client::ClaudeDesktop | Client::Json => home.join(".config/Claude/claude_desktop_config.json"),
    }
}

/// Claude Code's permission rule that asks a person before every run of search mode's
/// `roll_run_destructive` (docs/mcp.md, "Search mode"). Its permissions go by tool name, not
/// `destructiveHint`, and an `ask` rule wins over an `allow` one, so "always allow" for roll's other
/// run tools never covers a delete or a deploy.
pub const CLAUDE_ASK: &str = "mcp__roll__roll_run_destructive";

/// Claude Code's user settings, where its permission rules are.
pub fn claude_settings(home: &Path) -> PathBuf {
    home.join(".claude/settings.json")
}

/// [`CLAUDE_ASK`] merged into Claude Code's settings (`dry`: only said), what's printed about it.
/// Every other key and rule stays; a file roll can't read as settings is left as it is.
fn claude_asks(home: &Path, dry: bool) -> String {
    let path = claude_settings(home);
    let by_hand = |why: String| format!("; {why}: add \"{CLAUDE_ASK}\" to its permissions.ask yourself, so Claude Code asks before roll deletes or deploys");
    let mut doc: Value = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => json!({}),
        Ok(text) => match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return by_hand(format!("{} isn't JSON ({e})", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return by_hand(format!("{}: {e}", path.display())),
    };
    let Some(ask) = doc.as_object_mut().and_then(|d| d.entry("permissions").or_insert_with(|| json!({})).as_object_mut()).and_then(|p| p.entry("ask").or_insert_with(|| json!([])).as_array_mut()) else {
        return by_hand(format!("{}'s permissions.ask isn't a list", path.display()));
    };
    if ask.iter().any(|r| r == CLAUDE_ASK) {
        return String::new();
    }
    ask.push(json!(CLAUDE_ASK));
    if !dry {
        let text = serde_json::to_string_pretty(&doc).map_err(anyhow::Error::from).map(|t| format!("{t}\n"));
        if let Err(e) = text.and_then(|t| write(&path, &t)) {
            return by_hand(format!("{}: {e}", path.display()));
        }
    }
    format!("; it asks you before roll_run_destructive ({CLAUDE_ASK} in {}'s permissions.ask)", path.display())
}

/// A client's own name, for what's printed.
pub fn label(client: Client) -> &'static str {
    match client {
        Client::ClaudeCode => "Claude Code",
        Client::Cursor => "Cursor",
        Client::Vscode => "VS Code",
        Client::Codex => "Codex",
        Client::ClaudeDesktop => "Claude Desktop",
        Client::Json => "json",
    }
}

/// roll's entry in a `{"mcpServers": {…}}` file of `client`'s.
fn entry(client: Client, url: &str) -> Value {
    if client == Client::Vscode { json!({ "type": "http", "url": url }) } else { json!({ "url": url }) }
}

/// Merge `roll` into a `{"mcpServers": {…}}` file, taking out the servers in `drop` (ones roll's
/// gateway now fronts), written whole only after it's read and changed.
fn json_file(path: &Path, url: &str, client: Client, drop: &[String], dry: bool) -> anyhow::Result<Outcome> {
    let name = label(client);
    let mut doc: Value = match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => json!({}),
        Ok(text) => serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{} isn't JSON ({e}): left as it is", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    let Some(top) = doc.as_object_mut() else { anyhow::bail!("{} isn't a JSON object: left as it is", path.display()) };
    let servers = top.entry("mcpServers").or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else { anyhow::bail!("{}'s mcpServers isn't an object: left as it is", path.display()) };
    let dropped = drop.iter().filter(|n| servers.remove(n.as_str()).is_some()).count();
    let had_roll = servers.contains_key("roll");
    if had_roll && dropped == 0 {
        return Ok(Outcome::Already(format!("{name} ({} has a server named roll)", path.display())));
    }
    if !had_roll {
        servers.insert("roll".into(), entry(client, url));
    }
    if !dry {
        write(path, &format!("{}\n", serde_json::to_string_pretty(&doc)?))?;
    }
    Ok(Outcome::Added(format!("{name} ({}; it asks you to sign in)", path.display())))
}

/// Append `[mcp_servers.roll]` to Codex's config, unless it has one, taking out the servers in
/// `drop` (each one's sections; the rest of the file stays as written).
fn codex(path: &Path, url: &str, drop: &[String], dry: bool) -> anyhow::Result<Outcome> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let parsed: toml::Table = text.parse().map_err(|e| anyhow::anyhow!("{} isn't TOML ({e}): left as it is", path.display()))?;
    let text = if drop.is_empty() { text } else { without_sections(&text, "mcp_servers", drop).ok_or_else(|| anyhow::anyhow!("{} names those servers in a way roll can't take out by its sections: left as it is", path.display()))? };
    let had_roll = parsed.get("mcp_servers").and_then(|m| m.get("roll")).is_some();
    if had_roll && drop.is_empty() {
        return Ok(Outcome::Already(format!("Codex ({} has [mcp_servers.roll])", path.display())));
    }
    let next = if had_roll {
        text
    } else {
        let gap = if text.is_empty() || text.ends_with("\n\n") { "" } else if text.ends_with('\n') { "\n" } else { "\n\n" };
        format!("{text}{gap}[mcp_servers.roll]\nurl = {}\n", toml::Value::String(url.to_string()))
    };
    if !dry {
        write(path, &next)?;
    }
    Ok(Outcome::Added(format!("Codex ({}; then: codex mcp login roll)", path.display())))
}

/// `text` without the `[<top>.<name>]` sections (and their sub-tables) of each of `names`, or None
/// when the result still names one (an inline table, a dotted key): then nothing changes.
pub fn without_sections(text: &str, top: &str, names: &[String]) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    // Comments and blank lines at the end of a dropped section: the next section's, if it stays.
    let mut pending = String::new();
    for l in text.split_inclusive('\n') {
        let t = l.trim();
        if skipping && (t.is_empty() || t.starts_with('#')) {
            pending.push_str(l);
            continue;
        }
        if t.starts_with('[') {
            // A header's path, read by parsing it alone (quoted names, spaces, `[[…]]`).
            let header: Option<toml::Table> = format!("{t}\n").parse().ok();
            let mut at = header.as_ref();
            let mut path = Vec::new();
            while let Some(table) = at.filter(|t| t.len() == 1) {
                let (k, v) = table.iter().next()?;
                path.push(k.clone());
                at = v.as_table().or_else(|| v.as_array().and_then(|a| a.first()).and_then(toml::Value::as_table));
            }
            skipping = path.len() >= 2 && path[0] == top && names.contains(&path[1]);
        }
        if skipping {
            pending.clear();
        } else {
            out.push_str(&std::mem::take(&mut pending));
            out.push_str(l);
        }
    }
    out.push_str(&pending);
    let left: toml::Table = out.parse().ok()?;
    let servers = left.get(top);
    (!names.iter().any(|n| servers.and_then(|m| m.get(n)).is_some())).then_some(out)
}

/// Take the servers named in `drop` out of `client`'s file and put roll's entry for `url` in, as
/// `install` does, keeping a copy of the file as it was beside it first. Claude Code is told
/// through `claude mcp remove`; Claude Desktop's file holds no remote server, so it's left as it is.
pub fn replace(here: &Here<'_>, client: Client, url: &str, drop: &[String]) -> anyhow::Result<(Outcome, Option<PathBuf>)> {
    let path = file(&here.home, client);
    if client == Client::ClaudeDesktop {
        return Ok((Outcome::Skipped(format!("Claude Desktop reaches a remote server as a connector: add {url} in Settings → Connectors → Add custom connector, then take {} out of {} yourself", drop.join(", "), path.display())), None));
    }
    if client == Client::ClaudeCode && !(here.on_path)("claude") {
        return Ok((Outcome::Skipped("Claude Code: no claude on PATH".into()), None));
    }
    let saved = backup(&path)?;
    let outcome = match client {
        Client::ClaudeCode => {
            for name in drop {
                if !(here.claude)(&["mcp", "remove", "--scope", "user", name]) {
                    anyhow::bail!("claude mcp remove --scope user {name} failed (a copy of {} is at {})", path.display(), saved.display());
                }
            }
            install(here, client, url, false)?
        }
        Client::Codex => codex(&path, url, drop, false)?,
        _ => json_file(&path, url, client, drop, false)?,
    };
    Ok((outcome, Some(saved)))
}

/// A copy of `path` beside it (`<file>.roll-backup`, then `.roll-backup-2`, …), never over another.
fn backup(path: &Path) -> anyhow::Result<PathBuf> {
    let text = std::fs::read(path)?;
    for n in 1.. {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        let to = PathBuf::from(format!("{}.roll-backup{suffix}", path.display()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(mut f) => {
                use std::io::Write as _;
                // The copy holds what the file did (a credential too): only its owner reads it.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                f.write_all(&text)?;
                return Ok(to);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}

/// Write a whole file through a temporary one beside it, so a failure never leaves half of it.
pub fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("roll-tmp");
    std::fs::write(&tmp, text)?;
    // The file keeps who may read it (a client's config can hold other servers' credentials).
    if let Ok(was) = std::fs::metadata(path) {
        std::fs::set_permissions(&tmp, was.permissions())?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// An Agent Plugins 1.0 bundle (agent-plugins.org, the format Stripe, Vercel, Sentry and Datadog
/// ship): `plugin.json`; `mcp.json` naming roll's server at `url` over streamable HTTP (the spec
/// defines no auth: the client signs in with OAuth, so nothing secret is written); and
/// `skills/<name>/SKILL.md` for each skill. A skill's name comes from the server, so one that isn't
/// an Agent Skills name (lowercase letters, digits, single hyphens, at most 64) is refused before it
/// becomes a folder. How many skills were written.
pub fn write_plugin(dir: &Path, url: &str, version: &str, skills: &[(String, String)]) -> anyhow::Result<usize> {
    let good = |n: &str| n.len() <= 64 && !n.is_empty() && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !n.starts_with('-') && !n.ends_with('-') && !n.contains("--");
    if let Some((bad, _)) = skills.iter().find(|(n, _)| !good(n)) {
        anyhow::bail!("the server named a skill {bad:?}, which isn't an Agent Skills name: nothing written");
    }
    let manifest = json!({
        "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
        "name": "roll",
        "version": version,
        "description": "roll's MCP server (every product's tools, through roll's permissions) and its skills: workflows for deploying, debugging and securing what runs on roll.",
        "homepage": "https://roll.sh",
        "keywords": ["roll", "mcp", "postgres", "deploy", "previews", "secrets", "search"],
    });
    let mcp = json!({
        "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
        "mcpServers": { "roll": { "type": "streamable-http", "url": url } },
    });
    write(&dir.join("plugin.json"), &format!("{}\n", serde_json::to_string_pretty(&manifest)?))?;
    write(&dir.join("mcp.json"), &format!("{}\n", serde_json::to_string_pretty(&mcp)?))?;
    for (name, text) in skills {
        write(&dir.join("skills").join(name).join("SKILL.md"), text)?;
    }
    Ok(skills.len())
}

/// Whether `program` is on PATH.
pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plugin bundle: the manifest and the MCP entry as the spec has them (no token anywhere),
    /// each skill in its folder; a skill name that could leave the folder is refused, nothing written.
    #[test]
    fn a_plugin_bundle_follows_agent_plugins_1_0() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://api.roll.sh/v1/mcp";
        let skills = vec![("using-roll".to_string(), "---\nname: using-roll\n---\n".to_string()), ("ship-a-service".to_string(), "---\nname: ship-a-service\n---\n".to_string())];
        assert_eq!(write_plugin(dir.path(), url, "1.2.3", &skills).unwrap(), 2);
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("plugin.json")).unwrap()).unwrap();
        assert_eq!((manifest["$schema"].as_str(), manifest["name"].as_str()), (Some("https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"), Some("roll")));
        let mcp: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("mcp.json")).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["roll"], json!({ "type": "streamable-http", "url": url }));
        assert!(std::fs::read_to_string(dir.path().join("skills/ship-a-service/SKILL.md")).unwrap().contains("ship-a-service"));
        let other = tempfile::tempdir().unwrap();
        assert!(write_plugin(other.path(), url, "1", &[("../escape".into(), "x".into())]).is_err());
        assert!(!other.path().join("plugin.json").exists(), "nothing written");
    }

    /// Each client found gets roll once, by its own mechanism; what's in its file stays; a second
    /// run changes nothing; a dry run writes nothing.
    #[test]
    fn install_adds_roll_once_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::write(home.join(".cursor/mcp.json"), r#"{"mcpServers": {"other": {"url": "https://x.example/mcp"}}, "keep": 1}"#).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(home.join(".codex/config.toml"), "model = \"o5\"\n").unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(claude_settings(&home), r#"{"permissions": {"allow": ["mcp__roll__roll_run"], "ask": ["Bash(rm:*)"]}, "theme": "dark"}"#).unwrap();
        let ran = std::cell::RefCell::new(Vec::new());
        let claude = |args: &[&str]| {
            ran.borrow_mut().push(args.join(" "));
            args[1] == "add"
        };
        let here = Here { home: home.clone(), on_path: &|p| p == "claude", claude: &claude };
        assert_eq!(found(&here), [Client::ClaudeCode, Client::Cursor, Client::Codex]);
        let url = "https://api.roll.sh/v1/mcp?tools=search";

        // Dry: nothing written, nothing run but the check.
        assert!(matches!(install(&here, Client::Cursor, url, true).unwrap(), Outcome::Added(_)));
        assert!(!std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap().contains("api.roll.sh"));

        for c in found(&here) {
            assert!(matches!(install(&here, c, url, false).unwrap(), Outcome::Added(_)), "{c:?}");
        }
        let cursor: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap()).unwrap();
        assert_eq!((&cursor["mcpServers"]["roll"]["url"], &cursor["mcpServers"]["other"]["url"], &cursor["keep"]), (&json!(url), &json!("https://x.example/mcp"), &json!(1)));
        let codex: toml::Table = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap().parse().unwrap();
        assert_eq!((codex["model"].as_str(), codex["mcp_servers"]["roll"]["url"].as_str()), (Some("o5"), Some(url)));
        assert!(ran.borrow().iter().any(|r| r == &format!("mcp add --transport http --scope user roll {url}")), "{:?}", ran.borrow());
        // Claude Code asks before a destructive run, its person's own rules kept; once, however often.
        install(&here, Client::ClaudeCode, url, false).unwrap();
        let settings: Value = serde_json::from_str(&std::fs::read_to_string(claude_settings(&home)).unwrap()).unwrap();
        assert_eq!(settings, json!({ "permissions": { "allow": ["mcp__roll__roll_run"], "ask": ["Bash(rm:*)", CLAUDE_ASK] }, "theme": "dark" }));

        // Again: everything's there; the files are as they were.
        let before = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(matches!(install(&here, Client::Codex, url, false).unwrap(), Outcome::Already(_)));
        assert!(matches!(install(&here, Client::Cursor, url, false).unwrap(), Outcome::Already(_)));
        assert_eq!(std::fs::read_to_string(home.join(".codex/config.toml")).unwrap(), before);
        // A file that isn't JSON is left alone, with an error that says so.
        std::fs::write(home.join(".cursor/mcp.json"), "{ not json").unwrap();
        assert!(install(&here, Client::Cursor, url, false).is_err());
        assert_eq!(std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(), "{ not json");
    }
}

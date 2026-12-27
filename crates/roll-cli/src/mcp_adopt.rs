//! `roll mcp adopt` and `roll mcp policy export` (docs/mcp.md, "Adopting other servers"): an
//! agent's other MCP servers, read from the files `roll mcp install` writes, registered as roll's
//! gateway upstreams; then the managed settings that hold each client to roll's server alone.
//!
//! What a client's file says is the user's own, but a value in a server's `env` or `headers` is
//! a credential: it's only ever printed masked ([`mask`]), and it reaches roll only when the
//! person confirms that one credential (asked, or `--move-credential <server>`), in the request's
//! body, never on a command line.

use crate::access::Client;
use crate::mcp_install::{self, Here, Outcome};
use crate::{Api, s};
use anyhow::bail;
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

/// One server in a client's file. No `Debug`: its headers and environment hold credentials.
#[derive(Clone)]
pub struct Entry {
    pub client: Client,
    pub file: PathBuf,
    pub name: String,
    pub server: Server,
}

#[derive(Clone)]
pub enum Server {
    /// A URL, with the headers sent to it (a value may be a `${…}` the client resolves).
    Remote { url: String, sse: bool, headers: Vec<(String, String)>, from_env: Vec<String> },
    Stdio { command: String, args: Vec<String>, env: Vec<(String, String)> },
    /// Neither a URL nor a command.
    Other,
}

/// A credential found in a server's entry: where it is, and its value (no `Debug`: shown only
/// through [`Credential::shown`], masked).
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    /// The environment variable a stdio server reads it from.
    pub env: Option<String>,
    /// The header a remote server gets it in, and the word before it (`Bearer`; "" for none).
    pub header: Option<(String, String)>,
    pub value: String,
}

impl Credential {
    fn shown(&self) -> String {
        match (&self.env, &self.header) {
            (Some(e), _) => format!("{e}={}", mask(&self.value)),
            (_, Some((h, w))) if !w.is_empty() => format!("{h}: {w} {}", mask(&self.value)),
            (_, Some((h, _))) => format!("{h}: {}", mask(&self.value)),
            _ => mask(&self.value),
        }
    }
}

/// What roll would register a server as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Each person's own sign-in: its URL has OAuth metadata, or it's a server roll knows.
    Oauth { url: String },
    /// One credential of the operator's (or none).
    Shared { url: String },
    /// A stdio server roll runs on roll apps: `npm:<name>@<version>` or `pypi:<name>==<version>`.
    Package { package: String, args: Vec<String> },
    /// Not adoptable, and why.
    No(String),
}

#[derive(Clone)]
pub struct Proposal {
    pub entry: Entry,
    /// The upstream's name.
    pub upstream: String,
    pub kind: Kind,
    pub credential: Option<Credential>,
    /// Said beside it (a header that isn't moved, why it's shared).
    pub note: Option<String>,
}

/// `value` as it may be shown: a short prefix it names itself by (`ghp_`), then its last four.
pub fn mask(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 12 {
        return "…".to_string();
    }
    let prefix: String = match chars.iter().take(8).position(|c| *c == '_' || *c == '-') {
        Some(i) if i > 0 => chars[..=i].iter().collect(),
        _ => String::new(),
    };
    let last: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{last}")
}

/// Whether a value is the client's to fill in (`${VAR}`, `${input:token}`, `${env:X}`), not a value.
fn reference(v: &str) -> bool {
    v.contains("${") || v.starts_with('$')
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).into_iter().flatten().map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_string)).collect()
}

fn pairs(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect()
}

/// One server as a JSON file (`mcpServers`, Claude Code, Cursor, VS Code, Claude Desktop) or
/// Codex's TOML (as JSON) says it.
fn server(v: &Value) -> Server {
    let url = v.get("url").or_else(|| v.get("serverUrl")).and_then(Value::as_str);
    if let Some(url) = url {
        let mut headers = pairs(v.get("headers"));
        headers.extend(pairs(v.get("http_headers")));
        let mut from_env: Vec<String> = pairs(v.get("env_http_headers")).into_iter().map(|(h, _)| h).collect();
        if let Some(b) = v.get("bearer_token_env_var").and_then(Value::as_str) {
            from_env.push(format!("Authorization (from ${b})"));
        }
        if v.get("headersHelper").is_some() {
            from_env.push("headers from its headersHelper".into());
        }
        return Server::Remote { url: url.to_string(), sse: v["type"] == "sse" || v["transport"] == "sse", headers, from_env };
    }
    match v.get("command").and_then(Value::as_str) {
        Some(c) => Server::Stdio { command: c.to_string(), args: strings(v.get("args")), env: pairs(v.get("env")) },
        None => Server::Other,
    }
}

/// Every server in `client`'s file but roll's own: none when it has no file.
pub fn read(home: &Path, client: Client) -> anyhow::Result<Vec<Entry>> {
    let file = mcp_install::file(home, client);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let servers: Value = if client == Client::Codex {
        let t: toml::Table = text.parse().map_err(|e| anyhow::anyhow!("{} isn't TOML ({e})", file.display()))?;
        serde_json::to_value(t.get("mcp_servers").cloned().unwrap_or(toml::Value::Table(Default::default())))?
    } else if text.trim().is_empty() {
        json!({})
    } else {
        let doc: Value = serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{} isn't JSON ({e})", file.display()))?;
        doc.get("mcpServers").cloned().unwrap_or(json!({}))
    };
    let Some(servers) = servers.as_object() else { bail!("{}'s servers aren't a table of servers", file.display()) };
    Ok(servers.iter().filter(|(n, _)| n.as_str() != "roll").map(|(n, v)| Entry { client, file: file.clone(), name: n.clone(), server: server(v) }).collect())
}

/// An upstream name (1 to 32 lowercase letters, digits and `-`) from a server's name.
fn upstream_name(name: &str) -> Option<String> {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(32).collect();
    let out = out.trim_end_matches('-').to_string();
    (!out.is_empty()).then_some(out)
}

/// An exact version: digits and dots, with a pre-release or build after `-` or `+`; no range.
fn exact_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) && v.chars().all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
}

/// The program a command runs, by its own name (`/usr/bin/npx`, `npx.cmd` → `npx`).
fn program(command: &str) -> String {
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command).to_ascii_lowercase();
    base.strip_suffix(".cmd").or_else(|| base.strip_suffix(".exe")).unwrap_or(&base).to_string()
}

/// What a stdio command runs, if it's a package at an exact version: `npx [-y] <pkg>@<version> …`
/// or `uvx <pkg>==<version> …` (Windows' `cmd /c` in front is taken off). Else why not.
pub fn package(command: &str, args: &[String]) -> Result<(String, Vec<String>), String> {
    let (command, args) = match (program(command).as_str(), args.first().map(|a| a.to_ascii_lowercase())) {
        ("cmd", Some(c)) if c == "/c" && args.len() > 1 => (args[1].as_str(), &args[2..]),
        _ => (command, args),
    };
    match program(command).as_str() {
        "npx" => {
            let mut rest = args.iter().skip_while(|a| matches!(a.as_str(), "-y" | "--yes"));
            let Some(spec) = rest.next() else { return Err("npx names no package".into()) };
            if spec.starts_with('-') {
                return Err(format!("npx {spec}: roll runs a package's own command, with no npx options but -y"));
            }
            // `@scope/name@1.2.3` or `name@1.2.3`: the version after the last `@` past the first character.
            let at = spec[1..].rfind('@').map(|i| i + 1);
            match at.map(|i| (&spec[..i], &spec[i + 1..])) {
                Some((name, v)) if exact_version(v) => Ok((format!("npm:{name}@{v}"), rest.cloned().collect())),
                Some((_, v)) => Err(format!("npx {spec}: {v:?} isn't an exact version, so what runs could change under it")),
                None => Err(format!("npx {spec}: no version, so what runs could change under it")),
            }
        }
        "uvx" => {
            let mut rest = args.iter();
            let Some(spec) = rest.next() else { return Err("uvx names no package".into()) };
            if spec.starts_with('-') {
                return Err(format!("uvx {spec}: roll runs a package's own command, with no uvx options"));
            }
            match spec.split_once("==") {
                Some((name, v)) if exact_version(v) && !name.is_empty() => Ok((format!("pypi:{name}=={v}"), rest.cloned().collect())),
                Some((_, v)) => Err(format!("uvx {spec}: {v:?} isn't an exact version, so what runs could change under it")),
                None => Err(format!("uvx {spec}: no version (==), so what runs could change under it")),
            }
        }
        p => Err(format!("{p} isn't a package roll can run (npx or uvx at an exact version): build an image and register it with --stdio --image")),
    }
}

/// A header's value split into the word before a credential and the credential (`Bearer x`).
fn header_credential(name: &str, value: &str) -> Credential {
    let (scheme, value) = match value.split_once(' ') {
        Some((w, v)) if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphabetic()) => (w.to_string(), v.trim().to_string()),
        _ => (String::new(), value.to_string()),
    };
    Credential { env: None, header: Some((name.to_string(), scheme)), value }
}

/// Whether `url` names an OAuth-protected resource (RFC 9728): its metadata at the well-known
/// address for its path or its origin, or a 401 that points at it, as MCP's authorization says.
async fn has_oauth(http: &reqwest::Client, url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let origin = u.origin().ascii_serialization();
    let path = u.path().trim_end_matches('/');
    for at in [format!("{origin}/.well-known/oauth-protected-resource{path}"), format!("{origin}/.well-known/oauth-protected-resource")] {
        if let Ok(r) = http.get(&at).send().await
            && r.status().is_success()
            && let Ok(v) = r.json::<Value>().await
            && v["authorization_servers"].as_array().is_some_and(|a| !a.is_empty())
        {
            return true;
        }
    }
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    match http.post(url).header("accept", "application/json, text/event-stream").json(&ping).send().await {
        Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => r.headers().get_all("www-authenticate").iter().any(|h| h.to_str().is_ok_and(|h| h.contains("resource_metadata"))),
        _ => false,
    }
}

/// What to register `e` as (a remote server's URL is read for OAuth metadata), or why it can't be.
pub async fn propose(http: &reqwest::Client, e: Entry, project: Option<&str>) -> Proposal {
    let no = |e: Entry, why: String| Proposal { upstream: upstream_name(&e.name).unwrap_or_default(), entry: e, kind: Kind::No(why), credential: None, note: None };
    let Some(upstream) = upstream_name(&e.name) else { return no(e, "its name has no letters or digits to name an upstream by".into()) };
    match e.server.clone() {
        Server::Other => no(e, "it has neither a url nor a command".into()),
        Server::Remote { sse: true, .. } => no(e, "it speaks the old SSE transport; roll's gateway speaks Streamable HTTP".into()),
        Server::Remote { from_env, .. } if !from_env.is_empty() => no(e, format!("its credential comes from the client's environment ({}): register it by hand with --credential-stdin", from_env.join(", "))),
        Server::Remote { url, headers, .. } => {
            if !url.starts_with("https://") && !url.starts_with("http://") {
                return no(e, format!("{url} isn't a web address"));
            }
            if let Some((h, _)) = headers.iter().find(|(_, v)| reference(v)) {
                return no(e, format!("its {h} header is filled in by the client: register it by hand with --credential-stdin"));
            }
            if headers.len() > 1 {
                return no(e, format!("it sends {} headers; an upstream holds one credential", headers.len()));
            }
            let known = crate::mcp_catalogue::KNOWN.iter().any(|k| k.url.trim_end_matches('/') == url.trim_end_matches('/'));
            if known || has_oauth(http, &url).await {
                let note = headers.first().map(|(h, _)| format!("it takes each person's own sign-in, so its {h} header isn't moved"));
                return Proposal { entry: e, upstream, kind: Kind::Oauth { url }, credential: None, note };
            }
            let credential = headers.first().map(|(h, v)| header_credential(h, v));
            Proposal { entry: e, upstream, kind: Kind::Shared { url }, credential, note: None }
        }
        Server::Stdio { command, args, env } => {
            let (package, args) = match package(&command, &args) {
                Ok(p) => p,
                Err(why) => return no(e, why),
            };
            if let Some((k, _)) = env.iter().find(|(_, v)| reference(v)) {
                return no(e, format!("its {k} is filled in by the client: register it by hand with --env {k} --credential-stdin"));
            }
            if env.len() > 1 {
                return no(e, format!("it reads {} environment variables; a stdio upstream holds one credential", env.len()));
            }
            if project.is_none() {
                return no(e, "a stdio server runs on roll apps in a project: pass --project".into());
            }
            let credential = env.first().map(|(k, v)| Credential { env: Some(k.clone()), header: None, value: v.clone() });
            Proposal { entry: e, upstream, kind: Kind::Package { package, args }, credential, note: None }
        }
    }
}

/// The request that registers `p`, with its credential only when `with_credential`.
pub fn body(p: &Proposal, project: Option<&str>, with_credential: bool) -> Value {
    let credential = p.credential.as_ref().filter(|_| with_credential);
    let mut b = json!({ "name": p.upstream });
    if let Some(project) = project {
        b["project"] = json!(project);
    }
    match &p.kind {
        Kind::Oauth { url } => {
            b["url"] = json!(url);
            b["auth"] = json!("oauth");
        }
        Kind::Shared { url } => {
            b["url"] = json!(url);
            if let Some(c) = credential {
                let (header, scheme) = c.header.clone().unwrap_or_default();
                b["credential"] = json!({ "value": c.value, "header": header, "scheme": scheme });
            }
        }
        Kind::Package { package, args } => {
            let mut stdio = json!({ "package": package, "args": args, "hosts": [] });
            if let Some(c) = credential {
                stdio["env"] = json!(c.env);
                b["credential"] = json!({ "value": c.value });
            }
            b["stdio"] = stdio;
        }
        Kind::No(_) => {}
    }
    b
}

fn describe(p: &Proposal) -> String {
    let what = match &p.kind {
        Kind::Oauth { url } => format!("oauth upstream {} at {}", p.upstream, url),
        Kind::Shared { url } => format!("shared upstream {} at {}", p.upstream, url),
        Kind::Package { package, args } => {
            let args = if args.is_empty() { String::new() } else { format!(" {}", args.join(" ")) };
            format!("stdio upstream {} on roll apps: {package}{args}", p.upstream)
        }
        Kind::No(why) => format!("not adoptable: {why}"),
    };
    let cred = p.credential.as_ref().map(|c| format!("; its credential {}", c.shown())).unwrap_or_default();
    let note = p.note.as_ref().map(|n| format!("; {n}")).unwrap_or_default();
    crate::mcp_upstream::seen(&format!("{what}{cred}{note}"))
}

pub(crate) fn ask(question: &str) -> anyhow::Result<bool> {
    use std::io::{BufRead, Write};
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    Ok(matches!(typed.trim(), "y" | "Y" | "yes"))
}

pub struct Adopt {
    pub clients: Vec<Client>,
    pub dry_run: bool,
    pub yes: bool,
    pub project: Option<String>,
    /// The servers (by their name in the file) whose credential may move to roll.
    pub move_credentials: Vec<String>,
}

/// `roll mcp adopt`. `url` is roll's server for a client (search mode where it has a tool limit).
pub async fn adopt(api: &Api, json_out: bool, a: Adopt, url: impl Fn(Client) -> String) -> anyhow::Result<()> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("no home directory (HOME)"))?;
    let claude = |args: &[&str]| std::process::Command::new("claude").args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
    let here = Here { home: home.clone(), on_path: &mcp_install::on_path, claude: &claude };
    if a.clients.contains(&Client::Json) {
        bail!("json is a config to print (roll mcp config json), not a client with servers to adopt");
    }
    let clients = if a.clients.is_empty() { vec![Client::ClaudeCode, Client::Cursor, Client::Vscode, Client::Codex, Client::ClaudeDesktop] } else { a.clients.clone() };
    let terminal = std::io::stdin().is_terminal();
    // Without a terminal nobody can confirm: a dry run unless --yes.
    let dry = a.dry_run || (!a.yes && !terminal);
    let http = crate::http().timeout(std::time::Duration::from_secs(5)).build()?;
    let project = a.project.as_deref();

    let mut proposals = Vec::new();
    for client in clients {
        match read(&home, client) {
            Ok(entries) => {
                for e in entries {
                    proposals.push(propose(&http, e, project).await);
                }
            }
            Err(e) => eprintln!("{}: {e}: left as it is", mcp_install::label(client)),
        }
    }
    if let Some(n) = a.move_credentials.iter().find(|n| !proposals.iter().any(|p| &p.entry.name == *n && p.credential.is_some())) {
        bail!("--move-credential {}: no adoptable server of that name holds a credential", crate::mcp_upstream::seen(n));
    }
    if json_out && dry {
        let list: Vec<Value> = proposals
            .iter()
            .map(|p| {
                let (kind, detail) = match &p.kind {
                    Kind::Oauth { url } => ("oauth", json!({ "url": url })),
                    Kind::Shared { url } => ("shared", json!({ "url": url })),
                    Kind::Package { package, args } => ("stdio", json!({ "package": package, "args": args })),
                    Kind::No(why) => ("none", json!({ "reason": why })),
                };
                json!({ "client": mcp_install::label(p.entry.client), "file": p.entry.file, "server": p.entry.name, "upstream": p.upstream, "kind": kind, "detail": detail, "credential": p.credential.as_ref().map(Credential::shown), "note": p.note })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if proposals.is_empty() {
        println!("no MCP servers but roll's in these clients' files: nothing to adopt");
        return Ok(());
    }
    for p in &proposals {
        println!("{} {} ({}): {}", mcp_install::label(p.entry.client), crate::mcp_upstream::seen(&p.entry.name), p.entry.file.display(), describe(p));
    }
    if dry {
        let why = if a.dry_run { "" } else { " (no terminal to confirm on: pass --yes)" };
        println!("\ndry run{why}: nothing registered, no file changed");
        return Ok(());
    }

    // Registered, by client: the names in its file that roll's gateway now fronts.
    let mut adopted: Vec<(Client, Vec<String>)> = Vec::new();
    let mut add = |client: Client, name: &str| match adopted.iter_mut().find(|(c, _)| *c == client) {
        Some((_, names)) => names.push(name.to_string()),
        None => adopted.push((client, vec![name.to_string()])),
    };
    // Registered in this run: the same server in a second client's file is the same upstream.
    let mut done: Vec<(String, Kind, Option<Credential>)> = Vec::new();
    for p in proposals.iter().filter(|p| !matches!(p.kind, Kind::No(_))) {
        let shown = format!("{} {}", mcp_install::label(p.entry.client), crate::mcp_upstream::seen(&p.entry.name));
        if let Some((_, kind, cred)) = done.iter().find(|(u, _, _)| *u == p.upstream) {
            if *kind == p.kind && *cred == p.credential {
                println!("{shown} is {} registered above", crate::mcp_upstream::seen(&p.upstream));
                add(p.entry.client, &p.entry.name);
            } else {
                eprintln!("{shown} wasn't registered: another server registered above is already called {}", crate::mcp_upstream::seen(&p.upstream));
            }
            continue;
        }
        if !a.yes && !ask(&format!("Register {shown} as {}?", describe(p)))? {
            continue;
        }
        if let Some(c) = &p.credential {
            // A credential moves only when this one was confirmed: never with --yes alone.
            let named = a.move_credentials.contains(&p.entry.name);
            let confirmed = named || (terminal && ask(&format!("Send its credential {} to roll, to be kept sealed as {}'s?", c.shown(), p.upstream))?);
            if !confirmed {
                println!("skipped {shown}: its credential ({}) stays in {} until you confirm it (--move-credential {})", c.shown(), p.entry.file.display(), crate::mcp_upstream::seen(&p.entry.name));
                continue;
            }
        }
        match api.refusal(reqwest::Method::POST, "/v1/mcp/upstreams", Some(body(p, project, true))).await? {
            Ok(up) => {
                println!("registered {shown} as {} ({}): it's unreviewed, so none of its tools is offered until `roll mcp upstream review {}`", crate::mcp_upstream::seen(&s(&up["name"])), crate::mcp_upstream::seen(&s(&up["id"])), crate::mcp_upstream::seen(&s(&up["name"])));
                if matches!(p.kind, Kind::Package { .. }) {
                    println!("  it reaches no host until you list the ones it needs (its stdio `hosts`)");
                }
                add(p.entry.client, &p.entry.name);
                done.push((p.upstream.clone(), p.kind.clone(), p.credential.clone()));
            }
            Err(e) => eprintln!("{shown} wasn't registered: {e}"),
        }
    }

    for (client, names) in adopted {
        let path = mcp_install::file(&home, client);
        let url = url(client);
        if !a.yes && !ask(&format!("Replace {} in {} with roll's server ({url})? A copy of the file is kept beside it.", names.join(", "), path.display()))? {
            continue;
        }
        match mcp_install::replace(&here, client, &url, &names) {
            Ok((o, saved)) => {
                let kept = saved.map(|s| format!(" (as it was: {}; it still holds what you moved, so delete it once you've checked)", s.display())).unwrap_or_default();
                match o {
                    Outcome::Skipped(_) => println!("{o}"),
                    _ => println!("{} now reaches {} through roll{kept}", mcp_install::label(client), names.join(", ")),
                }
            }
            Err(e) => eprintln!("{}: {e}", mcp_install::label(client)),
        }
    }
    Ok(())
}

/// A client whose managed settings `roll mcp policy export` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum PolicyClient {
    ClaudeCode,
    Copilot,
    Vscode,
}

/// The managed settings that allow roll's server at `server` (`https://…/v1/mcp`) alone, for
/// `client`, in its documented format: the file's text, and what to tell the admin about it.
pub fn policy(client: PolicyClient, server: &str) -> anyhow::Result<(String, Vec<String>)> {
    // Its query (`?tools=search`) and anything under it are roll's too.
    let pattern = format!("{server}*");
    let allowed = json!([{ "serverUrl": pattern }]);
    let (doc, notes) = match client {
        // https://code.claude.com/docs/en/managed-mcp
        PolicyClient::ClaudeCode => {
            // Search mode's destructive runs ask a person, whatever a user's own rules allow.
            let mut doc = json!({ "allowManagedMcpServersOnly": true, "allowedMcpServers": allowed, "permissions": { "ask": [mcp_install::CLAUDE_ASK] } });
            let mut notes = vec![
                "Claude Code: deploy it as managed-settings.json (macOS /Library/Application Support/ClaudeCode/, Linux and WSL /etc/claude-code/, Windows C:\\Program Files\\ClaudeCode\\), or put its keys in server-managed settings".to_string(),
                "it allows only roll's URL and no stdio command; built-in and in-process servers (the IDE's, Claude in Chrome) still load, as Claude Code's docs list".to_string(),
                format!("its permissions.ask ({}) makes Claude Code ask before every run of roll's destructive tools, whatever a user allows", mcp_install::CLAUDE_ASK),
            ];
            // `managedMcpServers` takes https only: a plain-http roll is allowed, not provided.
            if server.starts_with("https://") {
                // In search mode, as every other connect path (docs/mcp.md, "Toolsets"); the
                // allowlist's pattern above still matches it.
                doc["managedMcpServers"] = json!({ "roll": { "type": "http", "url": format!("{server}?tools=search") } });
                notes.push("it also provides roll's server to every user (managedMcpServers; Claude Code 2.1.259 or later), who signs in with OAuth".into());
            } else {
                notes.push(format!("{server} isn't https, so it isn't provided to users (managedMcpServers takes https only): they add it with `roll mcp install`"));
            }
            (doc, notes)
        }
        // https://docs.github.com/en/enterprise-cloud@latest/copilot/how-tos/administer-copilot/manage-mcp-usage/configure-enterprise-allowlist
        PolicyClient::Copilot => (
            json!({ "allowedMcpServers": allowed }),
            vec![
                "GitHub Copilot: commit it as copilot/managed-settings.json in your enterprise's .github-private repository (or deliver it by device management); merge the key into the file if you have one".to_string(),
                "it binds Copilot Business and Enterprise seats only, in the clients GitHub's enforcement reference lists; Copilot connectors are blocked too, since they aren't roll's URL".to_string(),
            ],
        ),
        // https://code.visualstudio.com/docs/enterprise/policies; ChatAllowedMcpServers is an
        // array setting, so a policy carries it as JSON in a string.
        PolicyClient::Vscode => (
            json!({ "ChatAllowedMcpServers": allowed.to_string(), "ChatAllowManagedMcpServersOnly": true }),
            vec![
                "VS Code: on Linux this is /etc/vscode/policy.json (root-owned, 644); on macOS put the same keys in a configuration profile, on Windows under Software\\Policies\\Microsoft\\VSCode, each list as this JSON string".to_string(),
                "it holds servers VS Code starts (1.130 or later; read at startup), not ones an agent host manages, as VS Code's docs say".to_string(),
            ],
        ),
    };
    Ok((format!("{}\n", serde_json::to_string_pretty(&doc)?), notes))
}

/// Paths an admin deploys to, which roll never writes.
fn system_path(p: &Path) -> bool {
    let p = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    ["/etc/", "/library/", "/usr/", "/opt/", "c:/program files", "c:/programdata", "c:/windows"].iter().any(|s| p.starts_with(s))
}

/// `roll mcp policy export`: the file on stdout, or in `out` (a new file, never a system path).
pub fn export(client: PolicyClient, server: &str, out: Option<PathBuf>) -> anyhow::Result<()> {
    let (text, notes) = policy(client, server)?;
    match out {
        None => print!("{text}"),
        Some(path) => {
            let abs = std::path::absolute(&path)?;
            if system_path(&abs) {
                bail!("{} is a system path: roll writes no system file. Write it elsewhere and deploy it with your device management", path.display());
            }
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| anyhow::anyhow!("{}: {e} (roll writes a new file, never over one)", path.display()))?;
            f.write_all(text.as_bytes())?;
            eprintln!("wrote {}", path.display());
        }
    }
    for n in notes {
        eprintln!("note: {n}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_is_shown_masked() {
        assert_eq!(mask("ghp_0123456789abcdefABCD"), "ghp_…ABCD");
        assert_eq!(mask("sk-live-0123456789wxyz"), "sk-…wxyz");
        assert_eq!(mask("0123456789abcdef"), "…cdef");
        assert_eq!(mask("short"), "…");
    }

    #[test]
    fn only_a_package_at_an_exact_version_runs() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(package("npx", &a(&["-y", "@modelcontextprotocol/server-github@2025.4.8", "--x"])), Ok(("npm:@modelcontextprotocol/server-github@2025.4.8".into(), a(&["--x"]))));
        assert_eq!(package("C:\\Windows\\cmd.exe", &a(&["/c", "npx", "pkg@1.2.3"])), Ok(("npm:pkg@1.2.3".into(), vec![])));
        assert_eq!(package("uvx", &a(&["mcp-server-git==0.6.2", "--repo", "."])), Ok(("pypi:mcp-server-git==0.6.2".into(), a(&["--repo", "."]))));
        for bad in [&["-y", "pkg@latest"][..], &["pkg@^1.2.0"], &["@scope/pkg"], &["-p", "pkg@1.0.0", "bin"]] {
            assert!(package("npx", &a(bad)).is_err(), "{bad:?}");
        }
        assert!(package("uvx", &a(&["mcp-server-git"])).is_err());
        assert!(package("node", &a(&["server.js"])).unwrap_err().contains("node"));
    }

    #[test]
    fn names_become_upstream_names() {
        assert_eq!(upstream_name("My GitHub (work)").as_deref(), Some("my-github-work"));
        assert_eq!(upstream_name("___"), None);
        assert_eq!(upstream_name(&"a".repeat(40)).map(|n| n.len()), Some(32));
    }

    #[test]
    fn system_paths_are_refused() {
        assert!(system_path(Path::new("/etc/vscode/policy.json")));
        assert!(system_path(Path::new("C:\\Program Files\\ClaudeCode\\managed-settings.json")));
        assert!(!system_path(Path::new("/home/x/policy.json")));
    }
}

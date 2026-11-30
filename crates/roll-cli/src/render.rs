//! `roll apps import --from render --service NAME_OR_ID` (or `--project NAME --environment
//! NAME`): running Render services read through Render's API (v1) from this machine, so the
//! Render API key never reaches rolld (docs/apps/moving-from.md, "Render"). What it reads becomes
//! roll.toml in `apps_build::imports::render_services_to_toml`, which is given the variables'
//! names only: their values leave here just once, into the file `--vars-out` names.
//!
//! Neither the key nor a variable's value goes in an error, a note or a log: an answer's body is
//! never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use anyhow::{Context, bail, ensure};
use reqwest::StatusCode;
use serde_json::Value;
use std::collections::BTreeSet;

/// Render's API. The host is fixed: the key goes nowhere else.
const API: &str = "https://api.render.com/v1";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real key off this machine.
const API_ENV: &str = "ROLL_RENDER_API";

/// A page of a list: the most Render answers at once.
const PAGE: &str = "100";
const PAGE_ITEMS: usize = 100;

/// The most of one list that's read, in items and in pages. A workspace with more services than
/// this isn't imported whole.
const LIST_MAX: usize = 2000;
const PAGES_MAX: usize = 100;

/// Which services to read.
pub enum Select {
    /// One, by its name or its id (`srv-…`, `crn-…`).
    Service(String),
    /// Every service of a project's environment, each by its name or id.
    Environment { project: String, environment: String },
}

/// One imported service.
pub struct Imported {
    /// Its name in roll.toml.
    pub name: String,
    /// Its variables for the `.env` file: its own and its env groups', by name.
    pub vars: Vec<(String, String)>,
    /// The variables' names kept out of it: a Render database's connection and Render's own.
    pub left_out: Vec<String>,
}

/// What was read from Render, as roll.toml and what to do by hand.
pub struct Live {
    pub toml: String,
    pub notes: Vec<String>,
    pub services: Vec<Imported>,
}

/// Text from Render's answers as an error or a note prints it: no control characters, at most 200.
fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// An id as Render writes them (`srv-d0abc…`), which is all that goes in a path.
fn id_of(v: &Value) -> Option<&str> {
    v.as_str().filter(|id| (5..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// Whether `given` is an id with one of `prefixes` (`srv-`), not a name: a name with a prefix
/// like that has more than letters and digits after it.
fn is_id(given: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| given.strip_prefix(p).is_some_and(|rest| (16..=32).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())))
}

/// Whether `value` names the Render instance `id`: its internal host (`dpg-…-a`), its external
/// one, or the user of its URL. The id as a word of its own, so one id that starts another isn't it.
fn mentions(value: &str, id: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    id.len() >= 8 && value.match_indices(id).any(|(at, _)| !word(value[..at].chars().next_back()) && !word(value[at + id.len()..].chars().next()))
}

/// What of a Render instance of `kind` (`postgres`, `redis`) a value that names it is, by its
/// shape: its connection URL, its host alone, or something else. Only this leaves here with the
/// variable's name, never the value.
fn part_of(value: &str, kind: &str) -> apps_build::imports::RenderPart {
    use apps_build::imports::RenderPart;
    let v = value.trim();
    let schemes: &[&str] = if kind == "postgres" { &["postgres://", "postgresql://"] } else { &["redis://", "rediss://"] };
    if schemes.iter().any(|s| v.starts_with(s)) && !v.contains(|c: char| c.is_whitespace() || c == ',') {
        RenderPart::Url
    } else if !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') {
        RenderPart::Host
    } else {
        RenderPart::Other
    }
}

/// A service's type as a person says it.
fn kind_of(service: &Value) -> &'static str {
    match service["type"].as_str().unwrap_or("") {
        "web_service" => "web service",
        "private_service" => "private service",
        "background_worker" => "background worker",
        "cron_job" => "cron job",
        "static_site" => "static site",
        _ => "service",
    }
}

struct Render {
    api: Client,
    /// The lists that may have more than was read: a note each.
    cut: std::sync::Mutex<Vec<String>>,
}

impl Render {
    fn new() -> anyhow::Result<Render> {
        let Some(key) = env_token("RENDER_API_KEY") else {
            bail!("no Render API key: set RENDER_API_KEY to one (Render's dashboard makes it: Account Settings → API Keys)");
        };
        Ok(Render { api: Client::new("Render", API, API_ENV, &checked_token("Render", "RENDER_API_KEY", key)?)?, cut: Default::default() })
    }

    /// `GET <path>`: its JSON. `what` is what's read (`api's variables`), for the error.
    async fn get(&self, path: &str, query: &[(&str, &str)], what: &str) -> anyhow::Result<Value> {
        match self.get_if_there(path, query, what).await {
            Ok(v) => Ok(v),
            Err((e, _)) => Err(e),
        }
    }

    /// [`Render::get`], its error with whether Render said there's none (a 404): the one refusal
    /// a caller may take for "nothing there".
    async fn get_if_there(&self, path: &str, query: &[(&str, &str)], what: &str) -> Result<Value, (anyhow::Error, bool)> {
        let missing = std::sync::atomic::AtomicBool::new(false);
        let refusal = |status: StatusCode| {
            missing.store(status == StatusCode::NOT_FOUND, std::sync::atomic::Ordering::Relaxed);
            Some(match status.as_u16() {
                401 => "Render didn't take the API key (401). Check RENDER_API_KEY: Account Settings → API Keys in Render's dashboard lists the keys and makes a new one".into(),
                403 => "the API key may not read it (403). Check that the key's account is a member of the workspace that owns it, with a role that reads it".into(),
                404 => "Render has none that this API key sees (404). Check the id, and the workspace the key's account is in".into(),
                _ => return None,
            })
        };
        match self.api.get(path, query, &[], &format!("Render: {what}"), refusal).await {
            Ok((v, _)) => Ok(v),
            Err(e) => Err((e, missing.load(std::sync::atomic::Ordering::Relaxed))),
        }
    }

    /// Every item of the list at `path`, following Render's cursors: a page is a list of
    /// `{<key>: item, cursor}`, and the next one starts after its last cursor. An empty page, or
    /// one without a cursor to go on from, ends it; a full page without one may not be the last,
    /// which a note says.
    async fn list(&self, path: &str, query: &[(&str, &str)], key: &str, what: &str) -> anyhow::Result<Vec<Value>> {
        self.pages(path, query, key, what, false).await
    }

    /// [`Render::list`] of a list Render may not have at all (one it has retired): none when it
    /// answers 404. Any other refusal is an error, as ever: "couldn't read" is never "there are none".
    async fn list_if_there(&self, path: &str, query: &[(&str, &str)], key: &str, what: &str) -> anyhow::Result<Vec<Value>> {
        self.pages(path, query, key, what, true).await
    }

    async fn pages(&self, path: &str, query: &[(&str, &str)], key: &str, what: &str, missing_is_none: bool) -> anyhow::Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..PAGES_MAX {
            let mut q = query.to_vec();
            q.push(("limit", PAGE));
            if let Some(c) = &cursor {
                q.push(("cursor", c));
            }
            let page = match self.get_if_there(path, &q, what).await {
                Ok(Value::Array(page)) => page,
                Ok(_) => bail!("Render: {what}: the answer isn't a list"),
                // Only the list itself can be missing: a later page that is, is a failure.
                Err((_, true)) if missing_is_none && cursor.is_none() => return Ok(out),
                Err((e, _)) => return Err(e),
            };
            // Where the next page starts: a cursor that doesn't move would never end.
            let next = page.last().and_then(|i| i["cursor"].as_str()).filter(|c| !c.is_empty() && c.len() <= 512 && cursor.as_deref() != Some(*c)).map(str::to_string);
            // A page as long as was asked for, with nowhere to go on from (a list answered bare,
            // or the same cursor again): whether more follow can't be told, so it's said.
            if next.is_none() && page.len() >= PAGE_ITEMS {
                self.cut.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{what}: Render answered {} of them with no cursor to read on from, so there may be more that weren't read: check them against Render's dashboard", page.len()));
            }
            for item in page {
                // The item is under its key; some lists answer it bare.
                out.push(match item {
                    Value::Object(mut o) if o.get(key).is_some_and(Value::is_object) => o.remove(key).unwrap_or_default(),
                    bare => bare,
                });
            }
            ensure!(out.len() <= LIST_MAX, "Render: {what}: more than {LIST_MAX} of them: name one service with --service");
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
        bail!("Render: {what}: more than {PAGES_MAX} pages of them: name one service with --service")
    }

    /// The services `select` names, and the Render environment's id when it names one.
    async fn selected(&self, select: &Select) -> anyhow::Result<(Vec<Value>, Option<String>)> {
        match select {
            Select::Service(given) if is_id(given, &["srv-", "crn-"]) => Ok((vec![self.get(&format!("/services/{given}"), &[], &format!("service {given}")).await?], None)),
            Select::Service(name) => {
                ensure!(!name.trim().is_empty() && name.len() <= 200, "--service is the Render service's name, as the dashboard shows it, or its id (srv-…)");
                // Render matches the name loosely or exactly, as it likes: only the same name counts.
                let found: Vec<Value> = self.list("/services", &[("name", name.as_str()), ("includePreviews", "false")], "service", "the services").await?.into_iter().filter(|s| s["name"] == name.as_str()).collect();
                match found.len() {
                    0 => bail!("Render has no service named {name} that this API key sees: --service takes the name as the dashboard shows it, or the id (srv-…). Check the workspace the key's account is in"),
                    1 => Ok((found, None)),
                    n => {
                        let list: Vec<String> = found
                            .iter()
                            .map(|s| {
                                let place = match (s["serviceDetails"]["url"].as_str(), s["environmentId"].as_str()) {
                                    (Some(url), _) => format!(", {}", plain(url)),
                                    (None, Some(env)) => format!(", in the environment {}", plain(env)),
                                    (None, None) => String::new(),
                                };
                                format!("  {}  a {}{place}", plain(s["id"].as_str().unwrap_or("?")), kind_of(s))
                            })
                            .collect();
                        bail!("{n} Render services are named {name}: say which by its id, `--service <id>`\n{}", list.join("\n"))
                    }
                }
            }
            Select::Environment { project, environment } => {
                let by_id = is_id(project, &["prj-"]);
                let query = if by_id { Vec::new() } else { vec![("name", project.as_str())] };
                let found: Vec<Value> = self.list("/projects", &query, "project", "the projects").await?.into_iter().filter(|p| p[if by_id { "id" } else { "name" }] == project.as_str()).collect();
                let pid = match found.as_slice() {
                    [] => bail!("Render has no project named {project} that this API key sees: --project takes the name as the dashboard shows it, or the id (prj-…). Check the workspace the key's account is in"),
                    [one] => id_of(&one["id"]).context("Render: the project has no id")?.to_string(),
                    many => {
                        let list: Vec<String> = many.iter().map(|p| format!("  {}  in the workspace {}", plain(p["id"].as_str().unwrap_or("?")), plain(p["owner"]["name"].as_str().unwrap_or("?")))).collect();
                        bail!("{} Render projects are named {project}: say which by its id, `--project <id>`\n{}", many.len(), list.join("\n"))
                    }
                };
                let all = self.list("/environments", &[("projectId", pid.as_str())], "environment", &format!("{project}'s environments")).await?;
                let by_id = is_id(environment, &["evm-"]);
                let found: Vec<&Value> = all.iter().filter(|e| e[if by_id { "id" } else { "name" }] == environment.as_str()).collect();
                let eid = match found.as_slice() {
                    [] => {
                        let names: Vec<String> = all.iter().filter_map(|e| e["name"].as_str()).map(plain).collect();
                        bail!("the Render project {project} has no environment named {environment}: it has {}", if names.is_empty() { "none".into() } else { names.join(", ") })
                    }
                    [one] => id_of(&one["id"]).context("Render: the environment has no id")?.to_string(),
                    many => {
                        let list: Vec<String> = many.iter().map(|e| format!("  {}", plain(e["id"].as_str().unwrap_or("?")))).collect();
                        bail!("{} environments of the Render project {project} are named {environment}: say which by its id, `--environment <id>`\n{}", many.len(), list.join("\n"))
                    }
                };
                let services = self.list("/services", &[("environmentId", eid.as_str()), ("includePreviews", "false")], "service", &format!("{environment}'s services")).await?;
                ensure!(!services.is_empty(), "the environment {environment} of the Render project {project} has no services");
                Ok((services, Some(eid)))
            }
        }
    }
}

/// A database of the services' workspace: its Render id, its name, `postgres` or `redis`, and
/// whether it's in the environment that was asked for.
struct Database {
    id: String,
    name: String,
    kind: &'static str,
    in_environment: bool,
}

/// An env group that some service read here is linked to.
struct Group {
    name: String,
    /// The services it's linked to, by their Render ids.
    of: Vec<String>,
    /// Its variables (none: Render left them out for this key).
    vars: Option<Vec<(String, Value)>>,
    files: Vec<String>,
}

/// A variable as it was read: its name, its value, and the database (an index) it connects to
/// with what of it the value is.
type ReadVar = (String, String, Option<(usize, apps_build::imports::RenderPart)>);

/// A service as it was read: what [`apps_build::imports::RenderService`] borrows.
struct Read {
    domains: Vec<Value>,
    vars: Vec<ReadVar>,
    groups: Vec<String>,
    files: Vec<String>,
}

/// `{key, value}` items as names and values.
fn pairs(items: &[Value]) -> Vec<(String, Value)> {
    items.iter().filter_map(|i| Some((i["key"].as_str()?.to_string(), i["value"].clone()))).collect()
}

/// Read the services `select` names from Render as roll.toml, with each one's variables (its
/// own, then its env groups') for `--vars-out`. The values are read either way: which database a
/// service uses is only in them.
pub async fn read(select: &Select) -> anyhow::Result<Live> {
    let r = Render::new()?;
    // The services first: a wrong key or name is said once, by the plainest call.
    let (services, environment) = r.selected(select).await?;
    let ids: Vec<&str> = services.iter().map(|s| id_of(&s["id"]).context("Render: a service has no id")).collect::<anyhow::Result<_>>()?;
    let owners: BTreeSet<&str> = services.iter().filter_map(|s| s["ownerId"].as_str()).collect();
    let mut notes = Vec::new();
    // The workspace's databases (their names only: no connection is asked for) and env groups.
    let mut databases = Vec::new();
    let mut groups = Vec::new();
    for owner in owners {
        let by_owner = [("ownerId", owner)];
        let postgres = r.list("/postgres", &[("ownerId", owner), ("includeReplicas", "false")], "postgres", "the Postgres instances").await?;
        let key_value = r.list("/key-value", &by_owner, "keyValue", "the Key Value instances").await?;
        // Redis instances from before Key Value, where Render still lists them apart (a 404
        // where it doesn't). Any other refusal fails the import: read as "none", a service's
        // Redis would be missing from roll.toml without a word.
        let redis = r.list_if_there("/redis", &by_owner, "redis", "the Redis instances").await?;
        for (list, kind) in [(postgres, "postgres"), (key_value, "redis"), (redis, "redis")] {
            for d in list {
                let Some(id) = id_of(&d["id"]).filter(|id| !databases.iter().any(|x: &Database| x.id == *id)) else { continue };
                databases.push(Database { id: id.to_string(), name: d["name"].as_str().unwrap_or(id).to_string(), kind, in_environment: environment.is_some() && d["environmentId"].as_str() == environment.as_deref() });
            }
        }
        for g in r.list("/env-groups", &by_owner, "envGroup", "the env groups").await? {
            let of: Vec<String> = g["serviceLinks"].as_array().into_iter().flatten().filter_map(|l| l["id"].as_str()).filter(|id| ids.contains(id)).map(str::to_string).collect();
            let Some(id) = id_of(&g["id"]).filter(|_| !of.is_empty()) else { continue };
            let name = plain(g["name"].as_str().unwrap_or(id));
            let full = r.get(&format!("/env-groups/{id}"), &[], &format!("env group {name}")).await?;
            let vars = full["envVars"].as_array().map(|v| pairs(v));
            if vars.is_none() {
                notes.push(format!("{name}: Render didn't answer the env group's variables to this API key: they aren't among the variables"));
            }
            let files = full["secretFiles"].as_array().into_iter().flatten().filter_map(|f| f["name"].as_str()).map(str::to_string).collect();
            groups.push(Group { name, of, vars, files });
        }
    }
    let mut read = Vec::new();
    for (s, id) in services.iter().zip(&ids) {
        let name = plain(s["name"].as_str().unwrap_or(id));
        let own = pairs(&r.list(&format!("/services/{id}/env-vars"), &[], "envVar", &format!("{name}'s variables")).await?);
        // Only what answers on a name of its own has custom domains.
        let domains = match s["type"].as_str() {
            Some("web_service" | "static_site") => r.list(&format!("/services/{id}/custom-domains"), &[], "customDomain", &format!("{name}'s custom domains")).await?,
            _ => Vec::new(),
        };
        // Their names only: a file's content is never kept.
        let mut files: Vec<String> = r.list(&format!("/services/{id}/secret-files"), &[], "secretFile", &format!("{name}'s secret files")).await?.iter().filter_map(|f| f["name"].as_str()).map(str::to_string).collect();
        let linked: Vec<&Group> = groups.iter().filter(|g| g.of.iter().any(|of| of == id)).collect();
        // The service's own value wins over an env group's, and an earlier group's over a later's.
        let mut vars: Vec<ReadVar> = Vec::new();
        for (from, list) in std::iter::once((None, &own)).chain(linked.iter().filter_map(|g| Some((Some(g.name.as_str()), g.vars.as_ref()?)))) {
            for (k, v) in list {
                match v {
                    _ if vars.iter().any(|(have, ..)| have == k) => {
                        if let Some(g) = from.filter(|_| roll_fetch::valid_name(k)) {
                            notes.push(format!("{name}: {k} is set more than once: the env group {g}'s isn't the one kept (the service's own wins, then the first group's)"));
                        }
                    }
                    Value::String(v) => vars.push((k.clone(), v.clone(), databases.iter().position(|d| mentions(v, &d.id)).map(|i| (i, part_of(v, databases[i].kind))))),
                    // Unset on Render: nothing to write.
                    Value::Null => {}
                    _ if roll_fetch::valid_name(k) => notes.push(format!("{name}: {k}: its value isn't text, so it isn't in the variables")),
                    _ => {}
                }
            }
        }
        for g in &linked {
            files.extend(g.files.iter().cloned());
        }
        read.push(Read { domains, vars, groups: linked.iter().map(|g| g.name.clone()).collect(), files });
    }
    // As roll.toml: names only from here on.
    let known: Vec<apps_build::imports::RenderDatabase<'_>> = databases.iter().map(|d| apps_build::imports::RenderDatabase { id: &d.id, name: &d.name, kind: d.kind, in_environment: d.in_environment }).collect();
    let names: Vec<(Vec<apps_build::imports::RenderVar<'_>>, Vec<&str>, Vec<&str>)> = read
        .iter()
        .map(|s| {
            let vars = s.vars.iter().map(|(k, _, db)| apps_build::imports::RenderVar { name: k, database: db.map(|(i, _)| databases[i].id.as_str()), part: db.map_or(apps_build::imports::RenderPart::Other, |(_, part)| part) }).collect();
            (vars, s.groups.iter().map(String::as_str).collect(), s.files.iter().map(String::as_str).collect())
        })
        .collect();
    let given: Vec<apps_build::imports::RenderService<'_>> =
        services.iter().zip(&read).zip(&names).map(|((service, s), (vars, groups, files))| apps_build::imports::RenderService { service, domains: &s.domains, vars, groups, secret_files: files }).collect();
    let made = apps_build::imports::render_services_to_toml(&apps_build::imports::RenderLive { services: &given, databases: &known })?;
    let mut all = made.notes;
    all.extend(notes);
    all.extend(std::mem::take(&mut *r.cut.lock().unwrap_or_else(|e| e.into_inner())));
    let services = made
        .services
        .into_iter()
        .zip(read)
        .map(|(m, s)| {
            let mut vars: Vec<(String, String)> = s.vars.into_iter().filter(|(k, ..)| !m.left_out.contains(k)).map(|(k, v, _)| (k, v)).collect();
            vars.sort();
            Imported { name: m.name, vars, left_out: m.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect() }
        })
        .collect();
    Ok(Live { toml: made.toml, notes: all, services })
}

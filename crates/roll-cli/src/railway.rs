//! `roll apps import --from railway --project NAME_OR_ID [--environment NAME]`: a running
//! Railway project's environment read through Railway's public GraphQL API from this machine, so
//! the Railway token never reaches rolld (docs/apps/moving-from.md, "Railway"). What it reads
//! becomes roll.toml in `apps_build::imports::railway_project_to_toml`, which is given the
//! variables' names and the names their references read: their values leave here just once,
//! into the files `--vars-out` names.
//!
//! Neither the token nor a variable's value goes in an error, a note or a log: an answer's body,
//! its errors' messages included, is never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use crate::render::{Imported, Live};
use anyhow::{Context, bail, ensure};
use reqwest::StatusCode;
use reqwest::header::HeaderName;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Railway's public API. The host is fixed: the token goes nowhere else.
const API: &str = "https://backboard.railway.com";
const GRAPHQL: &str = "/graphql/v2";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real token off this machine.
const API_ENV: &str = "ROLL_RAILWAY_API";

/// A page of a connection, and the most of one that's read, in items and in pages.
const PAGE: usize = 100;
const LIST_MAX: usize = 2000;
const PAGES_MAX: usize = 100;

/// The most workspaces whose projects are listed to find one by its name.
const WORKSPACES_MAX: usize = 50;

/// A shared variable may reference another: this many rounds of them are filled in.
const SHARED_ROUNDS: usize = 3;
/// The most bytes a variable's value grows to as its shared variables are filled in: references
/// that repeat (two of 2,000 each) would otherwise multiply past the CLI's memory.
const FILLED_MAX: usize = 64 << 10;

const Q_TOKEN: &str = "query { projectToken { projectId environmentId } }";
const Q_WORKSPACES: &str = "query { me { workspaces { id name } } }";
const Q_PROJECTS: &str = "query($first: Int!, $after: String) { projects(first: $first, after: $after) { edges { node { id name } } pageInfo { hasNextPage endCursor } } }";
const Q_WORKSPACE_PROJECTS: &str = "query($workspace: String!, $first: Int!, $after: String) { projects(workspaceId: $workspace, first: $first, after: $after) { edges { node { id name } } pageInfo { hasNextPage endCursor } } }";
const Q_PROJECT: &str = "query($id: String!) { project(id: $id) { id name } }";
const Q_ENVIRONMENTS: &str = "query($id: String!, $first: Int!, $after: String) { project(id: $id) { environments(first: $first, after: $after) { edges { node { id name } } pageInfo { hasNextPage endCursor } } } }";
const Q_SERVICES: &str = "query($id: String!, $first: Int!, $after: String) { environment(id: $id) { serviceInstances(first: $first, after: $after) { edges { node { serviceId serviceName startCommand buildCommand builder rootDirectory dockerfilePath railwayConfigFile numReplicas cronSchedule healthcheckPath healthcheckTimeout restartPolicyType restartPolicyMaxRetries sleepApplication drainingSeconds region preDeployCommand watchPatterns source { image repo } domains { serviceDomains { domain targetPort } customDomains { domain targetPort } } } } pageInfo { hasNextPage endCursor } } } }";
const Q_VOLUMES: &str = "query($id: String!, $first: Int!, $after: String) { environment(id: $id) { volumeInstances(first: $first, after: $after) { edges { node { serviceId mountPath sizeMB } } pageInfo { hasNextPage endCursor } } } }";
/// `unrendered`: a reference (`${{ Postgres.DATABASE_URL }}`) is answered as it's written.
const Q_SHARED: &str = "query($project: String!, $environment: String!) { variables(projectId: $project, environmentId: $environment, unrendered: true) }";
const Q_VARIABLES: &str = "query($project: String!, $environment: String!, $service: String!) { variables(projectId: $project, environmentId: $environment, serviceId: $service, unrendered: true) }";

/// What to read: a project, by its name or its id, and one of its environments.
pub struct Select {
    pub project: String,
    /// None: `production`, or a project token's own.
    pub environment: Option<String>,
}

/// The two kinds of token Railway's API takes, each in its own header.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// An account's or a workspace's (`RAILWAY_API_TOKEN`): `Authorization: Bearer`.
    Account,
    /// One project environment's (`RAILWAY_TOKEN`): `Project-Access-Token`.
    Project,
}

impl Kind {
    fn var(self) -> &'static str {
        match self {
            Kind::Account => "RAILWAY_API_TOKEN",
            Kind::Project => "RAILWAY_TOKEN",
        }
    }

    /// Where the token is made, and what it reads.
    fn check(self) -> &'static str {
        match self {
            Kind::Account => "Check RAILWAY_API_TOKEN: Account Settings → Tokens in Railway's dashboard makes one, and a workspace's token reads that workspace's projects only",
            Kind::Project => "Check RAILWAY_TOKEN: the project's Settings → Tokens makes one, and it reads that project's one environment only",
        }
    }
}

/// Text from Railway's answers as an error or a note prints it: no control characters, at most 200.
fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// An id as Railway writes them (a UUID).
fn id_of(v: &Value) -> Option<&str> {
    v.as_str().filter(|id| (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// Whether `given` is an id, not a name: a UUID.
fn is_id(given: &str) -> bool {
    given.len() == 36 && given.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// One `${{ … }}` of a value: the namespace before its last `.` (a service's name, `shared`),
/// the variable, and where the whole of it is.
struct Reference<'a> {
    namespace: Option<&'a str>,
    var: &'a str,
    span: std::ops::Range<usize>,
}

/// The references in `value`, in order.
fn references(value: &str) -> Vec<Reference<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(open) = value[at..].find("${{").map(|i| at + i) {
        let Some(close) = value[open + 3..].find("}}").map(|i| open + 3 + i) else { break };
        let inner = value[open + 3..close].trim();
        let (namespace, var) = match inner.rsplit_once('.') {
            Some((ns, var)) => (Some(ns.trim()), var.trim()),
            None => (None, inner),
        };
        out.push(Reference { namespace, var, span: open..close + 2 });
        at = close + 2;
    }
    out
}

/// `value` with each of its references replaced by what `to` gives for it (none: left as written).
fn replaced(value: &str, mut to: impl FnMut(&Reference<'_>) -> Option<String>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    for r in references(value) {
        if let Some(with) = to(&r) {
            out.push_str(&value[last..r.span.start]);
            out.push_str(&with);
            last = r.span.end;
        }
    }
    out.push_str(&value[last..]);
    out
}

/// Whether `value` names `host` as a word of its own, so one name that ends another isn't it.
fn mentions(value: &str, host: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-');
    value.match_indices(host).any(|(at, _)| !word(value[..at].chars().next_back()) && !word(value[at + host.len()..].chars().next()))
}

/// A service's name on Railway's private network: `<name>.railway.internal`, its name in lower
/// case with anything else a `-`.
fn private_host(service: &str) -> String {
    let name: String = service.trim().to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    format!("{name}.railway.internal")
}

struct Railway {
    api: Client,
    kind: Kind,
}

impl Railway {
    /// The token from the environment: a project's (`RAILWAY_TOKEN`) before an account's or a
    /// workspace's (`RAILWAY_API_TOKEN`), as Railway's own CLI takes them.
    fn new() -> anyhow::Result<Railway> {
        let (kind, token) = match (env_token(Kind::Project.var()), env_token(Kind::Account.var())) {
            (Some(t), _) => (Kind::Project, t),
            (None, Some(t)) => (Kind::Account, t),
            (None, None) => bail!(
                "no Railway token: set RAILWAY_API_TOKEN to an account's or a workspace's token (Railway's dashboard makes one: Account Settings → Tokens), or RAILWAY_TOKEN to a project token (the project's Settings → Tokens)"
            ),
        };
        let token = checked_token("Railway", kind.var(), token)?;
        let api = match kind {
            Kind::Account => Client::new("Railway", API, API_ENV, &token)?,
            Kind::Project => Client::with_auth("Railway", API, API_ENV, HeaderName::from_static("project-access-token"), &token)?,
        };
        Ok(Railway { api, kind })
    }

    /// One GraphQL query: its `data`. `what` is what's read (`api's variables`), for the error.
    /// An error Railway answers is told by what kind it is, never by its message.
    async fn query(&self, query: &str, variables: Value, what: &str) -> anyhow::Result<Value> {
        let check = self.kind.check();
        let refusal = |status: StatusCode| {
            Some(match status.as_u16() {
                401 | 403 => format!("Railway didn't take the token ({status}). {check}"),
                400 => "Railway didn't take the query (400): its API may have changed since this roll was built, so update roll".into(),
                _ => return None,
            })
        };
        let what = format!("Railway: {what}");
        let (answer, _) = self.api.post(GRAPHQL, &json!({ "query": query, "variables": variables }), &what, refusal).await?;
        let Value::Object(mut answer) = answer else { bail!("{what}: the answer isn't a GraphQL one") };
        if let Some(errors) = answer.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) {
            let said = |words: &[&str]| errors.iter().filter_map(|e| e["message"].as_str()).any(|m| words.iter().any(|w| m.to_ascii_lowercase().contains(w)));
            let code = |c: &str| errors.iter().any(|e| e["extensions"]["code"] == c);
            if said(&["not authorized", "unauthorized", "unauthenticated", "invalid token"]) || code("UNAUTHENTICATED") || code("FORBIDDEN") {
                bail!("{what}: Railway didn't take the token, or the token may not read it (Not Authorized). {check}");
            }
            if said(&["not found"]) || code("NOT_FOUND") {
                bail!("{what}: Railway has none that this token sees (not found). {check}");
            }
            if said(&["rate limit"]) {
                bail!("{what}: Railway's rate limit is used up for this token: try again in a few minutes");
            }
            if code("GRAPHQL_VALIDATION_FAILED") || code("BAD_USER_INPUT") {
                bail!("{what}: Railway didn't take the query: its API may have changed since this roll was built, so update roll");
            }
            bail!("{what}: Railway answered {} error(s), which aren't shown (an answer may hold variables). {check}", errors.len());
        }
        match answer.remove("data") {
            Some(data @ Value::Object(_)) => Ok(data),
            _ => bail!("{what}: the answer has no data"),
        }
    }

    /// Every node of the connection at `path` in `query`'s data, following Relay's cursors:
    /// `query` takes `$first` and `$after`, and a page says whether there's a next and where it
    /// starts (`pageInfo`).
    async fn nodes(&self, query: &str, variables: Value, path: &[&str], what: &str) -> anyhow::Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..PAGES_MAX {
            let mut vars = variables.clone();
            vars["first"] = json!(PAGE);
            vars["after"] = json!(after);
            let mut data = self.query(query, vars, what).await?;
            let mut connection = Some(&mut data);
            for key in path {
                connection = connection.and_then(|c| c.get_mut(*key));
            }
            let Some(connection) = connection else { bail!("Railway: {what}: the answer isn't a list") };
            let Some(Value::Array(edges)) = connection.get_mut("edges").map(Value::take) else {
                bail!("Railway: {what}: the answer isn't a list");
            };
            out.extend(edges.into_iter().filter_map(|mut e| Some(e.get_mut("node")?.take()).filter(Value::is_object)));
            ensure!(out.len() <= LIST_MAX, "Railway: {what}: more than {LIST_MAX} of them");
            let info = &connection["pageInfo"];
            let next = info["endCursor"].as_str().filter(|c| info["hasNextPage"] == true && !c.is_empty() && c.len() <= 512).map(str::to_string);
            match next {
                // A cursor that doesn't move would never end.
                Some(c) if after.as_deref() != Some(c.as_str()) => after = Some(c),
                _ => return Ok(out),
            }
        }
        bail!("Railway: {what}: more than {PAGES_MAX} pages of them")
    }

    /// The project `given` names, by its id or its name: its id and its name. A project token
    /// reads its own project only, so `given` must be that one.
    async fn project(&self, given: &str, own: Option<&str>) -> anyhow::Result<(String, String)> {
        ensure!(!given.trim().is_empty() && given.len() <= 200, "--project is the Railway project's name, as the dashboard shows it, or its id");
        let named = |id: String| async move {
            let data = self.query(Q_PROJECT, json!({ "id": id }), "the project").await?;
            anyhow::Ok((id, plain(data["project"]["name"].as_str().unwrap_or(""))))
        };
        if let Some(own) = own {
            let (id, name) = named(own.to_string()).await?;
            ensure!(given == id || given == name, "RAILWAY_TOKEN is a token of the Railway project {name}, not of {}: name that project, or set RAILWAY_API_TOKEN to an account's token instead", plain(given));
            return Ok((id, name));
        }
        if is_id(given) {
            return named(given.to_string()).await;
        }
        // By its name: among the projects the token lists, and those of each workspace its
        // account is in (a workspace's token can't ask which those are, and lists its own).
        let listed = self.nodes(Q_PROJECTS, json!({}), &["projects"], "the projects").await;
        let mut found: Vec<(String, Option<String>)> = Vec::new();
        let mut keep = |projects: &[Value], workspace: Option<&str>| {
            for id in projects.iter().filter(|p| p["name"] == given).filter_map(|p| id_of(&p["id"])) {
                match found.iter_mut().find(|(have, _)| have == id) {
                    Some((_, in_workspace)) => *in_workspace = in_workspace.take().or(workspace.map(plain)),
                    None => found.push((id.to_string(), workspace.map(plain))),
                }
            }
        };
        let mut any = listed.is_ok();
        if let Ok(projects) = &listed {
            keep(projects, None);
        }
        if let Ok(me) = self.query(Q_WORKSPACES, json!({}), "the workspaces").await {
            for w in me["me"]["workspaces"].as_array().into_iter().flatten().take(WORKSPACES_MAX) {
                let Some(id) = id_of(&w["id"]) else { continue };
                if let Ok(projects) = self.nodes(Q_WORKSPACE_PROJECTS, json!({ "workspace": id }), &["projects"], "a workspace's projects").await {
                    any = true;
                    keep(&projects, w["name"].as_str());
                }
            }
        }
        if let (false, Err(e)) = (any, listed) {
            return Err(e);
        }
        match found.as_slice() {
            [] => bail!("Railway has no project named {} that this token sees: --project takes the name as the dashboard shows it, or the id (the project's Settings shows it). {}", plain(given), self.kind.check()),
            [(id, _)] => Ok((id.clone(), plain(given))),
            many => {
                let list: Vec<String> = many.iter().map(|(id, workspace)| format!("  {id}{}", workspace.as_ref().map(|w| format!("  in the workspace {w}")).unwrap_or_default())).collect();
                bail!("{} Railway projects are named {}: say which by its id, `--project <id>`\n{}", many.len(), plain(given), list.join("\n"))
            }
        }
    }

    /// The environment of `project` (its id and name) that `given` names, by its name or its id:
    /// its id and its name. With a project token it's the token's own (`own`), and `given` must
    /// be that one when it's said.
    async fn environment(&self, project: &(String, String), given: Option<&str>, own: Option<&str>) -> anyhow::Result<(String, String)> {
        let (pid, shown) = project;
        let all = self.nodes(Q_ENVIRONMENTS, json!({ "id": pid }), &["project", "environments"], &format!("{shown}'s environments")).await?;
        let names = || {
            let names: Vec<String> = all.iter().filter_map(|e| e["name"].as_str()).map(plain).collect();
            if names.is_empty() { "none".into() } else { names.join(", ") }
        };
        if let Some(own) = own {
            let name = all.iter().find(|e| e["id"] == own).and_then(|e| e["name"].as_str()).map(plain).unwrap_or_else(|| own.to_string());
            ensure!(given.is_none_or(|g| g == own || g == name), "RAILWAY_TOKEN is a token of the environment {name} of the Railway project {shown}: it can't read {} (leave --environment out, or set RAILWAY_API_TOKEN to an account's token instead)", plain(given.unwrap_or_default()));
            return Ok((own.to_string(), name));
        }
        let given = given.unwrap_or("production");
        let by = if is_id(given) { "id" } else { "name" };
        let found: Vec<&Value> = all.iter().filter(|e| e[by] == given).collect();
        match found.as_slice() {
            [] => bail!("the Railway project {shown} has no environment named {}: it has {}", plain(given), names()),
            [one] => Ok((id_of(&one["id"]).context("Railway: the environment has no id")?.to_string(), plain(one["name"].as_str().unwrap_or(given)))),
            many => {
                let list: Vec<String> = many.iter().map(|e| format!("  {}", plain(e["id"].as_str().unwrap_or("?")))).collect();
                bail!("{} environments of the Railway project {shown} are named {}: say which by its id, `--environment <id>`\n{}", many.len(), plain(given), list.join("\n"))
            }
        }
    }

    /// Variables as Railway answers them unrendered: an object of names and values.
    async fn variables(&self, query: &str, variables: Value, what: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let mut data = self.query(query, variables, what).await?;
        match data["variables"].take() {
            Value::Object(vars) => Ok(vars.into_iter().collect()),
            Value::Null => Ok(Vec::new()),
            _ => bail!("Railway: {what}: the answer isn't an object of variables"),
        }
    }
}

/// A service's name as Railway shows it, which references name it by.
fn service_name(instance: &Value) -> String {
    instance["serviceName"].as_str().unwrap_or("").to_string()
}

/// A variable as it was read: its value with the shared variables it references filled in, and
/// what the rest of its references read.
struct Var {
    name: String,
    value: String,
    /// Each reference's namespace and variable, as `apps_build` is given them: a namespace that's
    /// a service of the environment or `shared` (else `""`), a variable's name (else `""`).
    refs: Vec<(Option<String>, String)>,
    whole: bool,
    /// The database (an index) whose private host the value names as text.
    connects: Option<usize>,
}

/// Read the environment `select` names from Railway as roll.toml, with each service's variables
/// for `--vars-out`. The values are read either way: which database a service uses, and what
/// its variables reference, is only in them.
pub async fn read(select: &Select) -> anyhow::Result<Live> {
    let r = Railway::new()?;
    // A project token says which project and environment it's for.
    let own = match r.kind {
        Kind::Account => None,
        Kind::Project => {
            let data = r.query(Q_TOKEN, json!({}), "the project token").await?;
            let token = &data["projectToken"];
            Some((id_of(&token["projectId"]).context("Railway: the project token names no project")?.to_string(), id_of(&token["environmentId"]).context("Railway: the project token names no environment")?.to_string()))
        }
    };
    let project = r.project(&select.project, own.as_ref().map(|(p, _)| p.as_str())).await?;
    let (eid, environment) = r.environment(&project, select.environment.as_deref(), own.as_ref().map(|(_, e)| e.as_str())).await?;
    let (pid, shown) = &project;
    let instances = r.nodes(Q_SERVICES, json!({ "id": eid }), &["environment", "serviceInstances"], &format!("{environment}'s services")).await?;
    ensure!(!instances.is_empty(), "the environment {environment} of the Railway project {shown} has no services");
    let volumes = r.nodes(Q_VOLUMES, json!({ "id": eid }), &["environment", "volumeInstances"], &format!("{environment}'s volumes")).await?;
    // A database is a service of a database's image: its variables are never asked for.
    let (databases, services): (Vec<&Value>, Vec<&Value>) = instances.iter().partition(|i| i["source"]["image"].as_str().and_then(apps_build::imports::railway_database).is_some());
    let db_names: Vec<String> = databases.iter().map(|d| service_name(d)).collect();
    let db_hosts: Vec<String> = db_names.iter().map(|n| private_host(n)).collect();
    let service_names: Vec<String> = services.iter().map(|s| service_name(s)).collect();
    let mut notes = Vec::new();
    let text = |vars: Vec<(String, Value)>, of: &str, notes: &mut Vec<String>| -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (k, v) in vars {
            match v {
                Value::String(v) => out.push((k, v)),
                // Unset on Railway: nothing to write.
                Value::Null => {}
                _ if roll_fetch::valid_name(&k) => notes.push(format!("{of}: {k}: its value isn't text, so it isn't in the variables")),
                _ => {}
            }
        }
        out
    };
    let shared: BTreeMap<String, String> = text(r.variables(Q_SHARED, json!({ "project": pid, "environment": eid }), "the shared variables").await?, "the shared variables", &mut notes).into_iter().collect();
    let mut read: Vec<(Vec<Var>, Vec<String>)> = Vec::new();
    for s in &services {
        let id = id_of(&s["serviceId"]).context("Railway: a service has no id")?;
        let name = plain(&service_name(s));
        let own = text(r.variables(Q_VARIABLES, json!({ "project": pid, "environment": eid, "service": id }), &format!("{name}'s variables")).await?, &name, &mut notes);
        let mut used: Vec<String> = Vec::new();
        let vars = own
            .into_iter()
            .filter_map(|(var, mut value)| {
                // A shared variable is the project's: its value is this service's where it's
                // referenced, up to FILLED_MAX bytes (counted as it's filled, never made first).
                let mut seen = Vec::new();
                for _ in 0..SHARED_ROUNDS {
                    let mut size = value.len();
                    let filled = replaced(&value, |f| {
                        let with = shared.get(f.var).filter(|_| f.namespace == Some("shared"))?;
                        size = size.saturating_add(with.len());
                        if size > FILLED_MAX {
                            return None;
                        }
                        if !seen.iter().any(|u| u == f.var) {
                            seen.push(f.var.to_string());
                        }
                        Some(with.clone())
                    });
                    if size > FILLED_MAX {
                        notes.push(format!("{name}: {}: with its shared variables filled in it's over {} KiB, so it isn't in the variables", plain(&var), FILLED_MAX >> 10));
                        return None;
                    }
                    if filled == value {
                        break;
                    }
                    value = filled;
                }
                for u in seen {
                    if !used.contains(&u) {
                        used.push(u);
                    }
                }
                let found = references(&value);
                let whole = matches!(found.as_slice(), [one] if one.span == (0..value.len()));
                let refs: Vec<(Option<String>, String)> = found
                    .iter()
                    .map(|f| {
                        let known = |ns: &str| ns == "shared" || db_names.iter().chain(&service_names).any(|n| n == ns);
                        (f.namespace.map(|ns| if known(ns) { ns.to_string() } else { String::new() }), if roll_fetch::valid_name(f.var) { f.var.to_string() } else { String::new() })
                    })
                    .collect();
                let lower = value.to_ascii_lowercase();
                let connects = if refs.is_empty() { db_hosts.iter().position(|h| mentions(&lower, h)) } else { None };
                Some(Var { name: var, value, refs, whole, connects })
            })
            .collect();
        read.push((vars, used));
    }
    // As roll.toml: names only from here on.
    let known: Vec<apps_build::imports::RailwayDatabase<'_>> =
        databases.iter().zip(&db_names).map(|(d, name)| apps_build::imports::RailwayDatabase { name, kind: d["source"]["image"].as_str().and_then(apps_build::imports::railway_database).unwrap_or("") }).collect();
    let refs: Vec<Vec<Vec<apps_build::imports::RailwayRef<'_>>>> =
        read.iter().map(|(vars, _)| vars.iter().map(|v| v.refs.iter().map(|(ns, var)| apps_build::imports::RailwayRef { namespace: ns.as_deref(), var }).collect()).collect()).collect();
    let names: Vec<(Vec<apps_build::imports::RailwayVar<'_>>, Vec<&str>, Vec<apps_build::imports::RailwayVolume<'_>>)> = services
        .iter()
        .zip(&read)
        .zip(&refs)
        .map(|((s, (vars, used)), refs)| {
            let vars = vars.iter().zip(refs).map(|(v, refs)| apps_build::imports::RailwayVar { name: &v.name, refs, whole: v.whole, connects: v.connects.map(|i| db_names[i].as_str()) }).collect();
            let mounted = volumes.iter().filter(|v| v["serviceId"].is_string() && v["serviceId"] == s["serviceId"]).map(|v| apps_build::imports::RailwayVolume { mount: v["mountPath"].as_str().unwrap_or(""), size_mb: v["sizeMB"].as_i64().unwrap_or(0) }).collect();
            (vars, used.iter().map(String::as_str).collect(), mounted)
        })
        .collect();
    let given: Vec<apps_build::imports::RailwayService<'_>> = services.iter().zip(&names).map(|(instance, (vars, shared, volumes))| apps_build::imports::RailwayService { instance, volumes, vars, shared }).collect();
    let made = apps_build::imports::railway_project_to_toml(&apps_build::imports::RailwayLive { services: &given, databases: &known })?;
    let mut all = made.notes;
    all.extend(notes);
    let services = made
        .services
        .into_iter()
        .zip(read)
        .map(|(m, (vars, _))| {
            let mut left_out = m.left_out;
            let mut kept: Vec<(String, String)> = Vec::new();
            for v in vars {
                if left_out.contains(&v.name) {
                    continue;
                }
                match m.rewrites.get(&v.name) {
                    None => kept.push((v.name, v.value)),
                    // Each reference as roll writes it, in the order they were given.
                    Some(with) if with.len() == v.refs.len() => {
                        let mut with = with.iter();
                        let value = replaced(&v.value, |_| with.next().cloned());
                        kept.push((v.name, value));
                    }
                    Some(_) => left_out.push(v.name),
                }
            }
            kept.sort();
            Imported { name: m.name, vars: kept, left_out: left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect() }
        })
        .collect();
    Ok(Live { toml: made.toml, notes: all, services })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_read_and_replaced_where_they_are() {
        let value = "postgres://${{Postgres.PGUSER}}:${{ Postgres.PGPASSWORD }}@${{my api.RAILWAY_PRIVATE_DOMAIN}}/${{ NAME }}?x=${{secret(32)}}";
        let found: Vec<(Option<&str>, &str)> = references(value).iter().map(|f| (f.namespace, f.var)).collect();
        assert_eq!(found, [(Some("Postgres"), "PGUSER"), (Some("Postgres"), "PGPASSWORD"), (Some("my api"), "RAILWAY_PRIVATE_DOMAIN"), (None, "NAME"), (None, "secret(32)")]);
        let mut n = 0;
        let out = replaced(value, |f| {
            n += 1;
            (f.var != "NAME").then(|| format!("<{n}>"))
        });
        assert_eq!(out, "postgres://<1>:<2>@<3>/${{ NAME }}?x=<5>");
        assert!(references("${{ open").is_empty() && references("$${ not }").is_empty());
        assert!(mentions("redis://default:pw@redis.railway.internal:6379", &private_host("Redis")) && !mentions("my-redis.railway.internal", &private_host("Redis")));
        assert!(is_id("0f8fad5b-d9cb-469f-a165-70867728950e") && !is_id("shop") && !is_id("0f8fad5b-d9cb-469f-a165-70867728950"));
    }
}

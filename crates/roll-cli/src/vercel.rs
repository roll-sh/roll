//! `roll apps import --from vercel --project NAME_OR_ID [--team ID] [--target TARGET]`: a running
//! Vercel project read through Vercel's REST API from this machine, so the Vercel token never
//! reaches rolld (docs/apps/moving-from.md, "Vercel"). What it reads becomes roll.toml in
//! `apps_build::imports::vercel_project_to_toml`, with the checkout it runs in (its vercel.json,
//! middleware and functions), which is given the variables' names only: their values leave here
//! just once, into the file `--vars-out` names.
//!
//! Neither the token nor a variable's value goes in an error, a note or a log: an answer's body is
//! never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use crate::render::{Imported, Live};
use anyhow::{Context, bail, ensure};
use apps_build::imports::{SiteVar, VarState};
use reqwest::StatusCode;
use serde_json::Value;

/// Vercel's REST API. The host is fixed: the token goes nowhere else.
const API: &str = "https://api.vercel.com";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real token off this machine.
const API_ENV: &str = "ROLL_VERCEL_API";

/// A page of domains, and the most pages read.
const PAGE: &str = "100";
const PAGES_MAX: usize = 20;

/// What to read.
pub struct Select {
    /// The project, by its name or its id (`prj_…`).
    pub project: String,
    /// The team that owns it (`team_…`), for a team's project.
    pub team: Option<String>,
    /// `production`, `preview` or `development`: whose variables are read.
    pub target: String,
}

/// A name or an id as Vercel writes them, which is all that goes in a path or a query.
fn plain_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && !s.starts_with('.')
}

struct Vercel {
    api: Client,
    team: Option<String>,
}

impl Vercel {
    /// `GET <path>` with the team: its JSON. `what` names what's read, for the error.
    async fn get(&self, path: &str, query: &[(&str, &str)], what: &str) -> anyhow::Result<Value> {
        let mut q = query.to_vec();
        // A team's id (`team_…`) or its slug, as its dashboard's URLs show it.
        if let Some(t) = &self.team {
            q.push((if t.starts_with("team_") { "teamId" } else { "slug" }, t));
        }
        let team = self.team.is_some();
        let refusal = |status: StatusCode| {
            Some(match status.as_u16() {
                401 => "Vercel didn't take the token (401). Check VERCEL_TOKEN: Account Settings → Tokens in Vercel's dashboard makes one".into(),
                403 if team => "the token may not read it (403). Check that the token's scope includes the team, and that --team is the team's id (team_…)".into(),
                403 => "the token may not read it (403). A team's project needs --team <id> (team_…), and a token whose scope includes the team".into(),
                404 => "Vercel has none that this token sees (404). Check the project's name or id, and --team for a team's project".into(),
                _ => return None,
            })
        };
        Ok(self.api.get(path, &q, &[], &format!("Vercel: {what}"), refusal).await?.0)
    }
}

/// Whether an item of the env list is for `target` (Vercel answers one target or several).
fn for_target(item: &Value, target: &str) -> bool {
    match &item["target"] {
        Value::String(t) => t == target,
        Value::Array(ts) => ts.iter().any(|t| t == target),
        _ => false,
    }
}

/// Read a project from Vercel as roll.toml, with its variables of `select.target` for
/// `--vars-out`.
pub async fn read(select: &Select) -> anyhow::Result<Live> {
    ensure!(plain_id(&select.project), "--project is the Vercel project's name (a-z, 0-9, ., _ and -), as `vercel project ls` lists it, or its id (prj_…)");
    if let Some(t) = &select.team {
        ensure!(plain_id(t), "--team is the Vercel team's id (team_…), as `vercel teams ls` lists it");
    }
    let Some(token) = env_token("VERCEL_TOKEN") else {
        bail!("no Vercel token: set VERCEL_TOKEN to one (Vercel's dashboard makes it: Account Settings → Tokens, scoped to the team that owns the project)");
    };
    let v = Vercel { api: Client::new("Vercel", API, API_ENV, &checked_token("Vercel", "VERCEL_TOKEN", token)?)?, team: select.team.clone() };
    // The project first: a wrong token or name is said once, by the plainest call.
    let project = v.get(&format!("/v9/projects/{}", select.project), &[], &format!("project {}", select.project)).await?;
    let id = project["id"].as_str().filter(|id| plain_id(id)).context("Vercel: the project has no id")?.to_string();
    // Its domains, a page at a time: each page says where the next starts (`pagination.next`).
    let mut domains = Vec::new();
    let mut notes = Vec::new();
    let mut until: Option<String> = None;
    for page in 0.. {
        if page == PAGES_MAX {
            notes.push(format!("Vercel listed more than {PAGES_MAX} pages of the project's domains: the rest weren't read"));
            break;
        }
        let mut q = vec![("limit", PAGE)];
        if let Some(u) = &until {
            q.push(("until", u));
        }
        let answer = v.get(&format!("/v9/projects/{id}/domains"), &q, "the project's domains").await?;
        let list = answer["domains"].as_array().context("Vercel: the project's domains: the answer has no list")?;
        domains.extend(list.iter().cloned());
        let next = answer["pagination"]["next"].as_i64().map(|n| n.to_string()).filter(|n| until.as_deref() != Some(n.as_str()));
        match next {
            Some(n) if !list.is_empty() => until = Some(n),
            _ => break,
        }
    }
    // Its variables, decrypted: only the target's go on.
    let answer = v.get(&format!("/v10/projects/{id}/env"), &[("decrypt", "true")], "the project's variables").await?;
    let envs = answer["envs"].as_array().context("Vercel: the project's variables: the answer has no list")?;
    if answer["pagination"]["next"].is_number() {
        notes.push("Vercel answered the project's variables a page at a time: the ones after the first page weren't read".into());
    }
    let mut states: Vec<(String, VarState)> = Vec::new();
    let mut values: Vec<(String, String)> = Vec::new();
    for e in envs.iter().filter(|e| for_target(e, &select.target)) {
        let Some(k) = e["key"].as_str() else { continue };
        let branch = e["gitBranch"].as_str().is_some_and(|b| !b.is_empty());
        let state = match (e["type"].as_str().unwrap_or(""), &e["value"]) {
            _ if branch => VarState::Branch,
            ("sensitive", _) => VarState::Hidden,
            ("secret", _) => VarState::Legacy,
            ("system", _) => VarState::System,
            // An encrypted value Vercel didn't decrypt is ciphertext: never written.
            ("encrypted", _) if e["decrypted"] == false => VarState::Hidden,
            (_, Value::String(_)) => VarState::Read,
            _ => VarState::Hidden,
        };
        // The target's own value wins over a branch's.
        match states.iter().position(|(have, _)| have == k) {
            Some(i) if states[i].1 == VarState::Branch && state != VarState::Branch => states[i].1 = state,
            Some(_) => continue,
            None => states.push((k.to_string(), state)),
        }
        if state == VarState::Read {
            values.retain(|(have, _)| have != k);
            values.push((k.to_string(), e["value"].as_str().unwrap_or_default().to_string()));
        }
    }
    let given: Vec<SiteVar<'_>> = states.iter().map(|(name, state)| SiteVar { name, state: *state }).collect();
    let checkout = apps_build::DirTree::new(".");
    let made = apps_build::imports::vercel_project_to_toml(&apps_build::imports::VercelLive { project: &project, domains: &domains, vars: &given, target: &select.target, checkout: Some(&checkout) })?;
    let mut all = made.notes;
    all.extend(notes);
    let mut vars: Vec<(String, String)> = values.into_iter().filter(|(k, _)| !made.left_out.contains(k) && states.iter().any(|(s, st)| s == k && *st == VarState::Read)).collect();
    vars.sort();
    let left_out = made.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect();
    Ok(Live { toml: made.toml, notes: all, services: vec![Imported { name: made.name, vars, left_out }] })
}

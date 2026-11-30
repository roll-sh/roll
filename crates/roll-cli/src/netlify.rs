//! `roll apps import --from netlify --site NAME_OR_ID [--target TARGET]`: a running Netlify site
//! read through Netlify's REST API from this machine, so the Netlify token never reaches rolld
//! (docs/apps/moving-from.md, "Netlify"). What it reads becomes roll.toml in
//! `apps_build::imports::netlify_site_to_toml`, with the checkout it runs in (its netlify.toml,
//! `_redirects`, functions and edge functions), which is given the variables' names only: their
//! values leave here just once, into the file `--vars-out` names.
//!
//! Neither the token nor a variable's value goes in an error, a note or a log: an answer's body is
//! never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use crate::render::{Imported, Live};
use anyhow::{Context, bail, ensure};
use apps_build::imports::{SiteVar, VarState};
use reqwest::StatusCode;
use serde_json::Value;

/// Netlify's REST API. The host is fixed: the token goes nowhere else.
const API: &str = "https://api.netlify.com/api/v1";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real token off this machine.
const API_ENV: &str = "ROLL_NETLIFY_API";

/// A page of sites, and the most pages read to find one by its name.
const PAGE: usize = 100;
const PAGES_MAX: usize = 20;

/// What to read.
pub struct Select {
    /// The site, by its name (`<name>.netlify.app` too) or its id (a UUID).
    pub site: String,
    /// `production`, `preview` or `development`: whose variables are read.
    pub target: String,
}

/// A site's id as Netlify writes them: a UUID.
fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// An account's id as Netlify writes them, which is all that goes in a path.
fn account_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|id| !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

struct Netlify {
    api: Client,
}

impl Netlify {
    /// `GET <path>`: its JSON. `what` names what's read, for the error.
    async fn get(&self, path: &str, query: &[(&str, &str)], what: &str) -> anyhow::Result<Value> {
        let refusal = |status: StatusCode| {
            Some(match status.as_u16() {
                401 => "Netlify didn't take the token (401). Check NETLIFY_AUTH_TOKEN: User settings → Applications → Personal access tokens in Netlify's dashboard makes one".into(),
                403 => "the token may not read it (403). Check that the token's user is a member of the team that owns the site, with a role that reads its environment variables".into(),
                404 => "Netlify has none that this token sees (404). Check the site's name (as `netlify sites:list` lists it) or its id, and the team the token's user is in".into(),
                _ => return None,
            })
        };
        Ok(self.api.get(path, query, &[], &format!("Netlify: {what}"), refusal).await?.0)
    }

    /// The site `given` names: by its id, or by its name among the sites the token sees (only
    /// an exact match counts).
    async fn site(&self, given: &str) -> anyhow::Result<Value> {
        if is_uuid(given) {
            return self.get(&format!("/sites/{given}"), &[], &format!("site {given}")).await;
        }
        let name = given.strip_suffix(".netlify.app").unwrap_or(given);
        ensure!(!name.is_empty() && name.len() <= 63 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "--site is the Netlify site's name (a-z, 0-9 and -), as `netlify sites:list` lists it, or its id");
        let per = PAGE.to_string();
        let mut found = Vec::new();
        for page in 1..=PAGES_MAX {
            let p = page.to_string();
            let list = self.get("/sites", &[("name", name), ("filter", "all"), ("per_page", &per), ("page", &p)], "the sites").await?;
            let list = list.as_array().context("Netlify: the sites: the answer isn't a list")?;
            found.extend(list.iter().filter(|s| s["name"] == name).cloned());
            if list.len() < PAGE {
                break;
            }
            ensure!(page < PAGES_MAX, "Netlify: more than {PAGES_MAX} pages of sites answer to {name}: name it by its id");
        }
        match found.as_slice() {
            [] => bail!("Netlify has no site named {name} that this token sees: --site takes the name as `netlify sites:list` lists it, or the site's id. Check the team the token's user is in"),
            [one] => {
                let id = one["id"].as_str().filter(|id| is_uuid(id)).context("Netlify: the site has no id")?;
                self.get(&format!("/sites/{id}"), &[], &format!("site {name}")).await
            }
            many => {
                let list: Vec<String> = many.iter().map(|s| format!("  {}  in the team {}", s["id"].as_str().unwrap_or("?").chars().filter(|c| !c.is_control()).take(64).collect::<String>(), s["account_slug"].as_str().unwrap_or("?").chars().filter(|c| !c.is_control()).take(64).collect::<String>())).collect();
                bail!("{} Netlify sites are named {name}: say which by its id, `--site <id>`\n{}", many.len(), list.join("\n"))
            }
        }
    }
}

/// The context a target's values are under on Netlify.
fn context_of(target: &str) -> &'static str {
    match target {
        "preview" => "deploy-preview",
        "development" => "dev",
        _ => "production",
    }
}

/// Read a site from Netlify as roll.toml, with its variables of `select.target` for `--vars-out`.
pub async fn read(select: &Select) -> anyhow::Result<Live> {
    let Some(token) = env_token("NETLIFY_AUTH_TOKEN") else {
        bail!("no Netlify token: set NETLIFY_AUTH_TOKEN to one (Netlify's dashboard makes it: User settings → Applications → Personal access tokens)");
    };
    let n = Netlify { api: Client::new("Netlify", API, API_ENV, &checked_token("Netlify", "NETLIFY_AUTH_TOKEN", token)?)? };
    // The site first: a wrong token or name is said once, by the plainest call.
    let site = n.site(&select.site).await?;
    let id = site["id"].as_str().filter(|id| is_uuid(id)).context("Netlify: the site has no id")?.to_string();
    let account = account_id(&site["account_id"]).context("Netlify: the site has no team (account_id)")?.to_string();
    // Its variables (each with a value per context): the target's, else every context's.
    let answer = n.get(&format!("/accounts/{account}/env"), &[("site_id", id.as_str())], "the site's environment variables").await?;
    let list = answer.as_array().context("Netlify: the site's environment variables: the answer isn't a list")?;
    let context = context_of(&select.target);
    let mut states: Vec<(String, VarState)> = Vec::new();
    let mut values: Vec<(String, String)> = Vec::new();
    for e in list {
        let Some(k) = e["key"].as_str().filter(|k| !states.iter().any(|(have, _)| have == k)) else { continue };
        let all = e["values"].as_array().map(Vec::as_slice).unwrap_or_default();
        let of = |c: &str| all.iter().find(|v| v["context"] == c);
        let value = of(context).or_else(|| of("all"));
        let state = match value {
            None if all.iter().any(|v| v["context"] == "branch") => VarState::Branch,
            // Not set for this target: nothing to write or say.
            None => continue,
            // A secret's value is never written, whatever Netlify answers for it.
            Some(_) if e["is_secret"] == true => VarState::Hidden,
            Some(v) if v["value"].is_string() => VarState::Read,
            Some(_) => VarState::Hidden,
        };
        if state == VarState::Read {
            values.push((k.to_string(), value.and_then(|v| v["value"].as_str()).unwrap_or_default().to_string()));
        }
        states.push((k.to_string(), state));
    }
    let given: Vec<SiteVar<'_>> = states.iter().map(|(name, state)| SiteVar { name, state: *state }).collect();
    let checkout = apps_build::DirTree::new(".");
    let made = apps_build::imports::netlify_site_to_toml(&apps_build::imports::NetlifyLive { site: &site, vars: &given, target: &select.target, checkout: Some(&checkout) })?;
    let mut vars: Vec<(String, String)> = values.into_iter().filter(|(k, _)| !made.left_out.contains(k)).collect();
    vars.sort();
    let left_out = made.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect();
    Ok(Live { toml: made.toml, notes: made.notes, services: vec![Imported { name: made.name, vars, left_out }] })
}

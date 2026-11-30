//! `roll apps import --from heroku --app NAME`: a running Heroku app read through Heroku's
//! Platform API (v3) from this machine, so the Heroku token never reaches rolld
//! (docs/apps/moving-from.md, "Heroku"). What it reads becomes roll.toml in
//! `apps_build::imports::heroku_app_to_toml`, which is given the config vars' names only: their
//! values leave here just once, into the file `--vars-out` names.
//!
//! Neither the token nor a config var's value goes in an error, a note or a log: an answer's body
//! is never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use anyhow::{Context, bail, ensure};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, RANGE};
use serde_json::Value;
use zeroize::Zeroizing;

/// Heroku's Platform API. The host is fixed: the token goes nowhere else.
const API: &str = "https://api.heroku.com";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real token off this machine.
const API_ENV: &str = "ROLL_HEROKU_API";

/// The netrc entry the Heroku CLI writes at `heroku login`.
const NETRC_MACHINE: &str = "api.heroku.com";

/// What was read from Heroku, as roll.toml and what to do by hand.
pub struct Live {
    pub toml: String,
    pub notes: Vec<String>,
    /// The services roll.toml declares, the web one first.
    pub services: Vec<String>,
    /// The config vars for the `.env` file (`None`: not asked for, so never read).
    pub vars: Option<Vec<(String, String)>>,
    /// The config vars' names kept out of it: an add-on's and Heroku's own.
    pub left_out: Vec<String>,
}

/// The Heroku token: `HEROKU_API_KEY`, else the password of the Heroku CLI's netrc entry.
fn token() -> anyhow::Result<Zeroizing<String>> {
    let found = match env_token("HEROKU_API_KEY") {
        Some(t) => Some(("HEROKU_API_KEY", t)),
        None => netrc().map(|t| ("the netrc entry for api.heroku.com", t)),
    };
    let Some((from, t)) = found else {
        bail!(
            "no Heroku token: set HEROKU_API_KEY to one (`heroku auth:token` prints your login's; `heroku authorizations:create --scope read-protected` makes a scoped one, which reads config vars and changes nothing), or run `heroku login`, which writes one to your netrc file"
        );
    };
    checked_token("Heroku", from, t)
}

/// The Heroku CLI's token in the user's netrc file (`~/.netrc`; `_netrc` on Windows).
fn netrc() -> Option<String> {
    let home = crate::sys::home()?;
    [".netrc", "_netrc"].iter().find_map(|name| {
        let path = home.join(name);
        // A netrc file is a few lines: one past 1 MiB isn't one.
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > 1 << 20 {
            return None;
        }
        netrc_password(&std::fs::read_to_string(path).ok()?, NETRC_MACHINE)
    })
}

/// The password of `machine`'s entry in netrc text (`machine <host> login <user> password <p>`,
/// on one line or several).
fn netrc_password(text: &str, machine: &str) -> Option<String> {
    let text: String = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect::<Vec<_>>().join("\n");
    let mut words = text.split_whitespace();
    let mut ours = false;
    while let Some(w) = words.next() {
        match w {
            "machine" => ours = words.next() == Some(machine),
            "default" => ours = false,
            "login" | "account" => {
                words.next();
            }
            "password" => {
                let p = words.next()?;
                if ours {
                    return Some(p.to_string());
                }
            }
            // A macro runs to a blank line, which words don't show: nothing after it is read.
            "macdef" => return None,
            _ => {}
        }
    }
    None
}

struct Heroku {
    api: Client,
    app: String,
}

impl Heroku {
    fn new(app: &str) -> anyhow::Result<Heroku> {
        // A name or an id, as Heroku writes them: it goes in a path.
        ensure!(!app.is_empty() && app.len() <= 64 && app.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "--app is the Heroku app's name (a-z, 0-9 and -), as `heroku apps` lists it");
        Ok(Heroku { api: Client::new("Heroku", API, API_ENV, &token()?)?, app: app.to_ascii_lowercase() })
    }

    /// `GET /apps/{app}{path}`: its JSON, and whether Heroku said there's more (206).
    async fn get(&self, path: &str, what: &str, range: Option<&str>) -> anyhow::Result<(Value, bool)> {
        let what = format!("Heroku: {}'s {what}", self.app);
        let mut headers = vec![(ACCEPT, "application/vnd.heroku+json; version=3")];
        headers.extend(range.map(|r| (RANGE, r)));
        let (v, status) = self.api.get(&format!("/apps/{}{path}", self.app), &[], &headers, &what, |status| self.refusal(status, path)).await?;
        Ok((v, status == StatusCode::PARTIAL_CONTENT))
    }

    /// What a status that isn't a success means, and what to check (none: nothing of Heroku's
    /// own to say).
    fn refusal(&self, status: StatusCode, path: &str) -> Option<String> {
        Some(match status.as_u16() {
            401 => "Heroku didn't take the token (401). Check HEROKU_API_KEY, or the login in your netrc file: `heroku auth:token` prints a current one".into(),
            403 if path == "/config-vars" => "the token may not read config vars (403). A scoped authorization needs `read-protected`: `heroku authorizations:create --scope read-protected`".into(),
            403 => format!("the token may not read {} (403). Check that your account has access to the app (its team's too), and that a scoped authorization has `read`", self.app),
            404 => format!("Heroku has no app {} that this token sees (404). Check the name (`heroku apps` lists them) and the account the token is for", self.app),
            _ => return None,
        })
    }

    /// The latest release's version and its slug's commit, when it's the one that runs (a failed
    /// release phase leaves an older one current). Nothing if they can't be read: the import
    /// doesn't need them.
    async fn release(&self) -> Option<(i64, Option<String>)> {
        let (list, _) = self.get("/releases", "releases", Some("version ..; order=desc, max=1")).await.ok()?;
        let latest = list.as_array()?.first().filter(|r| r["current"] != false)?;
        let version = latest["version"].as_i64()?;
        let commit = match latest["slug"]["id"].as_str().filter(|id| !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
            Some(id) => self.get(&format!("/slugs/{id}"), "slug", None).await.ok().and_then(|(s, _)| s["commit"].as_str().map(str::to_string)),
            None => None,
        };
        Some((version, commit))
    }
}

/// Read `app` from Heroku as roll.toml. Its config vars are read only `with_vars` (for
/// `--vars-out`); `procfile` is the checkout's Procfile, for a release phase the formation doesn't
/// list.
pub async fn read(app: &str, with_vars: bool, procfile: Option<&str>) -> anyhow::Result<Live> {
    let h = Heroku::new(app)?;
    // The app first: a wrong token or name is said once, by the plainest call.
    let (info, _) = h.get("", "app", None).await?;
    let (formation, more_formation) = h.get("/formation", "formation", None).await?;
    let (addons, more_addons) = h.get("/addons", "add-ons", None).await?;
    let (domains, more_domains) = h.get("/domains", "domains", None).await?;
    let release = h.release().await;
    // Only named in a note: the import doesn't need them.
    let buildpacks = h.get("/buildpack-installations", "buildpacks", None).await.ok().map(|(b, _)| b);
    let config = match with_vars {
        true => {
            let (v, _) = h.get("/config-vars", "config vars", None).await?;
            Some(v.as_object().cloned().context("Heroku: the config vars' answer isn't an object")?)
        }
        false => None,
    };
    let names: Option<Vec<String>> = config.as_ref().map(|c| c.keys().cloned().collect());
    let made = apps_build::imports::heroku_app_to_toml(&apps_build::imports::HerokuApp {
        app: &info,
        formation: &formation,
        addons: &addons,
        domains: &domains,
        config_vars: names.as_deref(),
        procfile,
        release: release.as_ref().map(|(v, c)| (*v, c.as_deref())),
        buildpacks: buildpacks.as_ref(),
    })?;
    let mut notes = made.notes;
    for (more, what) in [(more_formation, "process types"), (more_addons, "add-ons"), (more_domains, "domains")] {
        if more {
            notes.push(format!("Heroku listed only the first of the app's {what}: the rest aren't here"));
        }
    }
    let vars = config.map(|c| {
        let mut vars = Vec::new();
        for (k, v) in c {
            match v {
                _ if made.left_out.contains(&k) => {}
                Value::String(v) => vars.push((k, v)),
                // Unset on Heroku: nothing to write.
                Value::Null => {}
                _ => notes.push(format!("{k}: its value isn't text, so it isn't in the variables")),
            }
        }
        vars
    });
    if vars.is_none() {
        notes.push("the config vars weren't read: `--vars-out FILE` writes them to a file only you can read".into());
    }
    Ok(Live { toml: made.toml, notes, services: made.services, vars, left_out: made.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect() })
}

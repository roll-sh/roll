//! `roll apps import --from fly --app NAME`: a running Fly app read through Fly's Machines API
//! (v1) from this machine, so the Fly token never reaches rolld (docs/apps/moving-from.md,
//! "Fly.io"). What it reads becomes roll.toml in `apps_build::imports::fly_app_to_toml`, which is
//! given the variables' and the secrets' names only: the machines' variables leave here just
//! once, into the file `--vars-out` names, and Fly never answers a secret's value.
//!
//! Neither the token nor a variable's value goes in an error, a note or a log: an answer's body is
//! never quoted, and a refusal says what to check instead.

use crate::platform_api::{Client, checked_token, env_token};
use anyhow::{bail, ensure};
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde_json::Value;
use zeroize::Zeroizing;

/// Fly's Machines API. The host is fixed: the token goes nowhere else.
const API: &str = "https://api.machines.dev/v1";

/// FOR TESTS ONLY: another base URL for the API (`roll-cli/tests/apps.rs` serves a small fake
/// one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it
/// can't send a real token off this machine.
const API_ENV: &str = "ROLL_FLY_API";

/// The most pages of certificates that are read.
const PAGES_MAX: usize = 20;

/// Fly's API with the token from `FLY_API_TOKEN`: a macaroon (`FlyV1 fm2_…`, what `fly tokens
/// create` prints) goes as it is, any other as a bearer token.
fn client() -> anyhow::Result<Client> {
    let Some(token) = env_token("FLY_API_TOKEN") else {
        bail!("no Fly API token: set FLY_API_TOKEN to one (`fly tokens create readonly` makes one that only reads; `fly auth token` prints yours)");
    };
    let token = Zeroizing::new(token);
    match token.strip_prefix("FlyV1 ") {
        Some(macaroon) => {
            let macaroon = checked_token("Fly", "FLY_API_TOKEN", macaroon.trim().to_string())?;
            Client::with_auth("Fly", API, API_ENV, AUTHORIZATION, &Zeroizing::new(format!("FlyV1 {}", macaroon.as_str())))
        }
        None => Client::new("Fly", API, API_ENV, &checked_token("Fly", "FLY_API_TOKEN", token.to_string())?),
    }
}

/// `GET <path>`: its JSON, or `None` for a 404 when `missing_is_none` (a list Fly may not answer
/// for this app or token). Any other refusal is an error: "couldn't read" is never "none".
async fn get(api: &Client, path: &str, query: &[(&str, &str)], what: &str, app: &str, missing_is_none: bool) -> anyhow::Result<Option<Value>> {
    let missing = std::sync::atomic::AtomicBool::new(false);
    let refusal = |status: StatusCode| {
        missing.store(status == StatusCode::NOT_FOUND, std::sync::atomic::Ordering::Relaxed);
        Some(match status.as_u16() {
            401 => "Fly didn't take the token (401). Check FLY_API_TOKEN: `fly tokens create readonly` makes a new one".into(),
            403 => format!("the token may not read it (403). Check that it's a token of the organization that owns {app}"),
            404 => format!("Fly has no app named {app} that this token sees (404). Check the name (`fly apps list`), and the token's organization"),
            _ => return None,
        })
    };
    match api.get(path, query, &[], &format!("Fly: {what}"), refusal).await {
        Ok((v, _)) => Ok(Some(v)),
        Err(_) if missing_is_none && missing.load(std::sync::atomic::Ordering::Relaxed) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A list Fly answers bare, or under `key` (`{"certificates": […], "next_cursor": …}`).
fn items(v: Value, key: &str) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove(key) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Read the Fly app `app` as roll.toml, with each service's variables (its newest machine's
/// `config.env`) for `--vars-out`. `release_command` is fly.toml's here, if there's one.
pub async fn read(app: &str, release_command: Option<&str>) -> anyhow::Result<crate::render::Live> {
    ensure!(!app.is_empty() && app.len() <= 63 && app.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "--app is the Fly app's name, as `fly apps list` shows it (a-z, 0-9 and -)");
    let api = client()?;
    // The machines first: a wrong token or name is said once, by the plainest call.
    let machines = get(&api, &format!("/apps/{app}/machines"), &[], "the app's machines", app, false).await?.unwrap_or_default();
    let Value::Array(mut machines) = machines else { bail!("Fly: the app's machines: the answer isn't a list") };
    let volumes = items(get(&api, &format!("/apps/{app}/volumes"), &[], "the app's volumes", app, false).await?.unwrap_or_default(), "volumes");
    let secrets = get(&api, &format!("/apps/{app}/secrets"), &[], "the app's secrets", app, true).await?.map(|v| items(v, "secrets"));
    // Certificates, following Fly's cursor.
    let mut certificates = Some(Vec::new());
    let mut cursor: Option<String> = None;
    for page in 0.. {
        ensure!(page < PAGES_MAX, "Fly: the app's certificates: more than {PAGES_MAX} pages of them");
        let query: Vec<(&str, &str)> = cursor.as_deref().map(|c| ("cursor", c)).into_iter().collect();
        let Some(v) = get(&api, &format!("/apps/{app}/certificates"), &query, "the app's certificates", app, page == 0).await? else {
            certificates = None;
            break;
        };
        let next = v["next_cursor"].as_str().filter(|c| !c.is_empty() && c.len() <= 512 && cursor.as_deref() != Some(*c)).map(str::to_string);
        certificates.as_mut().expect("read").extend(items(v, "certificates"));
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    // Each machine's variables, taken out of what the mapper sees: names only from here on.
    let envs: Vec<Vec<(String, String)>> = machines
        .iter_mut()
        .map(|m| match m["config"].as_object_mut().and_then(|c| c.remove("env")) {
            Some(Value::Object(env)) => env.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_string()))).collect(),
            _ => Vec::new(),
        })
        .collect();
    let names: Vec<Vec<&str>> = envs.iter().map(|e| e.iter().map(|(k, _)| k.as_str()).collect()).collect();
    let given: Vec<apps_build::imports::FlyMachine<'_>> = machines.iter().zip(&names).map(|(machine, env)| apps_build::imports::FlyMachine { machine, env }).collect();
    let secret_names: Option<Vec<&str>> = secrets.as_ref().map(|s| s.iter().filter_map(|s| s["name"].as_str().or(s["label"].as_str())).collect());
    let made = apps_build::imports::fly_app_to_toml(&apps_build::imports::FlyLive { app, machines: &given, volumes: &volumes, certificates: certificates.as_deref(), secrets: secret_names.as_deref(), release_command })?;
    let services = made
        .services
        .into_iter()
        .map(|s| {
            let mut vars: Vec<(String, String)> = envs[s.machine].iter().filter(|(k, _)| !s.left_out.contains(k)).cloned().collect();
            vars.sort();
            crate::render::Imported { name: s.name, vars, left_out: s.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect() }
        })
        .collect();
    Ok(crate::render::Live { toml: made.toml, notes: made.notes, services })
}

//! `roll apps import --from cloudrun --service NAME --region R [--project P]`: a running Cloud Run
//! service read through the Cloud Run Admin API (v2, and v1's domain mappings) from this machine,
//! so the Google access token never reaches rolld (docs/apps/moving-from.md, "Cloud Run"). What
//! it reads becomes roll.toml in `apps_build::imports::cloudrun_service_to_toml`, which is given
//! the variables' names only: their values leave here just once, into the file `--vars-out`
//! names. A Secret Manager secret is named, never read.
//!
//! The token is `GOOGLE_OAUTH_ACCESS_TOKEN`, else what `gcloud auth print-access-token` prints.
//! Neither it nor a variable's value goes in an error, a note or a log: an answer's body is never
//! quoted, and a refusal says what to check instead.

use crate::managers::{Ran, run};
use crate::platform_api::{Client, checked_token, env_token};
use anyhow::{Context, bail, ensure};
use reqwest::StatusCode;
use serde_json::Value;
use zeroize::Zeroizing;

/// The Admin API (v2). The host is fixed: the token goes nowhere else.
const API: &str = "https://run.googleapis.com";

/// FOR TESTS ONLY: another base URL for both of the APIs read (`roll-cli/tests/apps.rs` serves a
/// small fake one). It must be plain http on a loopback address (`http://127.0.0.1:<port>`), so
/// setting it can't send a real token off this machine.
const API_ENV: &str = "ROLL_CLOUDRUN_API";

/// The most pages of domain mappings that are read.
const PAGES_MAX: usize = 20;

/// What to read.
pub struct Select {
    pub service: String,
    pub region: String,
    /// The Google Cloud project; `gcloud config get-value project` when none is given.
    pub project: Option<String>,
}

/// `gcloud args`'s output, trimmed, or what failed (gcloud's last line of stderr, which never
/// holds a token).
async fn gcloud(args: &[&str]) -> anyhow::Result<Zeroizing<String>> {
    match run("gcloud", args).await.context("no Google Cloud access token or project: set GOOGLE_OAUTH_ACCESS_TOKEN (and say --project), or install gcloud and run `gcloud auth login`")? {
        Ran::Ok(out) => {
            let out = Zeroizing::new(out);
            Ok(Zeroizing::new(std::str::from_utf8(&out).map_err(|_| anyhow::anyhow!("gcloud {}: its answer isn't text", args.join(" ")))?.trim().to_string()))
        }
        Ran::Failed(e) => bail!("gcloud {}: {e}", args.join(" ")),
    }
}

/// A name as Cloud Run takes one in a path: a-z, 0-9 and -, plus `.` and `:` for a project
/// (`example.com:shop`).
fn path_name(s: &str, project: bool) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || (project && (b == b'.' || b == b':')))
}

/// `GET <path>` on `api`: its JSON, or `None` when Cloud Run refuses it with one of `none_on` (a
/// list or policy the import does without, which a note then says). Any other refusal is an
/// error: "couldn't read" is never "none".
async fn get(api: &Client, path: &str, query: &[(&str, &str)], what: &str, s: &Select, project: &str, none_on: &[u16]) -> anyhow::Result<Option<Value>> {
    let refused = std::sync::atomic::AtomicU16::new(0);
    let refusal = |status: StatusCode| {
        refused.store(status.as_u16(), std::sync::atomic::Ordering::Relaxed);
        Some(match status.as_u16() {
            401 => "Google didn't take the access token (401): it lasts an hour. Set GOOGLE_OAUTH_ACCESS_TOKEN to a fresh `gcloud auth print-access-token`, or unset it and run `gcloud auth login`".into(),
            403 => format!("the account may not read it (403). Check that it has Cloud Run Viewer (roles/run.viewer) on {project}, and that the Cloud Run Admin API is enabled there"),
            404 => format!("Cloud Run has no service {} in {} of {project} (404). Check the name and the region: `gcloud run services list --project {project}`", s.service, s.region),
            _ => return None,
        })
    };
    match api.get(path, query, &[], &format!("Cloud Run: {what}"), refusal).await {
        Ok((v, _)) => Ok(Some(v)),
        Err(_) if none_on.contains(&refused.load(std::sync::atomic::Ordering::Relaxed)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Read the Cloud Run service `s` as roll.toml, with its container's plain variables for
/// `--vars-out`.
pub async fn read(s: &Select) -> anyhow::Result<crate::render::Live> {
    ensure!(path_name(&s.service, false) && s.service.len() <= 63, "--service is the Cloud Run service's name, as `gcloud run services list` shows it (a-z, 0-9 and -)");
    ensure!(path_name(&s.region, false) && s.region.len() <= 40, "--region is the service's Cloud Run region (us-central1, europe-west1)");
    let token = match env_token("GOOGLE_OAUTH_ACCESS_TOKEN") {
        Some(t) => checked_token("Google Cloud", "GOOGLE_OAUTH_ACCESS_TOKEN", t)?,
        None => checked_token("Google Cloud", "gcloud auth print-access-token", gcloud(&["auth", "print-access-token"]).await?.to_string())?,
    };
    let project = match &s.project {
        Some(p) => p.clone(),
        None => {
            let p = gcloud(&["config", "get-value", "project"]).await?.to_string();
            ensure!(!p.is_empty() && p != "(unset)", "gcloud has no project set: say which with --project");
            p
        }
    };
    ensure!(path_name(&project, true), "--project is the Google Cloud project's id (a-z, 0-9 and -) or number");
    let api = Client::new("Cloud Run", API, API_ENV, &token)?;
    let path = format!("/v2/projects/{project}/locations/{}/services/{}", s.region, s.service);
    // The service first: a wrong token or name is said once, by the plainest call.
    let mut service = get(&api, &path, &[], "the service", s, &project, &[]).await?.unwrap_or_default();
    ensure!(service.is_object(), "Cloud Run: the service: the answer isn't one");
    // Who may invoke it: a 403 is a note too (reading a policy is a permission of its own).
    let iam = get(&api, &format!("{path}:getIamPolicy"), &[], "the service's IAM policy", s, &project, &[403, 404]).await?;
    // Its domain mappings: v1 only has them, on the region's own endpoint.
    let regional = format!("https://{}-run.googleapis.com", s.region);
    let v1 = Client::new("Cloud Run", &regional, API_ENV, &token)?;
    let mut domains: Option<Vec<String>> = Some(Vec::new());
    let mut cont: Option<String> = None;
    for page in 0.. {
        ensure!(page < PAGES_MAX, "Cloud Run: the domain mappings: more than {PAGES_MAX} pages of them");
        let mut query = vec![("limit", "100")];
        if let Some(c) = &cont {
            query.push(("continue", c));
        }
        let Some(v) = get(&v1, &format!("/apis/domains.cloudrun.com/v1/namespaces/{project}/domainmappings"), &query, "the domain mappings", s, &project, if page == 0 { &[404] } else { &[] }).await? else {
            domains = None;
            break;
        };
        let hosts = v["items"].as_array().into_iter().flatten().filter(|m| m["spec"]["routeName"] == s.service.as_str()).filter_map(|m| m["metadata"]["name"].as_str()).map(str::to_string);
        domains.as_mut().expect("read").extend(hosts);
        match v["metadata"]["continue"].as_str().filter(|c| !c.is_empty() && c.len() <= 1024 && cont.as_deref() != Some(*c)) {
            Some(c) => cont = Some(c.to_string()),
            None => break,
        }
    }
    // Every container's variables' values taken out of what the mapper sees: names only from
    // here on. The serving container's are kept for `--vars-out`.
    let ingress = apps_build::imports::cloudrun_ingress(service["template"]["containers"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    let mut vars: Vec<(String, String)> = Vec::new();
    for (i, c) in service["template"]["containers"].as_array_mut().into_iter().flatten().enumerate() {
        for e in c["env"].as_array_mut().into_iter().flatten() {
            let value = e.as_object_mut().and_then(|o| o.remove("value"));
            if let (true, Some(k), Some(Value::String(v))) = (i == ingress, e["name"].as_str(), value) {
                vars.push((k.to_string(), v));
            }
        }
    }
    let flags: Vec<bool> = vars.iter().map(|(_, v)| v.contains("/cloudsql/")).collect();
    let names: Vec<apps_build::imports::CloudRunVar<'_>> = vars.iter().zip(&flags).map(|((k, _), f)| apps_build::imports::CloudRunVar { name: k, cloud_sql: *f }).collect();
    let hosts: Option<Vec<&str>> = domains.as_ref().map(|d| d.iter().map(String::as_str).collect());
    let made = apps_build::imports::cloudrun_service_to_toml(&apps_build::imports::CloudRunLive { service: &service, vars: &names, iam: iam.as_ref(), domains: hosts.as_deref(), project: &project, region: &s.region })?;
    let mut kept: Vec<(String, String)> = vars.into_iter().filter(|(k, _)| !made.left_out.contains(k)).collect();
    kept.sort();
    let left_out = made.left_out.into_iter().filter(|k| roll_fetch::valid_name(k)).collect();
    Ok(crate::render::Live { toml: made.toml, notes: made.notes, services: vec![crate::render::Imported { name: made.name, vars: kept, left_out }] })
}

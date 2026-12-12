//! Sync kinds for hosting platforms (docs/secrets.md, "Syncs"): `vercel` (a project's environment
//! variables), `cloudflare` (a Worker's secrets), `aws-ssm` (Parameter Store `SecureString`s,
//! signed with SigV4 by hand: two JSON calls don't need an SDK) and `kubernetes` (one Secret in a
//! cluster, its API server a URL the tenant chose: fetched like webhooks, `PublicOnly`).
//!
//! Each platform's own credential is a secret of the sync's environment and folder, named in the
//! target (`token_key`, `access_key_id_key`…): roll-secrets resolves it at each push and never
//! pushes it ([`SyncTarget::credentials`]). The hosts are fixed public API hosts, so the client
//! needs no `PublicOnly`; it has timeouts, no redirects and a bounded read. `azure-devops`, whose
//! path takes the tenant's organization, goes through the same client with `PublicOnly` too.
//! Errors name keys and the target, and from the platform only its status and error code: never a
//! value or a token.

use super::{bad, block_on, target};
use roll_secrets::syncs::{Push, Resources, SYNC_MARK, SyncField, SyncTarget};
use roll_secrets::{Error, Result, Value};
use serde_json::{Value as Json, json};
use std::time::Duration;

/// The most of a platform's answer read.
const ANSWER_MAX: usize = 1 << 20;

/// The platforms' API bases (tests point them at a mock).
#[derive(Clone)]
pub(super) struct Http {
    client: reqwest::Client,
    vercel: String,
    cloudflare: String,
    /// `None`: AWS's own endpoints (`https://ssm.<region>.amazonaws.com`, `secretsmanager.…`);
    /// tests point every AWS service at one mock.
    ssm: Option<String>,
    render: String,
    netlify: String,
    fly: String,
    railway: String,
    heroku: String,
    /// `https://secretmanager.googleapis.com` and `https://oauth2.googleapis.com/token`.
    google: String,
    google_token: String,
    /// `https://login.microsoftonline.com`; the vault's own host when `None`.
    azure_login: String,
    azure_vault: Option<String>,
    /// `https://dev.azure.com`, called through `guarded`.
    azure_devops: String,
    /// The client with `roll_net::PublicOnly` (and no proxy), for platforms whose host takes a
    /// tenant's name; tests point it at a mock on loopback, so there it's `client`.
    guarded: reqwest::Client,
    /// `https://circleci.com/api/v2`.
    circleci: String,
    /// `https://api.bitbucket.org/2.0`.
    bitbucket: String,
    /// `https://app.terraform.io/api/v2`.
    terraform: String,
    /// `https://api.digitalocean.com/v2`.
    digitalocean: String,
}

impl Http {
    pub(super) fn new() -> Http {
        let mut h = Http::with_bases("https://api.vercel.com", "https://api.cloudflare.com", None, "https://api.render.com", "https://api.netlify.com");
        h.fly = "https://api.fly.io/graphql".into();
        h.railway = "https://backboard.railway.com/graphql/v2".into();
        h.heroku = "https://api.heroku.com".into();
        h.google = "https://secretmanager.googleapis.com".into();
        h.google_token = "https://oauth2.googleapis.com/token".into();
        h.azure_login = "https://login.microsoftonline.com".into();
        h.azure_vault = None;
        h.azure_devops = "https://dev.azure.com".into();
        h.guarded = Http::builder().dns_resolver(roll_net::PublicOnly).no_proxy().build().expect("an HTTP client");
        h.circleci = "https://circleci.com/api/v2".into();
        h.bitbucket = "https://api.bitbucket.org/2.0".into();
        h.terraform = "https://app.terraform.io/api/v2".into();
        h.digitalocean = "https://api.digitalocean.com/v2".into();
        h
    }

    fn with_bases(vercel: &str, cloudflare: &str, ssm: Option<&str>, render: &str, netlify: &str) -> Http {
        let client = Http::builder().build().expect("an HTTP client");
        Http { guarded: client.clone(), azure_devops: vercel.into(), client, vercel: vercel.into(), cloudflare: cloudflare.into(), ssm: ssm.map(Into::into), render: render.into(), netlify: netlify.into(), fly: format!("{render}/graphql"), railway: format!("{netlify}/graphql/v2"), heroku: vercel.into(), google: vercel.into(), google_token: format!("{vercel}/token"), azure_login: vercel.into(), azure_vault: Some(vercel.into()), circleci: vercel.into(), bitbucket: format!("{vercel}/2.0"), terraform: format!("{vercel}/api/v2"), digitalocean: format!("{vercel}/v2") }
    }

    pub(super) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The client with `roll_net::PublicOnly`, for hosts built from a tenant's name.
    pub(super) fn guarded(&self) -> &reqwest::Client {
        &self.guarded
    }

    /// Clients without `PublicOnly`, for tests' mocks on loopback.
    #[cfg(test)]
    pub(super) fn plain() -> Http {
        Http::with_bases("http://unused", "http://unused", None, "http://unused", "http://unused")
    }

    /// Timeouts, no redirects.
    fn builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder().timeout(Duration::from_secs(20)).connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-sync")
    }

    /// Send, and read at most [`ANSWER_MAX`] of the answer as JSON (`Null` if it isn't).
    pub(super) async fn send(&self, req: reqwest::RequestBuilder, what: &str) -> Result<(reqwest::StatusCode, Json)> {
        let (client, req) = req.build_split();
        let mut req = req.map_err(|e| Error::Link(format!("{what}: {}", e.without_url())))?;
        super::faked(&mut req);
        let mut resp = client.execute(req).await.map_err(|e| Error::Link(format!("{what}: {}", e.without_url())))?;
        let status = resp.status();
        let mut body = Vec::new();
        while let Some(c) = resp.chunk().await.map_err(|e| Error::Link(format!("{what}: {}", e.without_url())))? {
            if body.len() + c.len() > ANSWER_MAX {
                return Err(Error::Link(format!("{what}: the answer is over {} KiB", ANSWER_MAX >> 10)));
            }
            body.extend_from_slice(&c);
        }
        Ok((status, serde_json::from_slice(&body).unwrap_or(Json::Null)))
    }
}

/// A credential roll-secrets resolved for this push.
pub(super) fn credential<'a>(p: &'a Push<'_>, key: &str) -> Result<&'a str> {
    p.credentials.get(key).map(Value::expose).ok_or_else(|| bad(format!("{key} isn't set in {}:{}", p.environment, p.path)))
}

pub(super) fn ident(s: &str, max: usize, extra: &str) -> bool {
    !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

pub(super) fn key_field(kind: &str, name: &str, v: Option<String>) -> Result<String> {
    let v = v.unwrap_or_default();
    roll_secrets::names::key(&v).map_err(|_| bad(format!("a {kind} target's {name} is a key of this environment")))?;
    Ok(v)
}

/// The keys a target's credential fields name.
pub(super) fn credential_keys(t: &Json, fields: &[&str]) -> Vec<String> {
    fields.iter().filter_map(|f| t[*f].as_str().map(|k| k.trim().to_string())).collect()
}

/// An AWS region's name (`us-east-1`).
pub(super) fn aws_region(r: &str) -> bool {
    ident(r, 32, "-") && !r.chars().any(|c| c.is_ascii_uppercase()) && !r.starts_with('-')
}

/// How an AWS sync signs its calls: a session of one of the project's AWS roles (`role`, assumed
/// for each push: nothing kept), or an IAM user's keys stored in roll.
#[derive(Debug, PartialEq)]
pub(super) enum AwsAuth {
    Role(String),
    Keys { access_key_id_key: String, secret_access_key_key: String },
}

impl AwsAuth {
    /// Exactly one of `role` or both key fields.
    fn of(kind: &str, role: Option<String>, ak: Option<String>, sk: Option<String>) -> Result<AwsAuth> {
        match (role, ak, sk) {
            (Some(role), None, None) if ident(&role, 64, "-_") => Ok(AwsAuth::Role(role)),
            (Some(_), None, None) => Err(bad("role is the name of one of the project's AWS roles (…/aws-roles)")),
            (None, Some(ak), Some(sk)) => Ok(AwsAuth::Keys { access_key_id_key: key_field(kind, "access_key_id_key", Some(ak))?, secret_access_key_key: key_field(kind, "secret_access_key_key", Some(sk))? }),
            _ => Err(bad(format!("a {kind} target signs in with role (one of the project's AWS roles) or with both access_key_id_key and secret_access_key_key, not both"))),
        }
    }

    fn role(&self) -> Option<String> {
        match self {
            AwsAuth::Role(r) => Some(r.clone()),
            AwsAuth::Keys { .. } => None,
        }
    }

    fn keys(&self) -> Vec<String> {
        match self {
            AwsAuth::Role(_) => vec![],
            AwsAuth::Keys { access_key_id_key, secret_access_key_key } => vec![access_key_id_key.clone(), secret_access_key_key.clone()],
        }
    }

    /// This push's access key, secret and session token (a role's session has one).
    fn signer<'a>(&self, p: &'a Push<'_>, kind: &str) -> Result<(&'a str, &'a str, Option<&'a str>)> {
        match self {
            AwsAuth::Role(_) => {
                let s = p.aws.ok_or_else(|| bad(format!("an {kind} sync with a role signs in as the project's AWS role")))?;
                Ok((s.access_key_id.expose(), s.secret_access_key.expose(), Some(s.session_token.expose())))
            }
            AwsAuth::Keys { access_key_id_key, secret_access_key_key } => Ok((credential(p, access_key_id_key)?, credential(p, secret_access_key_key)?, None)),
        }
    }
}

/// What health says instead of an AWS key.
const AWS_INSTEAD: &str = "make it again with role, one of the project's AWS roles (…/aws-roles), assumed for each push";

/// How an Azure sync signs in: a client secret stored in roll (`client_secret_key`), or, with
/// none, a federated credential on the app registration that trusts roll's issuer for the sync's
/// own subject.
pub(super) fn azure_auth(kind: &str, tenant: &str, client_id: &str, secret: Option<String>, scope: String) -> Result<std::result::Result<String, roll_secrets::clouds::Account>> {
    match secret {
        Some(k) => Ok(Ok(key_field(kind, "client_secret_key", Some(k))?)),
        None => {
            let account = roll_secrets::clouds::Account::Azure { tenant: tenant.into(), client_id: client_id.into(), scope };
            account.check().map_err(|_| bad(format!("a {kind} target without client_secret_key signs in with a federated credential: tenant_id is the tenant's id or domain and client_id the app registration's (a GUID)")))?;
            Ok(Err(account))
        }
    }
}

/// What health says instead of an Azure client secret.
pub(super) const AZURE_INSTEAD: &str = "make it again without client_secret_key, after adding a federated credential for roll's issuer to the app registration";

/// An Entra access token for `scope`: the federated one roll-secrets got for this push when the
/// target keeps no secret (`secret_key` `None`), else client credentials with the stored secret
/// at `login` (Microsoft's sign-in).
#[allow(clippy::too_many_arguments)]
pub(super) async fn azure_token(h: &Http, client: &reqwest::Client, login: &str, p: &Push<'_>, tenant: &str, client_id: &str, secret_key: Option<&str>, scope: &str, what: &str) -> Result<zeroize::Zeroizing<String>> {
    let Some(key) = secret_key else {
        return p.cloud_token.map(|t| zeroize::Zeroizing::new(t.expose().to_string())).ok_or_else(|| bad(format!("{what}: a federated sync signs in with roll's issuer")));
    };
    let secret = credential(p, key)?;
    let form = zeroize::Zeroizing::new(format!(
        "grant_type=client_credentials&client_id={}&client_secret={}&scope={}",
        urlencoding::encode(client_id),
        urlencoding::encode(secret),
        urlencoding::encode(scope)
    ));
    let req = client.post(format!("{login}/{tenant}/oauth2/v2.0/token")).header("content-type", "application/x-www-form-urlencoded").body(form.to_string());
    let (status, v) = h.send(req, what).await?;
    match v["access_token"].as_str() {
        Some(tok) if status.is_success() => Ok(zeroize::Zeroizing::new(tok.to_string())),
        _ => Err(Error::Link(format!("{what}: signing in: {status} {}", v["error"].as_str().unwrap_or_default()))),
    }
}

/// Whether a lookup of `name` found it: a 2xx is there, a 404 isn't, anything else stops the push
/// (whether it's roll's must be known before anything is written). For [`Push::writable`].
fn found(status: reqwest::StatusCode, what: &str, name: &str) -> Result<bool> {
    match status {
        s if s.is_success() => Ok(true),
        reqwest::StatusCode::NOT_FOUND => Ok(false),
        s => Err(Error::Link(format!("{what}: looking up {name}: {s}"))),
    }
}

/// The names of `listed` among the changed names this sync didn't make ([`Push::unowned`]).
fn listed_there<'a>(p: &Push<'_>, listed: impl IntoIterator<Item = &'a str>) -> std::collections::BTreeSet<String> {
    let unowned = p.unowned();
    listed.into_iter().filter(|k| unowned.iter().any(|n| n.as_str() == *k)).map(String::from).collect()
}

/// Why a platform that takes environment variables won't take `name`: `[A-Za-z_][A-Za-z0-9_]*`,
/// 255 characters at most (a template's `.`, `-` and `/` aren't one).
fn env_var_name(kind: &str, name: &str) -> Option<String> {
    let mut chars = name.chars();
    let ok = name.len() <= 255 && chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    (!ok).then(|| format!("{name} can't be a {kind} variable's name ([A-Za-z_][A-Za-z0-9_]*, 255 at most): change the template, or leave the key out with keys"))
}

/// A value over `max` bytes, named.
fn too_long(p: &Push<'_>, max: usize, what: &str) -> Result<()> {
    match p.changed.iter().find(|n| p.values.get(*n).is_some_and(|v| v.expose().len() > max)) {
        Some(n) => Err(bad(format!("{n} is longer than {what}"))),
        None => Ok(()),
    }
}

// ── vercel ──

struct VercelTarget {
    project: String,
    team: Option<String>,
    targets: Vec<String>,
    token_key: String,
    /// Which names go as Vercel's `sensitive` type (a value no one reads back, production and
    /// preview only): `credentials` (the default: names that say they're one), `all` or `none`.
    sensitive: String,
}

impl VercelTarget {
    /// The type `name` goes as: `sensitive` where Vercel takes it (no development target) and the
    /// sync's `sensitive` says so, else `encrypted`.
    fn kind_of(&self, name: &str) -> &'static str {
        let takes = !self.targets.iter().any(|t| t == "development");
        match self.sensitive.as_str() {
            "all" if takes => "sensitive",
            "credentials" if takes && roll_secrets::syncs::credential_name(name) => "sensitive",
            _ => "encrypted",
        }
    }
}

pub(super) struct Vercel(pub(super) Http);

impl Vercel {
    fn target(&self, t: &Json) -> Result<VercelTarget> {
        // `target` is a list, or a comma-separated string (the dashboard's form); the rest are
        // strings.
        let mut rest = t.clone();
        let targets = rest.as_object_mut().and_then(|m| m.remove("target"));
        let [project, team, token_key, sensitive] = target("vercel", &rest, [("project", true), ("team", false), ("token_key", true), ("sensitive", false)])?;
        let project = project.unwrap_or_default();
        if !ident(&project, 100, "-_.") || team.as_ref().is_some_and(|t| !ident(t, 100, "-_")) {
            return Err(bad("project is a Vercel project's id or name, team a team's id"));
        }
        let mut targets: Vec<String> = match targets {
            Some(Json::Array(a)) => a.into_iter().map(|v| v.as_str().map(|s| s.trim().to_string())).collect::<Option<_>>().unwrap_or_default(),
            Some(Json::String(s)) => s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
            _ => vec![],
        };
        targets.sort();
        targets.dedup();
        if targets.is_empty() || targets.iter().any(|t| !["development", "preview", "production"].contains(&t.as_str())) {
            return Err(bad("target lists production, preview and/or development"));
        }
        let sensitive = sensitive.unwrap_or_else(|| "credentials".into());
        if !["credentials", "all", "none"].contains(&sensitive.as_str()) {
            return Err(bad("sensitive is credentials (the default: keys named like one), all or none"));
        }
        if sensitive == "all" && targets.iter().any(|t| t == "development") {
            return Err(bad("Vercel keeps sensitive variables for production and preview only: leave development out of target, or set sensitive to credentials or none"));
        }
        Ok(VercelTarget { project, team, targets, token_key: key_field("vercel", "token_key", token_key)?, sensitive })
    }
}

impl SyncTarget for Vercel {
    fn kind(&self) -> &str {
        "vercel"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("vercel", name)
    }
    fn label(&self) -> &str {
        "Vercel environment variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project", label: "Vercel project (id or name)", required: true, placeholder: "shop-web" },
            SyncField { name: "team", label: "Team id (optional)", required: false, placeholder: "team_…" },
            SyncField { name: "target", label: "Vercel environments", required: true, placeholder: "production, preview" },
            SyncField { name: "token_key", label: "Key holding the Vercel token", required: true, placeholder: "VERCEL_TOKEN" },
            SyncField { name: "sensitive", label: "Sensitive type (credentials, all or none)", required: false, placeholder: "credentials" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        let token = credential(p, &t.token_key)?;
        too_long(p, 64 * 1024, "Vercel's 64 KB")?;
        let what = format!("vercel {}", t.project);
        let project = urlencoding::encode(&t.project);
        let env = format!("{}/v10/projects/{project}/env", self.0.vercel);
        // `?teamId=…` (checked: an identifier) and anything after it.
        let query = |extra: &[&str]| {
            let parts: Vec<String> = t.team.iter().map(|id| format!("teamId={id}")).chain(extra.iter().map(|e| e.to_string())).collect();
            if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) }
        };
        let code = |v: &Json| v["error"]["code"].as_str().unwrap_or_default().to_string();
        block_on(async {
            // The project's variables: a name this sync didn't make that already serves one of its
            // environments is the team's (never upserted over), and deleting takes an id.
            let delete = p.deletable();
            let mut listed = vec![];
            if !p.unowned().is_empty() || !delete.is_empty() {
                let (status, v) = self.0.send(self.0.client.get(format!("{env}{}", query(&[]))).bearer_auth(token), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: listing: {status} {}", code(&v))));
                }
                listed = v["envs"].as_array().cloned().unwrap_or_default();
            }
            let serves = |var: &Json, any: bool| {
                let mine = |x: &Json| x.as_str().is_some_and(|x| t.targets.iter().any(|y| y == x));
                var["target"].as_array().is_some_and(|ts| if any { ts.iter().any(mine) } else { ts.iter().all(mine) })
            };
            let there = listed_there(p, listed.iter().filter(|var| serves(var, true)).filter_map(|var| var["key"].as_str()));
            let write = p.writable(&there, &what);
            for names in write.chunks(50) {
                let body: Vec<Json> = names
                    .iter()
                    .filter_map(|n| p.values.get(*n).map(|v| json!({ "key": n, "value": v.expose(), "type": t.kind_of(n), "target": t.targets })))
                    .collect();
                let req = self.0.client.post(format!("{env}{}", query(&["upsert=true"]))).bearer_auth(token).json(&body);
                let (status, v) = self.0.send(req, &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {status} {}", code(&v))));
                }
                names.iter().for_each(|n| p.owned.made(n));
            }
            // Only variables of this sync's environments go: one that also serves another
            // environment is the team's own.
            for var in &listed {
                let (Some(id), Some(key)) = (var["id"].as_str(), var["key"].as_str()) else { continue };
                if !serves(var, false) || !delete.iter().any(|r| r.as_str() == key) {
                    continue;
                }
                let url = format!("{}/v9/projects/{project}/env/{}{}", self.0.vercel, urlencoding::encode(id), query(&[]));
                let (status, v) = self.0.send(self.0.client.delete(url).bearer_auth(token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {key}: {status} {}", code(&v))));
                }
            }
            delete.iter().for_each(|n| p.owned.deleted(n));
            Ok(())
        })
    }
}

// ── cloudflare ──

pub(super) struct Cloudflare(pub(super) Http);

impl Cloudflare {
    /// (account, script, token_key)
    fn target(&self, t: &Json) -> Result<(String, String, String)> {
        let [account, script, token_key] = target("cloudflare", t, [("account", true), ("script", true), ("token_key", true)])?;
        let (account, script) = (account.unwrap_or_default(), script.unwrap_or_default());
        if !ident(&account, 64, "") || !ident(&script, 64, "-_") {
            return Err(bad("account is a Cloudflare account id, script a Worker's name"));
        }
        Ok((account, script, key_field("cloudflare", "token_key", token_key)?))
    }
}

/// Cloudflare's error codes, without their messages.
pub(super) fn cf_codes(v: &Json) -> String {
    v["errors"].as_array().into_iter().flatten().filter_map(|e| e["code"].as_i64()).map(|c| c.to_string()).collect::<Vec<_>>().join(",")
}

impl SyncTarget for Cloudflare {
    fn kind(&self) -> &str {
        "cloudflare"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("cloudflare", name)
    }
    fn label(&self) -> &str {
        "Cloudflare Workers secrets"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "account", label: "Account id", required: true, placeholder: "023e105f4ecef8ad9ca31a8372d0c353" },
            SyncField { name: "script", label: "Worker", required: true, placeholder: "shop-api" },
            SyncField { name: "token_key", label: "Key holding the API token", required: true, placeholder: "CLOUDFLARE_API_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (account, script, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        too_long(p, 5 * 1024, "a Worker secret's 5 KB")?;
        let what = format!("cloudflare {script}");
        let base = format!("{}/client/v4/accounts/{account}/workers/scripts/{script}/secrets", self.0.cloudflare);
        block_on(async {
            // The Worker's secrets by name, when a name this sync didn't make is to be written.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let (status, body) = self.0.send(self.0.client.get(&base).bearer_auth(token), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: listing secrets: {status} {}", cf_codes(&body))));
                }
                there = listed_there(p, body["result"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str()));
            }
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                let req = self.0.client.put(&base).bearer_auth(token).json(&json!({ "name": name, "text": v.expose(), "type": "secret_text" }));
                let (status, body) = self.0.send(req, &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status} {}", cf_codes(&body))));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let req = self.0.client.delete(format!("{base}/{}", urlencoding::encode(name))).bearer_auth(token);
                let (status, body) = self.0.send(req, &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status} {}", cf_codes(&body))));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── kubernetes ──

/// The label that marks a Secret roll writes: it never replaces one without it.
const K8S_OWNER: (&str, &str) = ("app.kubernetes.io/managed-by", "roll-secrets");
/// The label naming the sync whose Secret it is ([`Push::mark`]).
const K8S_SYNC: &str = "roll.sh/sync";
/// A Secret's largest size (Kubernetes' limit).
const K8S_MAX: usize = 1 << 20;

/// One Secret in a cluster: its data is exactly the synced keys.
pub(super) struct Kubernetes {
    pub(super) allow_private: bool,
}

struct K8sTarget {
    server: url::Url,
    namespace: String,
    secret: String,
    token_key: String,
    ca_key: Option<String>,
}

/// A DNS-1123 name (namespaces up to 63 characters, Secrets up to 253).
fn dns_name(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.') && !s.starts_with(['-', '.']) && !s.ends_with(['-', '.'])
}

impl Kubernetes {
    fn target(&self, t: &Json) -> Result<K8sTarget> {
        let [server, namespace, secret, token_key, ca_key] = target("kubernetes", t, [("server", true), ("namespace", true), ("secret", true), ("token_key", true), ("ca_key", false)])?;
        let server = super::Hooks::new(self.allow_private).url(&server.unwrap_or_default()).map_err(|_| bad("server is the cluster's public https:// API server URL"))?;
        let (namespace, secret) = (namespace.unwrap_or_default(), secret.unwrap_or_default());
        if !dns_name(&namespace, 63) || !dns_name(&secret, 253) {
            return Err(bad("namespace and secret are Kubernetes names (lowercase letters, digits, - and .)"));
        }
        let ca_key = ca_key.map(|k| key_field("kubernetes", "ca_key", Some(k))).transpose()?;
        Ok(K8sTarget { server, namespace, secret, token_key: key_field("kubernetes", "token_key", token_key)?, ca_key })
    }

    /// A client for this cluster: its own CA when given, `PublicOnly` unless private addresses are
    /// allowed, no redirects.
    fn client(&self, ca: Option<&str>) -> Result<reqwest::Client> {
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(20)).connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-sync");
        if let Some(pem) = ca {
            b = b.add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| bad("the cluster CA isn't a PEM certificate"))?);
        }
        if !self.allow_private {
            b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
        }
        b.build().map_err(|e| Error::Internal(e.to_string()))
    }
}

/// Kubernetes' `Status` reason, without its message.
fn k8s_reason(v: &Json) -> String {
    v["reason"].as_str().unwrap_or_default().to_string()
}

impl SyncTarget for Kubernetes {
    fn kind(&self) -> &str {
        "kubernetes"
    }
    /// A Secret's data keys are `[-._A-Za-z0-9]`, 253 at most.
    fn refuses(&self, name: &str) -> Option<String> {
        (!ident(name, 253, "-._")).then(|| format!("{name} can't be a Kubernetes Secret's key (letters, digits, -, _ and .): change the template, or leave the key out with keys"))
    }
    fn label(&self) -> &str {
        "Kubernetes Secret"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "server", label: "API server", required: true, placeholder: "https://ABC123.gr7.eu-west-1.eks.amazonaws.com" },
            SyncField { name: "namespace", label: "Namespace", required: true, placeholder: "shop" },
            SyncField { name: "secret", label: "Secret", required: true, placeholder: "shop-env" },
            SyncField { name: "token_key", label: "Key holding a service account token", required: true, placeholder: "KUBE_TOKEN" },
            SyncField { name: "ca_key", label: "Key holding the cluster CA (PEM)", required: false, placeholder: "KUBE_CA" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key", "ca_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        use base64::Engine as _;
        let k = self.target(t)?;
        let token = credential(p, &k.token_key)?;
        let ca = k.ca_key.as_deref().map(|key| credential(p, key)).transpose()?;
        if p.values.iter().map(|(n, v)| n.len() + v.expose().len() * 4 / 3 + 4).sum::<usize>() > K8S_MAX {
            return Err(bad("the synced values are over a Secret's 1 MiB"));
        }
        let client = self.client(ca)?;
        let http = Http { client: client.clone(), vercel: String::new(), cloudflare: String::new(), ssm: None, render: String::new(), netlify: String::new(), fly: String::new(), railway: String::new(), heroku: String::new(), google: String::new(), google_token: String::new(), azure_login: String::new(), azure_vault: None, azure_devops: String::new(), guarded: client.clone(), circleci: String::new(), bitbucket: String::new(), terraform: String::new(), digitalocean: String::new() };
        let what = format!("kubernetes {}/{}", k.namespace, k.secret);
        let base = format!("{}/api/v1/namespaces/{}/secrets", k.server.as_str().trim_end_matches('/'), k.namespace);
        let data: serde_json::Map<String, Json> = p.values.iter().map(|(n, v)| (n.clone(), json!(base64::engine::general_purpose::STANDARD.encode(v.expose())))).collect();
        let mut secret = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": k.secret, "namespace": k.namespace, "labels": { K8S_OWNER.0: K8S_OWNER.1, K8S_SYNC: p.mark }, "annotations": { "roll.sh/project": p.project, "roll.sh/environment": p.environment, "roll.sh/path": p.path } },
            "type": "Opaque",
            "data": data,
        });
        block_on(async {
            let (status, now) = http.send(client.get(format!("{base}/{}", k.secret)).bearer_auth(token), &what).await?;
            let (req, verb) = if status == reqwest::StatusCode::NOT_FOUND {
                (client.post(&base), "creating")
            } else if status.is_success() {
                // Only a Secret this sync made: never someone's own, or another sync's, of that name.
                let labels = &now["metadata"]["labels"];
                if let Err(why) = p.claims(labels[K8S_OWNER.0] == K8S_OWNER.1, labels[K8S_SYNC].as_str()) {
                    return Err(bad(format!("{what} {why}: pick another name")));
                }
                secret["metadata"]["resourceVersion"] = now["metadata"]["resourceVersion"].clone();
                (client.put(format!("{base}/{}", k.secret)), "replacing")
            } else {
                return Err(Error::Link(format!("{what}: reading it: {status} {}", k8s_reason(&now))));
            };
            let (status, body) = http.send(req.bearer_auth(token).json(&secret), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: {verb} it: {status} {}", k8s_reason(&body))));
            }
            Ok(())
        })
    }
}

// ── render ──

/// A Render service's own environment variables (not a linked environment group's).
pub(super) struct Render(pub(super) Http);

impl Render {
    /// (service, token_key)
    fn target(&self, t: &Json) -> Result<(String, String)> {
        let [service, token_key] = target("render", t, [("service", true), ("token_key", true)])?;
        let service = service.unwrap_or_default();
        if !ident(&service, 64, "-") {
            return Err(bad("service is a Render service's id (srv-…)"));
        }
        Ok((service, key_field("render", "token_key", token_key)?))
    }
}

impl SyncTarget for Render {
    fn kind(&self) -> &str {
        "render"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("render", name)
    }
    fn label(&self) -> &str {
        "Render environment variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "service", label: "Service id", required: true, placeholder: "srv-d0abc123" },
            SyncField { name: "token_key", label: "Key holding an API key", required: true, placeholder: "RENDER_API_KEY" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (service, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("render {service}");
        let base = format!("{}/v1/services/{service}/env-vars", self.0.render);
        block_on(async {
            let mut there = std::collections::BTreeSet::new();
            for name in p.unowned() {
                let (status, _) = self.0.send(self.0.client.get(format!("{base}/{}", urlencoding::encode(name))).bearer_auth(token), &what).await?;
                if found(status, &what, name)? {
                    there.insert(name.clone());
                }
            }
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                let req = self.0.client.put(format!("{base}/{}", urlencoding::encode(name))).bearer_auth(token).json(&json!({ "value": v.expose() }));
                let (status, _) = self.0.send(req, &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let (status, _) = self.0.send(self.0.client.delete(format!("{base}/{}", urlencoding::encode(name))).bearer_auth(token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── heroku ──

/// A Heroku app's config vars: one `PATCH` sets the changed ones and removes the rest (`null`).
pub(super) struct Heroku(pub(super) Http);

impl Heroku {
    /// (app, token_key)
    fn target(&self, t: &Json) -> Result<(String, String)> {
        let [app, token_key] = target("heroku", t, [("app", true), ("token_key", true)])?;
        let app = app.unwrap_or_default();
        if !ident(&app, 64, "-") || app.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(bad("app is a Heroku app's name or id"));
        }
        Ok((app, key_field("heroku", "token_key", token_key)?))
    }
}

impl SyncTarget for Heroku {
    fn kind(&self) -> &str {
        "heroku"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("heroku", name)
    }
    fn label(&self) -> &str {
        "Heroku config vars"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "app", label: "App name", required: true, placeholder: "shop-web" },
            SyncField { name: "token_key", label: "Key holding an API key", required: true, placeholder: "HEROKU_API_KEY" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (app, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("heroku {app}");
        let url = format!("{}/apps/{app}/config-vars", self.0.heroku);
        let heroku = |r: reqwest::RequestBuilder| r.bearer_auth(token).header("accept", "application/vnd.heroku+json; version=3");
        block_on(async {
            // The app's config vars by name (their values are dropped unread), when a name this
            // sync didn't make is to be set.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let (status, v) = self.0.send(heroku(self.0.client.get(&url)), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: listing config vars: {status} {}", v["id"].as_str().unwrap_or_default())));
                }
                there = listed_there(p, v.as_object().into_iter().flat_map(|o| o.keys().map(String::as_str)));
            }
            let (write, delete) = (p.writable(&there, &what), p.deletable());
            let mut vars = serde_json::Map::new();
            for name in &write {
                if let Some(v) = p.values.get(*name) {
                    vars.insert((*name).clone(), json!(v.expose()));
                }
            }
            for name in &delete {
                vars.insert((*name).clone(), Json::Null);
            }
            if vars.is_empty() {
                return Ok(());
            }
            // Heroku's `id` (`unauthorized`, `not_found`), never the answer, which echoes the vars.
            let (status, v) = self.0.send(heroku(self.0.client.patch(&url)).json(&Json::Object(vars)), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: {status} {}", v["id"].as_str().unwrap_or_default())));
            }
            write.iter().for_each(|n| p.owned.made(n));
            delete.iter().for_each(|n| p.owned.deleted(n));
            Ok(())
        })
    }
}

// ── google-secret-manager ──

/// One Google Secret Manager secret per key (`<prefix><KEY>`), each change a new version. Secrets
/// roll creates carry the label `managed-by=roll-secrets`; only those are written or deleted.
pub(super) struct GoogleSecrets(pub(super) Http);

struct GsmTarget {
    project: String,
    prefix: String,
    /// The key holding a service account's JSON key, or (`Err`) workload identity federation.
    auth: std::result::Result<String, roll_secrets::clouds::Account>,
}

const GSM_LABEL: (&str, &str) = ("managed-by", "roll-secrets");

impl GoogleSecrets {
    fn target(&self, t: &Json) -> Result<GsmTarget> {
        let fields = [("project", true), ("prefix", false), ("service_account_key", false), ("workload_identity_provider", false), ("service_account_email", false)];
        let [project, prefix, key_key, provider, email] = target("google-secret-manager", t, fields)?;
        let project = project.unwrap_or_default();
        if !ident(&project, 64, "-") || project.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(bad("project is a Google Cloud project id"));
        }
        let prefix = prefix.unwrap_or_default();
        if prefix.len() > 100 || !prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(bad("prefix is letters, digits, _ and - (shop_production_)"));
        }
        let auth = match (key_key, provider, email) {
            (Some(k), None, None) => Ok(key_field("google-secret-manager", "service_account_key", Some(k))?),
            (None, Some(provider), Some(email)) => {
                // `projects/…` as Google's own tools write it, or the full `//iam.googleapis.com/projects/…`.
                let audience = if provider.starts_with("projects/") { format!("//iam.googleapis.com/{provider}") } else { provider };
                let account = roll_secrets::clouds::Account::Gcp { audience, service_account: email };
                account.check().map_err(|_| {
                    bad("workload_identity_provider is projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>, and service_account_email name@project.iam.gserviceaccount.com")
                })?;
                Err(account)
            }
            _ => return Err(bad("a google-secret-manager target signs in with service_account_key, or with workload_identity_provider and service_account_email (no key kept), not both")),
        };
        Ok(GsmTarget { project, prefix, auth })
    }

    /// An access token for the service account in `key` (its JSON key file), from Google's token
    /// endpoint (never the one the file names): a JWT signed RS256 with its private key.
    async fn token(&self, key: &str, what: &str) -> Result<String> {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let k: Json = serde_json::from_str(key).map_err(|_| bad("the service account key isn't a JSON key file"))?;
        let (email, pem) = (k["client_email"].as_str().unwrap_or_default(), k["private_key"].as_str().unwrap_or_default());
        if email.is_empty() || pem.is_empty() {
            return Err(bad("the service account key has no client_email or private_key"));
        }
        let der = base64::engine::general_purpose::STANDARD
            .decode(pem.lines().filter(|l| !l.starts_with("-----")).collect::<String>())
            .map_err(|_| bad("the service account's private_key isn't PEM"))?;
        let pair = roll_crypto::ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| bad("the service account's private_key isn't an RSA PKCS#8 key"))?;
        let now = chrono::Utc::now().timestamp();
        let claims = json!({ "iss": email, "scope": "https://www.googleapis.com/auth/cloud-platform", "aud": self.0.google_token, "iat": now, "exp": now + 3600 });
        let signing = format!("{}.{}", b64.encode(br#"{"alg":"RS256","typ":"JWT"}"#), b64.encode(claims.to_string()));
        let mut sig = vec![0; roll_crypto::ring::rsa_modulus_len(&pair)];
        pair.sign(&roll_crypto::ring::signature::RSA_PKCS1_SHA256, &roll_crypto::ring::rand::SystemRandom::new(), signing.as_bytes(), &mut sig).map_err(|_| Error::Internal("signing the token request failed".into()))?;
        let jwt = format!("{signing}.{}", b64.encode(sig));
        let form = format!("grant_type={}&assertion={jwt}", urlencoding::encode("urn:ietf:params:oauth:grant-type:jwt-bearer"));
        let req = self.0.client.post(&self.0.google_token).header("content-type", "application/x-www-form-urlencoded").body(form);
        let (status, v) = self.0.send(req, what).await?;
        match v["access_token"].as_str() {
            Some(t) if status.is_success() => Ok(t.to_string()),
            _ => Err(Error::Link(format!("{what}: the token request: {status} {}", v["error"].as_str().unwrap_or_default()))),
        }
    }
}

impl SyncTarget for GoogleSecrets {
    fn kind(&self) -> &str {
        "google-secret-manager"
    }
    fn label(&self) -> &str {
        "Google Secret Manager"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project", label: "Google Cloud project", required: true, placeholder: "shop-prod" },
            SyncField { name: "prefix", label: "Secret name prefix (optional)", required: false, placeholder: "shop_production_" },
            SyncField { name: "workload_identity_provider", label: "Workload identity provider trusting roll's issuer", required: false, placeholder: "projects/123456789/locations/global/workloadIdentityPools/roll/providers/roll" },
            SyncField { name: "service_account_email", label: "Service account it impersonates", required: false, placeholder: "roll-sync@shop-prod.iam.gserviceaccount.com" },
            SyncField { name: "service_account_key", label: "Or: key holding a service account's JSON key", required: false, placeholder: "GCP_SYNC_KEY" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["service_account_key"])
    }
    /// Secret Manager's ids are `[A-Za-z0-9_-]`, 255 at most.
    fn refuses(&self, name: &str) -> Option<String> {
        (!ident(name, 255, "_-")).then(|| format!("{name} can't be a Secret Manager secret's id (letters, digits, _ and -): change the template, or leave the key out with keys"))
    }
    fn federation(&self, t: &Json) -> Option<roll_secrets::clouds::Account> {
        self.target(t).ok()?.auth.err()
    }
    fn stored_cloud_key(&self, t: &Json) -> Option<&'static str> {
        self.target(t).ok()?.auth.ok().map(|_| "make it again with workload_identity_provider and service_account_email, a workload identity pool provider that trusts roll's issuer")
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        use base64::Engine as _;
        let t = self.target(t)?;
        let key = t.auth.as_ref().ok().map(|k| credential(p, k)).transpose()?;
        too_long(p, 65_536, "Secret Manager's 64 KiB")?;
        let what = format!("google-secret-manager {}", t.project);
        let base = format!("{}/v1/projects/{}/secrets", self.0.google, t.project);
        // Google's `error.status` (`NOT_FOUND`, `PERMISSION_DENIED`), never the answer.
        let status_of = |v: &Json| v["error"]["status"].as_str().unwrap_or_default().to_string();
        block_on(async {
            let token = match key {
                Some(key) => self.token(key, &what).await?,
                None => p.cloud_token.ok_or_else(|| bad(format!("{what}: a federated sync signs in with roll's issuer")))?.expose().to_string(),
            };
            let ours = |v: &Json| p.claims(v["labels"][GSM_LABEL.0] == GSM_LABEL.1, v["labels"][SYNC_MARK].as_str());
            for name in p.changed {
                let Some(v) = p.values.get(name) else { continue };
                let id = format!("{}{name}", t.prefix);
                let at = urlencoding::encode(&id);
                let (status, got) = self.0.send(self.0.client.get(format!("{base}/{at}")).bearer_auth(&token), &what).await?;
                // Someone else's (or another sync's): left alone, the rest still push.
                if status.is_success()
                    && let Err(why) = ours(&got)
                {
                    p.owned.refuse(name, format!("{id} {why}"));
                    continue;
                }
                if status == reqwest::StatusCode::NOT_FOUND {
                    let body = json!({ "replication": { "automatic": {} }, "labels": { GSM_LABEL.0: GSM_LABEL.1, SYNC_MARK: p.mark } });
                    let (status, got) = self.0.send(self.0.client.post(format!("{base}?secretId={at}")).bearer_auth(&token).json(&body), &what).await?;
                    if !status.is_success() {
                        return Err(Error::Link(format!("{what}: creating {id}: {status} {}", status_of(&got))));
                    }
                } else if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {id}: {status} {}", status_of(&got))));
                }
                let payload = json!({ "payload": { "data": base64::engine::general_purpose::STANDARD.encode(v.expose()) } });
                let (status, got) = self.0.send(self.0.client.post(format!("{base}/{at}:addVersion")).bearer_auth(&token).json(&payload), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {id}: {status} {}", status_of(&got))));
                }
            }
            for name in p.removed {
                let id = format!("{}{name}", t.prefix);
                let at = urlencoding::encode(&id);
                let (status, got) = self.0.send(self.0.client.get(format!("{base}/{at}")).bearer_auth(&token), &what).await?;
                // Gone already, or someone else's: nothing of roll's to delete. Unknown: stop.
                if status == reqwest::StatusCode::NOT_FOUND || (status.is_success() && ours(&got).is_err()) {
                    continue;
                }
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: reading {id}: {status} {}", status_of(&got))));
                }
                let (status, got) = self.0.send(self.0.client.delete(format!("{base}/{at}")).bearer_auth(&token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {id}: {status} {}", status_of(&got))));
                }
            }
            Ok(())
        })
    }
}

// ── azure-key-vault ──

/// One Azure Key Vault secret per key (`_` becomes `-`: the only characters Key Vault names allow
/// are letters, digits and `-`, and roll's keys never hold a `-`). Secrets roll creates carry the
/// tag `managed-by=roll-secrets`; only those are written or deleted.
pub(super) struct AzureKeyVault(pub(super) Http);

struct AkvTarget {
    vault: String,
    tenant: String,
    client_id: String,
    /// The key holding the client secret, or (`Err`) a federated credential.
    auth: std::result::Result<String, roll_secrets::clouds::Account>,
}

/// The scope of an Entra token for Key Vault.
const AKV_SCOPE: &str = "https://vault.azure.net/.default";

const AKV_API: &str = "api-version=7.4";

impl AzureKeyVault {
    fn target(&self, t: &Json) -> Result<AkvTarget> {
        let [vault, tenant, client, secret] = target("azure-key-vault", t, [("vault", true), ("tenant_id", true), ("client_id", true), ("client_secret_key", false)])?;
        let vault = vault.unwrap_or_default();
        if !(3..=24).contains(&vault.len()) || !ident(&vault, 24, "-") {
            return Err(bad("vault is a Key Vault's name (3–24 letters, digits and -)"));
        }
        let tenant = tenant.unwrap_or_default();
        if !ident(&tenant, 64, "-.") {
            return Err(bad("tenant_id is a Microsoft Entra tenant's id or domain"));
        }
        let client_id = client.unwrap_or_default();
        if !ident(&client_id, 64, "-") {
            return Err(bad("client_id is an app registration's client id"));
        }
        let auth = azure_auth("azure-key-vault", &tenant, &client_id, secret, AKV_SCOPE.into())?;
        Ok(AkvTarget { vault, tenant, client_id, auth })
    }
}

/// A name as Key Vault holds it: `_` as `-`.
fn akv_name(name: &str) -> String {
    name.replace('_', "-")
}

impl SyncTarget for AzureKeyVault {
    fn kind(&self) -> &str {
        "azure-key-vault"
    }
    fn label(&self) -> &str {
        "Azure Key Vault"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "vault", label: "Vault name", required: true, placeholder: "shop-prod" },
            SyncField { name: "tenant_id", label: "Tenant id", required: true, placeholder: "contoso.onmicrosoft.com" },
            SyncField { name: "client_id", label: "App registration's client id", required: true, placeholder: "00000000-0000-0000-0000-000000000000" },
            SyncField { name: "client_secret_key", label: "Key holding its client secret (none: a federated credential)", required: false, placeholder: "AZURE_SYNC_CLIENT_SECRET" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["client_secret_key"])
    }
    fn federation(&self, t: &Json) -> Option<roll_secrets::clouds::Account> {
        self.target(t).ok()?.auth.err()
    }
    fn stored_cloud_key(&self, t: &Json) -> Option<&'static str> {
        self.target(t).ok()?.auth.ok().map(|_| AZURE_INSTEAD)
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    /// Key Vault's names are `[0-9A-Za-z-]`, 127 at most, once `_` is `-`.
    fn refuses(&self, name: &str) -> Option<String> {
        (!ident(&akv_name(name), 127, "-")).then(|| format!("{name} can't be a Key Vault secret's name (letters, digits and -, with _ as -): change the template, or leave the key out with keys"))
    }
    /// Key Vault ignores case, and `_` is `-` there: `db_url`, `DB_URL` and `DB-URL` are one secret.
    fn fold(&self, name: &str) -> String {
        akv_name(name).to_ascii_lowercase()
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        too_long(p, 25_000, "Key Vault's 25 KB")?;
        let what = format!("azure-key-vault {}", t.vault);
        let vault = self.0.azure_vault.clone().unwrap_or_else(|| format!("https://{}.vault.azure.net", t.vault));
        let url = |name: &str, rest: &str| format!("{vault}{rest}/{}?{AKV_API}", urlencoding::encode(&akv_name(name)));
        // Key Vault's `error.code` (`SecretNotFound`, `Forbidden`), never the answer.
        let code_of = |v: &Json| v["error"]["code"].as_str().unwrap_or_default().to_string();
        block_on(async {
            let token = azure_token(&self.0, &self.0.client, &self.0.azure_login, p, &t.tenant, &t.client_id, t.auth.as_ref().ok().map(String::as_str), AKV_SCOPE, &what).await?;
            let token = token.as_str();
            let ours = |v: &Json| p.claims(v["tags"]["managed-by"] == "roll-secrets", v["tags"][SYNC_MARK].as_str());
            for name in p.changed {
                let Some(v) = p.values.get(name) else { continue };
                let (status, got) = self.0.send(self.0.client.get(url(name, "/secrets")).bearer_auth(token), &what).await?;
                // Someone else's (or another sync's): left alone, the rest still push.
                if status.is_success()
                    && let Err(why) = ours(&got)
                {
                    p.owned.refuse(name, format!("{} {why}", akv_name(name)));
                    continue;
                }
                // Whether it's roll's must be known before writing: a refused read stops here.
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: reading {name}: {status} {}", code_of(&got))));
                }
                let body = json!({ "value": v.expose(), "tags": { "managed-by": "roll-secrets", SYNC_MARK: p.mark }, "contentType": "roll-secrets" });
                let mut put = self.0.send(self.0.client.put(url(name, "/secrets")).bearer_auth(token).json(&body), &what).await?;
                // Deleted before, and kept by the vault's soft delete: recover it only if it was roll's.
                if put.0 == reqwest::StatusCode::CONFLICT && code_of(&put.1) == "Conflict" {
                    let (status, deleted) = self.0.send(self.0.client.get(format!("{vault}/deletedsecrets/{}?{AKV_API}", urlencoding::encode(&akv_name(name)))).bearer_auth(token), &what).await?;
                    if !status.is_success() {
                        return Err(Error::Link(format!("{what}: {name} is soft-deleted and roll can't tell it was its own ({status}): roll never recovers it")));
                    }
                    if let Err(why) = ours(&deleted) {
                        p.owned.refuse(name, format!("{} (soft-deleted) {why}", akv_name(name)));
                        continue;
                    }
                    let (status, got) = self.0.send(self.0.client.post(format!("{vault}/deletedsecrets/{}/recover?{AKV_API}", urlencoding::encode(&akv_name(name)))).bearer_auth(token), &what).await?;
                    if !status.is_success() {
                        return Err(Error::Link(format!("{what}: recovering {name}: {status} {}", code_of(&got))));
                    }
                    put = self.0.send(self.0.client.put(url(name, "/secrets")).bearer_auth(token).json(&body), &what).await?;
                }
                if !put.0.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {} {}", put.0, code_of(&put.1))));
                }
            }
            for name in p.removed {
                let (status, got) = self.0.send(self.0.client.get(url(name, "/secrets")).bearer_auth(token), &what).await?;
                if status == reqwest::StatusCode::NOT_FOUND || (status.is_success() && ours(&got).is_err()) {
                    continue;
                }
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: reading {name}: {status} {}", code_of(&got))));
                }
                let (status, got) = self.0.send(self.0.client.delete(url(name, "/secrets")).bearer_auth(token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status} {}", code_of(&got))));
                }
            }
            Ok(())
        })
    }
}

// ── azure-devops ──

/// An Azure DevOps variable group's variables, all secret. The group is found by name in its
/// project and put back whole (Azure's update replaces the variable set): only the names this sync
/// pushes or removes change, and every other variable goes back as it came (a secret's value comes
/// back `null`, which Azure keeps as it is). Signed in with a PAT, or as a Microsoft Entra service
/// principal (client credentials, as `azure-key-vault`). `dev.azure.com` through the guarded client.
pub(super) struct AzureDevOps(pub(super) Http);

struct AdoTarget {
    organization: String,
    project: String,
    group: String,
    auth: AdoAuth,
}

enum AdoAuth {
    /// The key holding a personal access token.
    Pat(String),
    /// A service principal: tenant, client id, the key holding its client secret.
    Entra { tenant: String, client_id: String, secret_key: String },
}

const ADO_API: &str = "api-version=7.1";
/// Azure DevOps' own resource, the scope an Entra token for it asks for.
const ADO_SCOPE: &str = "499b84ac-1321-427f-aa17-267ca6975798/.default";
/// Prefixes Azure Pipelines keeps for itself: a variable named so never reaches a task or script.
const ADO_RESERVED: &[&str] = &["endpoint", "input", "secret", "path", "securefile"];

impl AzureDevOps {
    fn target(&self, t: &Json) -> Result<AdoTarget> {
        let fields = [("organization", true), ("project", true), ("group", true), ("token_key", false), ("tenant_id", false), ("client_id", false), ("client_secret_key", false)];
        let [organization, project, group, token_key, tenant, client, secret] = target("azure-devops", t, fields)?;
        let organization = organization.unwrap_or_default();
        if !ident(&organization, 50, "-") || organization.starts_with('-') || organization.ends_with('-') {
            return Err(bad("organization is an Azure DevOps organization's name (letters, digits and -, as in dev.azure.com/<organization>)"));
        }
        let project = project.unwrap_or_default();
        if !ident(&project, 64, " -_.") || project.starts_with(['_', '.']) || project.ends_with('.') {
            return Err(bad("project is an Azure DevOps project's name or id (letters, digits, spaces and -_.)"));
        }
        let group = group.unwrap_or_default();
        if group.chars().count() > 128 || group.chars().any(|c| c.is_control() || c == '*') {
            return Err(bad("group is a variable group's name (up to 128 characters, no *)"));
        }
        let auth = match (token_key, tenant, client, secret) {
            (Some(k), None, None, None) => AdoAuth::Pat(key_field("azure-devops", "token_key", Some(k))?),
            (None, Some(tenant), Some(client_id), Some(secret)) => {
                if !ident(&tenant, 64, "-.") {
                    return Err(bad("tenant_id is a Microsoft Entra tenant's id or domain"));
                }
                if !ident(&client_id, 64, "-") {
                    return Err(bad("client_id is an app registration's client id"));
                }
                AdoAuth::Entra { tenant, client_id, secret_key: key_field("azure-devops", "client_secret_key", Some(secret))? }
            }
            _ => return Err(bad("an azure-devops target signs in with token_key (a PAT), or with tenant_id, client_id and client_secret_key (a service principal)")),
        };
        Ok(AdoTarget { organization, project, group, auth })
    }
}

/// A name Azure Pipelines takes for a variable its tasks and scripts see.
fn ado_name(name: &str) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    if !ident(name, 255, "._") || ADO_RESERVED.iter().any(|p| lower.starts_with(p)) {
        return Err(bad(format!("{name} can't be an Azure Pipelines variable's name (endpoint, input, secret, path and securefile are reserved prefixes): leave it out with keys, or set a prefix")));
    }
    Ok(())
}

impl SyncTarget for AzureDevOps {
    fn kind(&self) -> &str {
        "azure-devops"
    }
    fn label(&self) -> &str {
        "Azure DevOps variable group"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "organization", label: "Organization", required: true, placeholder: "acme" },
            SyncField { name: "project", label: "Project", required: true, placeholder: "shop" },
            SyncField { name: "group", label: "Variable group", required: true, placeholder: "shop-production" },
            SyncField { name: "token_key", label: "Key holding a PAT (Variable Groups: read, create & manage)", required: false, placeholder: "AZURE_DEVOPS_PAT" },
            SyncField { name: "tenant_id", label: "Or a service principal: tenant id", required: false, placeholder: "contoso.onmicrosoft.com" },
            SyncField { name: "client_id", label: "Its client id", required: false, placeholder: "00000000-0000-0000-0000-000000000000" },
            SyncField { name: "client_secret_key", label: "Key holding its client secret", required: false, placeholder: "AZURE_DEVOPS_CLIENT_SECRET" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key", "client_secret_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn refuses(&self, name: &str) -> Option<String> {
        ado_name(name).err().map(|e| e.to_string())
    }
    /// A variable group's names ignore case.
    fn fold(&self, name: &str) -> String {
        name.to_ascii_lowercase()
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        for name in p.changed {
            ado_name(name)?;
        }
        let what = format!("azure-devops {}/{}", t.organization, t.project);
        let client = &self.0.guarded;
        // Azure DevOps' `typeKey` (`VariableGroupNotFoundException`), never the answer.
        let code_of = |v: &Json| v["typeKey"].as_str().unwrap_or_default().to_string();
        block_on(async {
            let auth = match &t.auth {
                AdoAuth::Pat(key) => {
                    use base64::Engine as _;
                    let pat = credential(p, key)?;
                    // Zeroed when dropped: it holds the token.
                    zeroize::Zeroizing::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!(":{pat}"))))
                }
                AdoAuth::Entra { tenant, client_id, secret_key } => {
                    let secret = credential(p, secret_key)?;
                    let form = format!("grant_type=client_credentials&client_id={}&client_secret={}&scope={}", urlencoding::encode(client_id), urlencoding::encode(secret), urlencoding::encode(ADO_SCOPE));
                    let login = client.post(format!("{}/{tenant}/oauth2/v2.0/token", self.0.azure_login)).header("content-type", "application/x-www-form-urlencoded").body(form);
                    let (status, v) = self.0.send(login, &what).await?;
                    match v["access_token"].as_str() {
                        Some(tok) if status.is_success() => zeroize::Zeroizing::new(format!("Bearer {tok}")),
                        _ => return Err(Error::Link(format!("{what}: signing in: {status} {}", v["error"].as_str().unwrap_or_default()))),
                    }
                }
            };
            let org = format!("{}/{}", self.0.azure_devops, t.organization);
            let list = format!("{org}/{}/_apis/distributedtask/variablegroups?groupName={}&{ADO_API}", urlencoding::encode(&t.project), urlencoding::encode(&t.group));
            let (status, v) = self.0.send(client.get(list).header("authorization", auth.as_str()), &what).await?;
            // A refused PAT gets a sign-in page (203), not JSON.
            let Some(groups) = v["value"].as_array().filter(|_| status.is_success()) else {
                return Err(Error::Link(format!("{what}: listing variable groups: {status} {}", if v.is_object() { code_of(&v) } else { "(not Azure DevOps' JSON: was the token refused?)".into() })));
            };
            let mut found = groups.iter().filter(|g| g["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&t.group)));
            let (Some(group), None) = (found.next(), found.next()) else {
                return Err(Error::Link(format!("{what}: no variable group named {} (create it in Pipelines → Library first)", t.group)));
            };
            let id = group["id"].as_i64().ok_or_else(|| Error::Link(format!("{what}: {} has no id", t.group)))?;
            if group["type"].as_str().is_some_and(|k| k != "Vsts") {
                return Err(Error::Link(format!("{what}: {} is linked to a Key Vault, whose secrets it shows: sync to the vault instead", t.group)));
            }
            // The update writes the whole group. Azure DevOps never returns a secret variable's
            // value, so one roll doesn't manage can't be written back as it was: a group holding
            // one is refused rather than risk clearing it. Roll's own are always sent with their
            // values (every one, not only what changed), and plain variables go back as they came.
            // A variable of a name this sync didn't make is the team's: left as it came, and the
            // key named under "not synced".
            let current = group["variables"].as_object().cloned().unwrap_or_default();
            let holds = |n: &str| current.keys().any(|k| k.eq_ignore_ascii_case(n));
            for n in p.values.keys().filter(|n| !p.owned.owns(n) && holds(n)) {
                p.owned.refuse(n, format!("a variable of that name exists in {what} {} and roll didn't make it", t.group));
            }
            let send: Vec<&String> = p.values.keys().filter(|n| p.owned.owns(n) || !holds(n)).collect();
            let delete = p.deletable();
            let ours = |k: &str| send.iter().chain(&delete).any(|n| n.eq_ignore_ascii_case(k));
            let foreign: Vec<&str> = current.iter().filter(|(k, v)| !ours(k) && v["isSecret"] == true).map(|(k, _)| k.as_str()).collect();
            if !foreign.is_empty() {
                return Err(Error::Link(format!(
                    "{what}: {} holds secret variables roll doesn't manage ({}): Azure DevOps never returns a secret's value, so writing the group back could clear them; give the sync a group of its own",
                    t.group,
                    foreign.join(", ")
                )));
            }
            let mut variables: serde_json::Map<String, Json> = current.clone().into_iter().filter(|(k, _)| !ours(k)).collect();
            for name in &send {
                variables.insert((*name).clone(), json!({ "value": p.values[*name].expose(), "isSecret": true }));
            }
            let mut body = json!({
                "name": group["name"], "description": group["description"], "type": "Vsts", "variables": variables,
                "variableGroupProjectReferences": group["variableGroupProjectReferences"],
            });
            if !group["providerData"].is_null() {
                body["providerData"] = group["providerData"].clone();
            }
            let put = client.put(format!("{org}/_apis/distributedtask/variablegroups/{id}?{ADO_API}")).header("authorization", auth.as_str()).json(&body);
            let (status, v) = self.0.send(put, &what).await?;
            if !status.is_success() || v["id"].as_i64() != Some(id) {
                return Err(Error::Link(format!("{what}: updating {}: {status} {}", t.group, code_of(&v))));
            }
            send.iter().for_each(|n| p.owned.made(n));
            delete.iter().for_each(|n| p.owned.deleted(n));
            Ok(())
        })
    }
}

// ── circleci ──

/// A CircleCI project's environment variables. CircleCI keeps no tag on them: the sync sets what
/// changed and deletes only the names it synced before (`Push::removed`).
pub(super) struct CircleCi(pub(super) Http);

impl CircleCi {
    /// (project slug, token_key)
    fn target(&self, t: &Json) -> Result<(String, String)> {
        let [slug, token_key] = target("circleci", t, [("project", true), ("token_key", true)])?;
        let slug = slug.unwrap_or_default();
        let parts: Vec<&str> = slug.split('/').collect();
        if parts.len() != 3 || parts.iter().any(|p| !ident(p, 100, "-_.")) {
            return Err(bad("project is a CircleCI project slug: gh/acme/web, bb/acme/web or circleci/<org id>/<project id>"));
        }
        Ok((slug, key_field("circleci", "token_key", token_key)?))
    }
}

impl SyncTarget for CircleCi {
    fn kind(&self) -> &str {
        "circleci"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("circleci", name)
    }
    fn label(&self) -> &str {
        "CircleCI project variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project", label: "Project slug", required: true, placeholder: "gh/acme/web" },
            SyncField { name: "token_key", label: "Key holding a CircleCI API token", required: true, placeholder: "CIRCLECI_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (slug, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("circleci {slug}");
        let base = format!("{}/project/{slug}/envvar", self.0.circleci);
        block_on(async {
            let mut there = std::collections::BTreeSet::new();
            for name in p.unowned() {
                let (status, _) = self.0.send(self.0.client.get(format!("{base}/{}", urlencoding::encode(name))).header("circle-token", token), &what).await?;
                if found(status, &what, name)? {
                    there.insert(name.clone());
                }
            }
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                let req = self.0.client.post(&base).header("circle-token", token).json(&json!({ "name": name, "value": v.expose() }));
                let (status, _) = self.0.send(req, &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let (status, _) = self.0.send(self.0.client.delete(format!("{base}/{}", urlencoding::encode(name))).header("circle-token", token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── bitbucket ──

/// A Bitbucket repository's Pipelines variables (or one deployment environment's), all secured.
pub(super) struct Bitbucket(pub(super) Http);

struct BbTarget {
    workspace: String,
    repo: String,
    environment: Option<String>,
    token_key: String,
}

impl Bitbucket {
    fn target(&self, t: &Json) -> Result<BbTarget> {
        let [workspace, repo, environment, token_key] = target("bitbucket", t, [("workspace", true), ("repo", true), ("environment", false), ("token_key", true)])?;
        let (workspace, repo) = (workspace.unwrap_or_default(), repo.unwrap_or_default());
        if !ident(&workspace, 100, "-_.") || !ident(&repo, 100, "-_.") {
            return Err(bad("workspace and repo are a Bitbucket repository's (acme, web)"));
        }
        if environment.as_ref().is_some_and(|e| !ident(e.trim_matches(['{', '}']), 64, "-")) {
            return Err(bad("environment is a deployment environment's uuid ({…})"));
        }
        Ok(BbTarget { workspace, repo, environment, token_key: key_field("bitbucket", "token_key", token_key)? })
    }
}

impl SyncTarget for Bitbucket {
    fn kind(&self) -> &str {
        "bitbucket"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("bitbucket", name)
    }
    fn label(&self) -> &str {
        "Bitbucket Pipelines variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "workspace", label: "Workspace", required: true, placeholder: "acme" },
            SyncField { name: "repo", label: "Repository", required: true, placeholder: "web" },
            SyncField { name: "environment", label: "Deployment environment uuid (optional)", required: false, placeholder: "{7a6b…}" },
            SyncField { name: "token_key", label: "Key holding an access token", required: true, placeholder: "BITBUCKET_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        let token = credential(p, &t.token_key)?;
        let what = format!("bitbucket {}/{}", t.workspace, t.repo);
        let repo = format!("{}/repositories/{}/{}", self.0.bitbucket, t.workspace, t.repo);
        let base = match &t.environment {
            Some(e) => format!("{repo}/deployments_config/environments/{}/variables", urlencoding::encode(e)),
            None => format!("{repo}/pipelines_config/variables"),
        };
        block_on(async {
            // Every variable's uuid by name: its pages, following `next` only on Bitbucket's host.
            let mut uuid: std::collections::BTreeMap<String, String> = Default::default();
            let mut page = Some(format!("{base}?pagelen=100"));
            for _ in 0..50 {
                let Some(url) = page.take() else { break };
                let (status, v) = self.0.send(self.0.client.get(&url).bearer_auth(token), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: listing variables: {status}")));
                }
                for x in v["values"].as_array().into_iter().flatten() {
                    if let (Some(k), Some(u)) = (x["key"].as_str(), x["uuid"].as_str()) {
                        uuid.insert(k.to_string(), u.to_string());
                    }
                }
                page = v["next"].as_str().filter(|n| n.starts_with(&self.0.bitbucket)).map(String::from);
            }
            let there = listed_there(p, uuid.keys().map(String::as_str));
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                let body = json!({ "key": name, "value": v.expose(), "secured": true });
                let req = match uuid.get(name) {
                    Some(u) => self.0.client.put(format!("{base}/{}", urlencoding::encode(u))),
                    None => self.0.client.post(&base),
                };
                let (status, _) = self.0.send(req.bearer_auth(token).json(&body), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                if let Some(u) = uuid.get(name) {
                    let (status, _) = self.0.send(self.0.client.delete(format!("{base}/{}", urlencoding::encode(u))).bearer_auth(token), &what).await?;
                    if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                        return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                    }
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── terraform-cloud ──

/// A Terraform Cloud workspace's variables, all `sensitive`. Terraform Cloud keeps no tag on a
/// variable: roll marks its own with a description, and never writes or deletes one without it.
pub(super) struct TerraformCloud(pub(super) Http);

const TFC_MARK: &str = "managed by roll secrets";

impl TerraformCloud {
    /// (workspace id, category, token_key)
    fn target(&self, t: &Json) -> Result<(String, String, String)> {
        let [ws, category, token_key] = target("terraform-cloud", t, [("workspace_id", true), ("category", false), ("token_key", true)])?;
        let ws = ws.unwrap_or_default();
        if !ws.starts_with("ws-") || !ident(&ws, 64, "-") {
            return Err(bad("workspace_id is a Terraform Cloud workspace's id (ws-…)"));
        }
        let category = category.unwrap_or_else(|| "env".into());
        if category != "env" && category != "terraform" {
            return Err(bad("category is env (environment variables) or terraform (Terraform variables)"));
        }
        Ok((ws, category, key_field("terraform-cloud", "token_key", token_key)?))
    }
}

impl SyncTarget for TerraformCloud {
    fn kind(&self) -> &str {
        "terraform-cloud"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("terraform-cloud", name)
    }
    fn label(&self) -> &str {
        "Terraform Cloud workspace variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "workspace_id", label: "Workspace id", required: true, placeholder: "ws-AbC123" },
            SyncField { name: "category", label: "env or terraform (default env)", required: false, placeholder: "env" },
            SyncField { name: "token_key", label: "Key holding a team or user token", required: true, placeholder: "TFC_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (ws, category, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("terraform-cloud {ws}");
        let base = format!("{}/workspaces/{ws}/vars", self.0.terraform);
        let api = |r: reqwest::RequestBuilder| r.bearer_auth(token).header("content-type", "application/vnd.api+json");
        block_on(async {
            // The workspace's variables of this category, by key: (id, whose): roll's mark in the
            // description, with this sync's (`managed by roll secrets (roll-sync <mark>)`) or alone
            // (from before it).
            let (status, v) = self.0.send(api(self.0.client.get(&base)), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: listing variables: {status}")));
            }
            let mut have: std::collections::BTreeMap<String, (String, std::result::Result<(), String>)> = Default::default();
            let mine = format!("{TFC_MARK} ({SYNC_MARK} {})", p.mark);
            for x in v["data"].as_array().into_iter().flatten() {
                let a = &x["attributes"];
                if a["category"] == category.as_str()
                    && let (Some(k), Some(id)) = (a["key"].as_str(), x["id"].as_str())
                {
                    let d = a["description"].as_str().unwrap_or_default();
                    let mark = d.strip_prefix(TFC_MARK).and_then(|m| m.strip_prefix(&format!(" ({SYNC_MARK} "))).and_then(|m| m.strip_suffix(')'));
                    have.insert(k.to_string(), (id.to_string(), p.claims(d == TFC_MARK || mark.is_some(), mark)));
                }
            }
            for name in p.changed {
                let Some(v) = p.values.get(name) else { continue };
                let attributes = json!({ "key": name, "value": v.expose(), "category": category, "sensitive": true, "description": mine });
                let req = match have.get(name.as_str()) {
                    // Someone else's (or another sync's): left alone, the rest still push.
                    Some((_, Err(why))) => {
                        p.owned.refuse(name, format!("{name} {why}"));
                        continue;
                    }
                    Some((id, Ok(()))) => self.0.client.patch(format!("{base}/{id}")).json(&json!({ "data": { "type": "vars", "id": id, "attributes": attributes } })),
                    None => self.0.client.post(&base).json(&json!({ "data": { "type": "vars", "attributes": attributes } })),
                };
                let (status, _) = self.0.send(api(req), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
            }
            for name in p.removed {
                let Some((id, Ok(()))) = have.get(name.as_str()) else { continue };
                let (status, _) = self.0.send(api(self.0.client.delete(format!("{base}/{id}"))), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                }
            }
            Ok(())
        })
    }
}

// ── digitalocean ──

/// A DigitalOcean App Platform app's environment variables (app-wide, or one component's), set in
/// its app spec as encrypted `SECRET`s. The spec is read, only the synced keys change, and it's put
/// back: every other variable stays as it was (already-encrypted values go back as they came).
/// Updating the spec redeploys the app.
pub(super) struct DigitalOcean(pub(super) Http);

impl DigitalOcean {
    /// (app id, component, token_key)
    fn target(&self, t: &Json) -> Result<(String, Option<String>, String)> {
        let [app, component, token_key] = target("digitalocean", t, [("app", true), ("component", false), ("token_key", true)])?;
        let app = app.unwrap_or_default();
        if !ident(&app, 64, "-") {
            return Err(bad("app is an App Platform app's id"));
        }
        if component.as_ref().is_some_and(|c| !ident(c, 64, "-")) {
            return Err(bad("component is one of the app's services, workers, jobs, functions or static sites, by name"));
        }
        Ok((app, component, key_field("digitalocean", "token_key", token_key)?))
    }
}

impl SyncTarget for DigitalOcean {
    fn kind(&self) -> &str {
        "digitalocean"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("digitalocean", name)
    }
    fn label(&self) -> &str {
        "DigitalOcean App Platform"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "app", label: "App id", required: true, placeholder: "8d2c…" },
            SyncField { name: "component", label: "Component (optional: app-wide otherwise)", required: false, placeholder: "web" },
            SyncField { name: "token_key", label: "Key holding an API token", required: true, placeholder: "DIGITALOCEAN_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (app, component, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("digitalocean {app}");
        let url = format!("{}/apps/{app}", self.0.digitalocean);
        block_on(async {
            let (status, got) = self.0.send(self.0.client.get(&url).bearer_auth(token), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: reading the app: {status} {}", got["id"].as_str().unwrap_or_default())));
            }
            let mut spec = got["app"]["spec"].clone();
            if !spec.is_object() {
                return Err(Error::Link(format!("{what}: the app has no spec")));
            }
            // Where the variables live: the app's, or the named component's.
            let envs: &mut Json = match &component {
                None => &mut spec["envs"],
                Some(c) => {
                    let found = ["services", "workers", "jobs", "functions", "static_sites"]
                        .into_iter()
                        .find_map(|kind| spec[kind].as_array().and_then(|a| a.iter().position(|x| x["name"] == c.as_str())).map(|i| (kind, i)));
                    let Some((kind, i)) = found else { return Err(Error::Link(format!("{what}: no component named {c}"))) };
                    &mut spec[kind][i]["envs"]
                }
            };
            let mut list: Vec<Json> = envs.as_array().cloned().unwrap_or_default();
            // A variable of a name this sync didn't make is the team's: it stays as it is.
            let there = listed_there(p, list.iter().filter_map(|e| e["key"].as_str()));
            let (write, delete) = (p.writable(&there, &what), p.deletable());
            if write.is_empty() && delete.is_empty() {
                return Ok(());
            }
            list.retain(|e| !e["key"].as_str().is_some_and(|k| write.iter().chain(&delete).any(|n| n.as_str() == k)));
            for name in &write {
                if let Some(v) = p.values.get(*name) {
                    list.push(json!({ "key": name, "value": v.expose(), "scope": "RUN_AND_BUILD_TIME", "type": "SECRET" }));
                }
            }
            *envs = Json::Array(list);
            let (status, got) = self.0.send(self.0.client.put(&url).bearer_auth(token).json(&json!({ "spec": spec })), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: updating the spec: {status} {}", got["id"].as_str().unwrap_or_default())));
            }
            write.iter().for_each(|n| p.owned.made(n));
            delete.iter().for_each(|n| p.owned.deleted(n));
            Ok(())
        })
    }
}

// ── fly ──

/// A Fly.io app's secrets, through Fly's GraphQL API (as flyctl's `fly-go` sends them).
pub(super) struct Fly(pub(super) Http);

/// The `Authorization` header for a Fly token, as fly-go forms it: `FlyV1` when it holds a
/// macaroon (`fm1r_`, `fm1a_`, `fm2_`), else `Bearer`; a scheme already on it is dropped first.
fn fly_auth(token: &str) -> String {
    let mut t = token.trim();
    while let Some((scheme, rest)) = t.split_once(' ') {
        if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("flyv1") {
            t = rest.trim();
        } else {
            break;
        }
    }
    let macaroon = t.split(',').any(|p| ["fm1r_", "fm1a_", "fm2_"].iter().any(|m| p.trim().starts_with(m)));
    format!("{}{t}", if macaroon { "FlyV1 " } else { "Bearer " })
}

/// A GraphQL answer's error, by code or message (never variables, which hold values).
fn graphql_error(v: &Json) -> Option<String> {
    let e = v["errors"].as_array()?.first()?;
    Some(e["extensions"]["code"].as_str().or(e["message"].as_str()).unwrap_or("error").chars().take(200).collect())
}

impl SyncTarget for Fly {
    fn kind(&self) -> &str {
        "fly"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("fly", name)
    }
    fn label(&self) -> &str {
        "Fly.io app secrets"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "app", label: "App", required: true, placeholder: "shop-api" },
            SyncField { name: "token_key", label: "Key holding a deploy token", required: true, placeholder: "FLY_API_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        let [app, token_key] = target("fly", t, [("app", true), ("token_key", true)])?;
        if !ident(&app.unwrap_or_default(), 63, "-") {
            return Err(bad("app is a Fly.io app's name"));
        }
        key_field("fly", "token_key", token_key).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        self.check("", &Default::default(), t)?;
        let (app, token_key) = (t["app"].as_str().unwrap_or_default().trim().to_string(), t["token_key"].as_str().unwrap_or_default().trim().to_string());
        let auth = fly_auth(credential(p, &token_key)?);
        let what = format!("fly {app}");
        let graphql = |body: Json| self.0.client.post(&self.0.fly).header("authorization", &auth).json(&body);
        block_on(async {
            // The app's secrets by name (Fly never returns a value), when a name this sync didn't
            // make is to be set.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let body = json!({ "query": "query($appName: String!) { app(name: $appName) { secrets { name } } }", "variables": { "appName": app } });
                let (status, answer) = self.0.send(graphql(body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: listing secrets: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                there = listed_there(p, answer["data"]["app"]["secrets"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str()));
            }
            let (write, delete) = (p.writable(&there, &what), p.deletable());
            let set: Vec<Json> = write.iter().filter_map(|n| p.values.get(*n).map(|v| json!({ "key": n, "value": v.expose() }))).collect();
            if !set.is_empty() {
                let body = json!({ "query": "mutation($input: SetSecretsInput!) { setSecrets(input: $input) { release { id } } }", "variables": { "input": { "appId": app, "secrets": set } } });
                let (status, answer) = self.0.send(graphql(body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                write.iter().for_each(|n| p.owned.made(n));
            }
            if !delete.is_empty() {
                let body = json!({ "query": "mutation($input: UnsetSecretsInput!) { unsetSecrets(input: $input) { release { id } } }", "variables": { "input": { "appId": app, "keys": delete } } });
                let (status, answer) = self.0.send(graphql(body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                delete.iter().for_each(|n| p.owned.deleted(n));
            }
            Ok(())
        })
    }
}

// ── railway ──

/// A Railway service's variables in one environment (or the environment's shared ones).
pub(super) struct Railway(pub(super) Http);

impl Railway {
    /// (project, environment, service, token_key, project token?)
    fn target(&self, t: &Json) -> Result<(String, String, Option<String>, String, bool)> {
        let [project, environment, service, token_key, token_kind] = target("railway", t, [("project", true), ("environment", true), ("service", false), ("token_key", true), ("token_kind", false)])?;
        let id = |v: &str| ident(v, 64, "-");
        let (project, environment) = (project.unwrap_or_default(), environment.unwrap_or_default());
        if !id(&project) || !id(&environment) || service.as_deref().is_some_and(|s| !id(s)) {
            return Err(bad("project, environment and service are Railway ids"));
        }
        let project_token = match token_kind.as_deref() {
            None | Some("project") => true,
            Some("account") => false,
            Some(_) => return Err(bad("token_kind is project (a project token) or account")),
        };
        Ok((project, environment, service, key_field("railway", "token_key", token_key)?, project_token))
    }
}

impl SyncTarget for Railway {
    fn kind(&self) -> &str {
        "railway"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("railway", name)
    }
    fn label(&self) -> &str {
        "Railway variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project", label: "Project id", required: true, placeholder: "f3a9…" },
            SyncField { name: "environment", label: "Environment id", required: true, placeholder: "7c21…" },
            SyncField { name: "service", label: "Service id (empty: shared variables)", required: false, placeholder: "b8e4…" },
            SyncField { name: "token_key", label: "Key holding a project token", required: true, placeholder: "RAILWAY_TOKEN" },
            SyncField { name: "token_kind", label: "Token kind", required: false, placeholder: "project (default) or account" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (project, environment, service, token_key, project_token) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("railway {project}");
        let with_auth = |r: reqwest::RequestBuilder| if project_token { r.header("project-access-token", token) } else { r.bearer_auth(token) };
        block_on(async {
            // The variables by name (their values are dropped unread), when a name this sync didn't
            // make is to be set.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let body = json!({ "query": "query($p: String!, $e: String!, $s: String) { variables(projectId: $p, environmentId: $e, serviceId: $s, unrendered: true) }", "variables": { "p": project, "e": environment, "s": service } });
                let (status, answer) = self.0.send(with_auth(self.0.client.post(&self.0.railway)).json(&body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: listing variables: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                there = listed_there(p, answer["data"]["variables"].as_object().into_iter().flat_map(|o| o.keys().map(String::as_str)));
            }
            let (write, delete) = (p.writable(&there, &what), p.deletable());
            let vars: serde_json::Map<String, Json> = write.iter().filter_map(|n| p.values.get(*n).map(|v| ((*n).clone(), json!(v.expose())))).collect();
            if !vars.is_empty() {
                let mut input = json!({ "projectId": project, "environmentId": environment, "variables": vars });
                if let Some(s) = &service {
                    input["serviceId"] = json!(s);
                }
                let body = json!({ "query": "mutation($input: VariableCollectionUpsertInput!) { variableCollectionUpsert(input: $input) }", "variables": { "input": input } });
                let (status, answer) = self.0.send(with_auth(self.0.client.post(&self.0.railway)).json(&body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                write.iter().for_each(|n| p.owned.made(n));
            }
            for name in delete {
                let mut input = json!({ "projectId": project, "environmentId": environment, "name": name });
                if let Some(s) = &service {
                    input["serviceId"] = json!(s);
                }
                let body = json!({ "query": "mutation($input: VariableDeleteInput!) { variableDelete(input: $input) }", "variables": { "input": input } });
                let (status, answer) = self.0.send(with_auth(self.0.client.post(&self.0.railway)).json(&body), &what).await?;
                if !status.is_success() || graphql_error(&answer).is_some() {
                    return Err(Error::Link(format!("{what}: {status} {}", graphql_error(&answer).unwrap_or_default())));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── netlify ──

/// A Netlify site's environment variables, one deploy context's values.
pub(super) struct Netlify(pub(super) Http);

const NETLIFY_CONTEXTS: &[&str] = &["all", "production", "deploy-preview", "branch-deploy", "dev"];

impl Netlify {
    /// (account, site, context, token_key)
    fn target(&self, t: &Json) -> Result<(String, String, String, String)> {
        let [account, site, context, token_key] = target("netlify", t, [("account", true), ("site", true), ("context", false), ("token_key", true)])?;
        let (account, site) = (account.unwrap_or_default(), site.unwrap_or_default());
        if !ident(&account, 64, "-_") || !ident(&site, 64, "-") {
            return Err(bad("account is a Netlify account's id (or slug), site a site's id"));
        }
        let context = context.unwrap_or_else(|| "all".into());
        if !NETLIFY_CONTEXTS.contains(&context.as_str()) {
            return Err(bad(format!("context is one of {}", NETLIFY_CONTEXTS.join(", "))));
        }
        Ok((account, site, context, key_field("netlify", "token_key", token_key)?))
    }
}

impl SyncTarget for Netlify {
    fn kind(&self) -> &str {
        "netlify"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("netlify", name)
    }
    fn label(&self) -> &str {
        "Netlify environment variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "account", label: "Account id or slug", required: true, placeholder: "acme" },
            SyncField { name: "site", label: "Site id", required: true, placeholder: "3970e0fe-8564-4903-9a55-c5f8de49fb8b" },
            SyncField { name: "context", label: "Deploy context", required: false, placeholder: "all, production, deploy-preview, branch-deploy, dev" },
            SyncField { name: "token_key", label: "Key holding a personal access token", required: true, placeholder: "NETLIFY_AUTH_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (account, site, context, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        let what = format!("netlify {site}");
        let base = format!("{}/api/v1/accounts/{}/env", self.0.netlify, urlencoding::encode(&account));
        let site_q = format!("site_id={}", urlencoding::encode(&site));
        block_on(async {
            // A variable this sync didn't make, in any context, is the team's.
            let mut there = std::collections::BTreeSet::new();
            for name in p.unowned() {
                let (status, _) = self.0.send(self.0.client.get(format!("{base}/{}?{site_q}", urlencoding::encode(name))).bearer_auth(token), &what).await?;
                if found(status, &what, name)? {
                    there.insert(name.clone());
                }
            }
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                // The context's value of a variable that exists; else the variable, with it.
                let req = self.0.client.patch(format!("{base}/{}?{site_q}", urlencoding::encode(name))).bearer_auth(token).json(&json!({ "context": context, "value": v.expose() }));
                let (mut status, _) = self.0.send(req, &what).await?;
                if status == reqwest::StatusCode::NOT_FOUND {
                    let req = self.0.client.post(format!("{base}?{site_q}")).bearer_auth(token).json(&json!([{ "key": name, "values": [{ "value": v.expose(), "context": context }] }]));
                    status = self.0.send(req, &what).await?.0;
                }
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let (status, _) = self.0.send(self.0.client.delete(format!("{base}/{}?{site_q}", urlencoding::encode(name))).bearer_auth(token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── gitlab ──

/// A GitLab project's CI/CD variables in one environment scope (gitlab.com, or a self-managed
/// instance at a URL the tenant chose: fetched like a webhook, `PublicOnly`).
pub(super) struct GitLab {
    pub(super) allow_private: bool,
}

struct GitLabTarget {
    base: url::Url,
    project: String,
    scope: String,
    token_key: String,
}

/// GitLab's largest variable value.
const GITLAB_VALUE_MAX: usize = 10_000;

impl GitLab {
    fn target(&self, t: &Json) -> Result<GitLabTarget> {
        let [base, project, scope, token_key] = target("gitlab", t, [("base_url", false), ("project", true), ("environment_scope", false), ("token_key", true)])?;
        let base = super::Hooks::new(self.allow_private).url(base.as_deref().unwrap_or("https://gitlab.com")).map_err(|_| bad("base_url is the GitLab instance's public https:// URL"))?;
        let project = project.unwrap_or_default();
        // An id, or a full path (`group/sub/project`), which the API takes URL-encoded.
        if project.is_empty() || project.len() > 255 || !project.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)) || project.starts_with('/') || project.contains("..") {
            return Err(bad("project is a GitLab project's id or path (group/project)"));
        }
        let scope = scope.unwrap_or_else(|| "*".into());
        if scope.is_empty() || scope.len() > 255 || scope.chars().any(char::is_control) {
            return Err(bad("environment_scope is a GitLab environment scope (* for all)"));
        }
        Ok(GitLabTarget { base, project, scope, token_key: key_field("gitlab", "token_key", token_key)? })
    }
}

impl SyncTarget for GitLab {
    fn kind(&self) -> &str {
        "gitlab"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("gitlab", name)
    }
    fn label(&self) -> &str {
        "GitLab CI/CD variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project", label: "Project (id or group/project)", required: true, placeholder: "acme/web" },
            SyncField { name: "environment_scope", label: "Environment scope", required: false, placeholder: "* (all), or production" },
            SyncField { name: "token_key", label: "Key holding an access token (api scope)", required: true, placeholder: "GITLAB_TOKEN" },
            SyncField { name: "base_url", label: "Instance (self-managed)", required: false, placeholder: "https://gitlab.com" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let g = self.target(t)?;
        let token = credential(p, &g.token_key)?;
        too_long(p, GITLAB_VALUE_MAX, "a GitLab variable's 10,000 characters")?;
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(20)).connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-sync");
        if !self.allow_private {
            b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
        }
        let client = b.build().map_err(|e| Error::Internal(e.to_string()))?;
        let http = Http { client: client.clone(), vercel: String::new(), cloudflare: String::new(), ssm: None, render: String::new(), netlify: String::new(), fly: String::new(), railway: String::new(), heroku: String::new(), google: String::new(), google_token: String::new(), azure_login: String::new(), azure_vault: None, azure_devops: String::new(), guarded: client.clone(), circleci: String::new(), bitbucket: String::new(), terraform: String::new(), digitalocean: String::new() };
        let what = format!("gitlab {}", g.project);
        let vars = format!("{}/api/v4/projects/{}/variables", g.base.as_str().trim_end_matches('/'), urlencoding::encode(&g.project));
        let scope = urlencoding::encode(&g.scope).into_owned();
        // A variable GitLab can mask is masked (8+ characters, no spaces): it stays out of job logs.
        let maskable = |v: &str| v.len() >= 8 && !v.contains(char::is_whitespace);
        block_on(async {
            // A variable of this scope this sync didn't make is the team's.
            let mut there = std::collections::BTreeSet::new();
            for name in p.unowned() {
                let at = format!("{vars}/{}?filter[environment_scope]={scope}", urlencoding::encode(name));
                let (status, _) = http.send(client.get(&at).header("PRIVATE-TOKEN", token), &what).await?;
                if found(status, &what, name)? {
                    there.insert(name.clone());
                }
            }
            for name in p.writable(&there, &what) {
                let Some(v) = p.values.get(name) else { continue };
                let body = json!({ "key": name, "value": v.expose(), "environment_scope": g.scope, "masked": maskable(v.expose()), "raw": true });
                let at = format!("{vars}/{}?filter[environment_scope]={scope}", urlencoding::encode(name));
                let (status, _) = http.send(client.put(&at).header("PRIVATE-TOKEN", token).json(&body), &what).await?;
                let status = if status == reqwest::StatusCode::NOT_FOUND {
                    http.send(client.post(&vars).header("PRIVATE-TOKEN", token).json(&body), &what).await?.0
                } else {
                    status
                };
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {name}: {status}")));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let at = format!("{vars}/{}?filter[environment_scope]={scope}", urlencoding::encode(name));
                let (status, _) = http.send(client.delete(&at).header("PRIVATE-TOKEN", token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {name}: {status}")));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── aws-ssm ──

struct SsmTarget {
    region: String,
    prefix: String,
    auth: AwsAuth,
    kms_key_id: Option<String>,
}

pub(super) struct Ssm(pub(super) Http);

/// Parameter Store's standard tier.
const SSM_VALUE_MAX: usize = 4096;

impl Ssm {
    fn target(&self, t: &Json) -> Result<SsmTarget> {
        let [region, prefix, role, ak, sk, kms] =
            target("aws-ssm", t, [("region", true), ("prefix", true), ("role", false), ("access_key_id_key", false), ("secret_access_key_key", false), ("kms_key_id", false)])?;
        let region = region.unwrap_or_default();
        if !aws_region(&region) {
            return Err(bad("region is an AWS region (us-east-1)"));
        }
        let prefix = prefix.unwrap_or_default();
        let lower = prefix.to_ascii_lowercase();
        if !prefix.starts_with('/') || !prefix.ends_with('/') || !ident(&prefix, 512, "/_.-") || prefix.contains("//") || lower.starts_with("/aws") || lower.starts_with("/ssm") {
            return Err(bad("prefix is a parameter path such as /shop/production/ (not under /aws or /ssm)"));
        }
        if kms.as_ref().is_some_and(|k| !ident(k, 2048, "-_:/.")) {
            return Err(bad("kms_key_id is a KMS key's id, alias or ARN"));
        }
        Ok(SsmTarget { region, prefix, auth: AwsAuth::of("aws-ssm", role, ak, sk)?, kms_key_id: kms })
    }
}

/// The `Authorization` of an AWS JSON 1.1 call to `service` (SigV4; content type, host, date,
/// target and a session's token signed), with s3-proto's SigV4 primitives for the key and the
/// string to sign.
#[allow(clippy::too_many_arguments)]
pub(super) fn sigv4(host: &str, region: &str, service: &str, amz_target: &str, amz_date: &str, body: &[u8], access_key: &str, secret: &str, token: Option<&str>) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let payload: String = Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect();
    let (signed, token_line) = match token {
        Some(t) => ("content-type;host;x-amz-date;x-amz-security-token;x-amz-target", format!("x-amz-security-token:{t}\n")),
        None => ("content-type;host;x-amz-date;x-amz-target", String::new()),
    };
    let canonical = format!("POST\n/\n\ncontent-type:application/x-amz-json-1.1\nhost:{host}\nx-amz-date:{amz_date}\n{token_line}x-amz-target:{amz_target}\n\n{signed}\n{payload}");
    let date = &amz_date[..8];
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let sts = s3_proto::sigv4::string_to_sign(amz_date, &scope, &canonical);
    let sig = s3_proto::sigv4::sign(&s3_proto::sigv4::signing_key(secret, date, region, service), &sts);
    format!("AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed}, Signature={sig}")
}

/// An AWS JSON 1.1 call's request to `url` (`host` as reqwest sends it), signed for this push.
#[allow(clippy::too_many_arguments)]
pub(super) fn aws_call(client: &reqwest::Client, url: &url::Url, host: &str, region: &str, service: &str, amz_target: &str, body: &[u8], (ak, sk, token): (&str, &str, Option<&str>)) -> reqwest::RequestBuilder {
    let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let auth = sigv4(host, region, service, amz_target, &amz_date, body, ak, sk, token);
    let mut req = client.post(url.clone()).header("content-type", "application/x-amz-json-1.1").header("x-amz-date", amz_date).header("x-amz-target", amz_target).header("authorization", auth);
    if let Some(t) = token {
        req = req.header("x-amz-security-token", t);
    }
    req.body(body.to_vec())
}

/// An endpoint's URL and its `host` as reqwest sends it (the port only when it isn't the scheme's).
pub(super) fn aws_endpoint(base: &str) -> Result<(url::Url, String)> {
    let url = url::Url::parse(&format!("{base}/")).map_err(|e| Error::Internal(e.to_string()))?;
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_string(),
    };
    Ok((url, host))
}

impl SyncTarget for Ssm {
    fn kind(&self) -> &str {
        "aws-ssm"
    }
    /// What goes after the prefix: letters, digits and `_.-/`, no empty level, 1,011 at most.
    fn refuses(&self, name: &str) -> Option<String> {
        let ok = ident(name, 1011, "_.-/") && !name.starts_with('/') && !name.ends_with('/') && !name.contains("//");
        (!ok).then(|| format!("{name} can't follow a Parameter Store path (letters, digits and _.-/, no empty level): change the template, or leave the key out with keys"))
    }
    fn label(&self) -> &str {
        "AWS Parameter Store"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "region", label: "Region", required: true, placeholder: "us-east-1" },
            SyncField { name: "prefix", label: "Parameter path", required: true, placeholder: "/shop/production/" },
            SyncField { name: "role", label: "The project's AWS role (by name)", required: false, placeholder: "parameters" },
            SyncField { name: "access_key_id_key", label: "Or: key holding an IAM access key id", required: false, placeholder: "AWS_SYNC_ACCESS_KEY_ID" },
            SyncField { name: "secret_access_key_key", label: "And the key holding its secret key", required: false, placeholder: "AWS_SYNC_SECRET_ACCESS_KEY" },
            SyncField { name: "kms_key_id", label: "KMS key (optional)", required: false, placeholder: "alias/shop" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        self.target(t).map(|t| t.auth.keys()).unwrap_or_default()
    }
    fn aws_role(&self, t: &Json) -> Option<String> {
        self.target(t).ok()?.auth.role()
    }
    fn stored_cloud_key(&self, t: &Json) -> Option<&'static str> {
        self.target(t).ok().filter(|t| t.auth.role().is_none()).map(|_| AWS_INSTEAD)
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        let signer = t.auth.signer(p, "aws-ssm")?;
        too_long(p, SSM_VALUE_MAX, "Parameter Store's 4 KB (standard tier)")?;
        let base = self.0.ssm.clone().unwrap_or_else(|| format!("https://ssm.{}.amazonaws.com", t.region));
        let (url, host) = aws_endpoint(&base)?;
        let what = format!("aws-ssm {}", t.region);
        let call = |op: &str, body: Json| {
            let body = zeroize::Zeroizing::new(serde_json::to_vec(&body).expect("JSON"));
            aws_call(&self.0.client, &url, &host, &t.region, "ssm", &format!("AmazonSSM.{op}"), &body, signer)
        };
        // `__type` without its namespace (`ParameterNotFound`); never the message.
        let kind = |v: &Json| v["__type"].as_str().unwrap_or_default().rsplit('#').next().unwrap_or_default().to_string();
        block_on(async {
            for name in p.changed {
                let Some(v) = p.values.get(name) else { continue };
                // A parameter this sync didn't make is written only if none exists: one that does is
                // the team's (`ParameterAlreadyExists`), left as it is.
                let ours = p.owned.owns(name);
                let mut body = json!({ "Name": format!("{}{name}", t.prefix), "Value": v.expose(), "Type": "SecureString", "Overwrite": ours, "Tier": "Standard" });
                if let Some(k) = &t.kms_key_id {
                    body["KeyId"] = json!(k);
                }
                let (status, v) = self.0.send(call("PutParameter", body), &what).await?;
                if !ours && kind(&v) == "ParameterAlreadyExists" {
                    p.owned.refuse(name, format!("a parameter of that name exists in {what} {} and roll didn't make it", t.prefix));
                    continue;
                }
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {}{name}: {status} {}", t.prefix, kind(&v))));
                }
                p.owned.made(name);
            }
            for name in p.deletable() {
                let (status, v) = self.0.send(call("DeleteParameter", json!({ "Name": format!("{}{name}", t.prefix) })), &what).await?;
                if !status.is_success() && kind(&v) != "ParameterNotFound" {
                    return Err(Error::Link(format!("{what}: deleting {}{name}: {status} {}", t.prefix, kind(&v))));
                }
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── aws-secrets-manager ──

struct SmTarget {
    region: String,
    secret_name: String,
    auth: AwsAuth,
    kms_key_id: Option<String>,
    /// Regions the secret is replicated to; `None` leaves its replicas as they are.
    replica_regions: Option<Vec<String>>,
}

/// The most regions a secret replicates to.
const SM_REPLICAS_MAX: usize = 32;

/// One AWS Secrets Manager secret holding the environment's values as a JSON object (how apps
/// usually read it), created by roll and tagged so; one roll didn't create is never replaced.
pub(super) struct SecretsManager(pub(super) Http);

/// A secret's value at most (SecretString).
const SM_VALUE_MAX: usize = 65_536;
const SM_TAG: (&str, &str) = ("managed-by", "roll-secrets");

impl SecretsManager {
    fn target(&self, t: &Json) -> Result<SmTarget> {
        // `replica_regions` is a list: read apart from the string fields.
        let mut strings = t.clone();
        let replicas = strings.as_object_mut().and_then(|o| o.remove("replica_regions"));
        let fields = [("region", true), ("secret_name", true), ("role", false), ("access_key_id_key", false), ("secret_access_key_key", false), ("kms_key_id", false)];
        let [region, name, role, ak, sk, kms] = target("aws-secrets-manager", &strings, fields)?;
        let region = region.unwrap_or_default();
        if !aws_region(&region) {
            return Err(bad("region is an AWS region (us-east-1)"));
        }
        // A list, or a comma-separated string (the dashboard's form, `--target`).
        let replicas: Option<Vec<Json>> = match replicas {
            None | Some(Json::Null) => None,
            Some(Json::Array(rs)) => Some(rs),
            Some(Json::String(rs)) => Some(rs.split(',').map(str::trim).filter(|r| !r.is_empty()).map(|r| json!(r)).collect()),
            Some(_) => return Err(bad("replica_regions is a list of AWS regions")),
        };
        let replica_regions = match replicas {
            Some(rs) if rs.len() > SM_REPLICAS_MAX => return Err(bad(format!("replica_regions lists at most {SM_REPLICAS_MAX} regions"))),
            Some(rs) => {
                let rs: std::collections::BTreeSet<String> = rs.iter().map(|r| r.as_str().filter(|r| aws_region(r) && *r != region).map(str::to_string)).collect::<Option<_>>().ok_or_else(|| bad("replica_regions are AWS regions other than region (us-west-2)"))?;
                Some(rs.into_iter().collect())
            }
            None => None,
        };
        let name = name.unwrap_or_default();
        if !ident(&name, 512, "/_+=.@-") || name.to_ascii_lowercase().starts_with("aws") {
            return Err(bad("secret_name is a Secrets Manager name such as shop/production (letters, digits and /_+=.@-; not aws…)"));
        }
        if kms.as_ref().is_some_and(|k| !ident(k, 2048, "-_:/.")) {
            return Err(bad("kms_key_id is a KMS key's id, alias or ARN"));
        }
        Ok(SmTarget { region, secret_name: name, auth: AwsAuth::of("aws-secrets-manager", role, ak, sk)?, kms_key_id: kms, replica_regions })
    }
}

impl SyncTarget for SecretsManager {
    fn kind(&self) -> &str {
        "aws-secrets-manager"
    }
    fn label(&self) -> &str {
        "AWS Secrets Manager"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "region", label: "Region", required: true, placeholder: "us-east-1" },
            SyncField { name: "secret_name", label: "Secret name (one JSON secret)", required: true, placeholder: "shop/production" },
            SyncField { name: "role", label: "The project's AWS role (by name)", required: false, placeholder: "secrets" },
            SyncField { name: "access_key_id_key", label: "Or: key holding an IAM access key id", required: false, placeholder: "AWS_SYNC_ACCESS_KEY_ID" },
            SyncField { name: "secret_access_key_key", label: "And the key holding its secret key", required: false, placeholder: "AWS_SYNC_SECRET_ACCESS_KEY" },
            SyncField { name: "kms_key_id", label: "KMS key (optional)", required: false, placeholder: "alias/shop" },
            SyncField { name: "replica_regions", label: "Replica regions (optional, comma-separated)", required: false, placeholder: "us-west-2, eu-west-1" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        self.target(t).map(|t| t.auth.keys()).unwrap_or_default()
    }
    fn aws_role(&self, t: &Json) -> Option<String> {
        self.target(t).ok()?.auth.role()
    }
    fn stored_cloud_key(&self, t: &Json) -> Option<&'static str> {
        self.target(t).ok().filter(|t| t.auth.role().is_none()).map(|_| AWS_INSTEAD)
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        let signer = t.auth.signer(p, "aws-secrets-manager")?;
        // The whole environment each time: the secret is one JSON object, removed keys just aren't in it.
        let all: std::collections::BTreeMap<&str, &str> = p.values.iter().map(|(k, v)| (k.as_str(), v.expose())).collect();
        let secret = zeroize::Zeroizing::new(serde_json::to_string(&all).expect("JSON"));
        if secret.len() > SM_VALUE_MAX {
            return Err(Error::BadRequest(format!("the environment's values come to {} bytes as JSON, over Secrets Manager's 64 KB", secret.len())));
        }
        let base = self.0.ssm.clone().unwrap_or_else(|| format!("https://secretsmanager.{}.amazonaws.com", t.region));
        let (url, host) = aws_endpoint(&base)?;
        let what = format!("aws-secrets-manager {} {}", t.region, t.secret_name);
        let call = |op: &str, body: Json| {
            let body = zeroize::Zeroizing::new(serde_json::to_vec(&body).expect("JSON"));
            aws_call(&self.0.client, &url, &host, &t.region, "secretsmanager", &format!("secretsmanager.{op}"), &body, signer)
        };
        // `__type` without its namespace; never the message (it may quote the request).
        let kind = |v: &Json| v["__type"].as_str().unwrap_or_default().rsplit('#').next().unwrap_or_default().to_string();
        block_on(async {
            let (status, described) = self.0.send(call("DescribeSecret", json!({ "SecretId": t.secret_name })), &what).await?;
            if status.is_success() {
                let tags = described["Tags"].as_array().into_iter().flatten();
                let managed = tags.clone().any(|g| g["Key"] == SM_TAG.0 && g["Value"] == SM_TAG.1);
                let mark = tags.clone().find(|g| g["Key"] == SYNC_MARK).and_then(|g| g["Value"].as_str());
                if let Err(why) = p.claims(managed, mark) {
                    return Err(Error::Link(format!("{what}: the secret {why}")));
                }
                let (status, v) = self.0.send(call("PutSecretValue", json!({ "SecretId": t.secret_name, "SecretString": secret.as_str() })), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {status} {}", kind(&v))));
                }
                // The secret is roll's, so its replicas are what the target lists: new regions
                // added, others removed. Unset leaves them as they are.
                if let Some(want) = &t.replica_regions {
                    let have: Vec<&str> = described["ReplicationStatus"].as_array().into_iter().flatten().filter_map(|r| r["Region"].as_str()).collect();
                    let add: Vec<Json> = want.iter().filter(|r| !have.contains(&r.as_str())).map(|r| json!({ "Region": r })).collect();
                    let remove: Vec<&str> = have.iter().copied().filter(|r| !want.iter().any(|w| w == r)).collect();
                    if !add.is_empty() {
                        let (status, v) = self.0.send(call("ReplicateSecretToRegions", json!({ "SecretId": t.secret_name, "AddReplicaRegions": add })), &what).await?;
                        if !status.is_success() {
                            return Err(Error::Link(format!("{what}: replicating: {status} {}", kind(&v))));
                        }
                    }
                    if !remove.is_empty() {
                        let (status, v) = self.0.send(call("RemoveRegionsFromReplication", json!({ "SecretId": t.secret_name, "RemoveReplicaRegions": remove })), &what).await?;
                        if !status.is_success() {
                            return Err(Error::Link(format!("{what}: removing replicas: {status} {}", kind(&v))));
                        }
                    }
                }
                return Ok(());
            }
            if kind(&described) != "ResourceNotFoundException" {
                return Err(Error::Link(format!("{what}: {status} {}", kind(&described))));
            }
            let mut body = json!({
                "Name": t.secret_name,
                "SecretString": secret.as_str(),
                "Description": format!("roll secrets: {} {}", p.environment, p.path),
                "Tags": [{ "Key": SM_TAG.0, "Value": SM_TAG.1 }, { "Key": SYNC_MARK, "Value": p.mark }],
            });
            if let Some(k) = &t.kms_key_id {
                body["KmsKeyId"] = json!(k);
            }
            // Replicas use each region's own Secrets Manager key (a KMS key is one region's).
            if let Some(rs) = t.replica_regions.as_ref().filter(|rs| !rs.is_empty()) {
                body["AddReplicaRegions"] = json!(rs.iter().map(|r| json!({ "Region": r })).collect::<Vec<_>>());
            }
            let (status, v) = self.0.send(call("CreateSecret", body), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: creating: {status} {}", kind(&v))));
            }
            Ok(())
        })
    }
}

// ── supabase, cloudflare-pages, azure-app-configuration and vault-kv ──

/// The client the kinds below call through: rolld's guarded one (`roll_net::PublicOnly`, no proxy,
/// no redirects, timeouts, at most [`ANSWER_MAX`] of an answer read), private addresses only where
/// rolld allows them for webhooks; and their API bases (tests point them at a mock).
#[derive(Clone)]
pub(super) struct Guarded {
    http: Http,
    allow_private: bool,
    /// `https://api.supabase.com`.
    supabase: String,
    /// `None`: the store's own host, `https://{store}.azconfig.io`.
    azconfig: Option<String>,
}

impl Guarded {
    pub(super) fn new(http: &Http, allow_private: bool) -> Guarded {
        let mut http = http.clone();
        http.client = guarded_client(allow_private, None).expect("an HTTP client");
        Guarded { http, allow_private, supabase: "https://api.supabase.com".into(), azconfig: None }
    }
}

/// Timeouts, no redirects, `PublicOnly` (and no proxy) unless private addresses are allowed, and a
/// CA of the target's own when given.
fn guarded_client(allow_private: bool, ca: Option<&str>) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(20)).connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-sync");
    if let Some(pem) = ca {
        b = b.add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| bad("the CA isn't a PEM certificate"))?);
    }
    if !allow_private {
        b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
    }
    b.build().map_err(|e| Error::Internal(e.to_string()))
}

// ── supabase ──

/// A Supabase project's Edge Function secrets, through the Management API: one `POST` upserts the
/// changed names, one `DELETE` removes the names this sync pushed before. Supabase keeps
/// `SUPABASE_` for the variables it injects.
pub(super) struct Supabase(pub(super) Guarded);

impl Supabase {
    /// (project ref, token_key)
    fn target(&self, t: &Json) -> Result<(String, String)> {
        let [project, token_key] = target("supabase", t, [("project_ref", true), ("token_key", true)])?;
        let project = project.unwrap_or_default();
        if project.len() != 20 || !project.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            return Err(bad("project_ref is a Supabase project's ref (the 20 letters in <ref>.supabase.co)"));
        }
        Ok((project, key_field("supabase", "token_key", token_key)?))
    }
}

impl SyncTarget for Supabase {
    fn kind(&self) -> &str {
        "supabase"
    }
    fn label(&self) -> &str {
        "Supabase Edge Function secrets"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "project_ref", label: "Project ref", required: true, placeholder: "abcdefghijklmnopqrst" },
            SyncField { name: "token_key", label: "Key holding a personal access token", required: true, placeholder: "SUPABASE_ACCESS_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("supabase", name).or_else(|| {
            name.to_ascii_uppercase()
                .starts_with("SUPABASE_")
                .then(|| format!("{name} can't be a Supabase secret's name (SUPABASE_ is Supabase's own): leave it out with keys, or set a prefix"))
        })
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (project, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        if let Some(why) = p.changed.iter().find_map(|n| self.refuses(n)) {
            return Err(bad(why));
        }
        let what = format!("supabase {project}");
        let url = format!("{}/v1/projects/{project}/secrets", self.0.supabase);
        let h = &self.0.http;
        block_on(async {
            // The project's secrets by name (Supabase answers digests, not values), when a name
            // this sync didn't make is to be set.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let (status, v) = h.send(h.client.get(&url).bearer_auth(token), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: listing secrets: {status}")));
                }
                there = listed_there(p, v.as_array().into_iter().flatten().filter_map(|x| x["name"].as_str()));
            }
            let write = p.writable(&there, &what);
            for names in write.chunks(100) {
                let body: Vec<Json> = names.iter().filter_map(|n| p.values.get(*n).map(|v| json!({ "name": n, "value": v.expose() }))).collect();
                if body.is_empty() {
                    continue;
                }
                // Supabase answers `{message}` and no code: its status alone.
                let (status, _) = h.send(h.client.post(&url).bearer_auth(token).json(&body), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {status}")));
                }
                names.iter().for_each(|n| p.owned.made(n));
            }
            let delete = p.deletable();
            if !delete.is_empty() {
                let (status, _) = h.send(h.client.delete(&url).bearer_auth(token).json(&delete), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {}: {status}", delete.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", "))));
                }
                delete.iter().for_each(|n| p.owned.deleted(n));
            }
            Ok(())
        })
    }
}

// ── cloudflare-pages ──

/// A Cloudflare Pages project's environment variables in one of its two environments, as
/// `secret_text`: one `PATCH` of the project sets the changed names and removes the names this sync
/// pushed before (`null`, Cloudflare's way to delete one). The token is handled as `cloudflare`'s.
pub(super) struct CloudflarePages(pub(super) Guarded);

impl CloudflarePages {
    /// (account, project, environment, token_key)
    fn target(&self, t: &Json) -> Result<(String, String, String, String)> {
        let [account, project, environment, token_key] = target("cloudflare-pages", t, [("account", true), ("project", true), ("environment", true), ("token_key", true)])?;
        let (account, project) = (account.unwrap_or_default(), project.unwrap_or_default());
        let project_ok = ident(&project, 63, "-") && !project.starts_with('-') && !project.chars().any(|c| c.is_ascii_uppercase());
        if !ident(&account, 64, "") || !project_ok {
            return Err(bad("account is a Cloudflare account id, project a Pages project's name (lowercase letters, digits and -)"));
        }
        let environment = environment.unwrap_or_default();
        if environment != "production" && environment != "preview" {
            return Err(bad("environment is production or preview"));
        }
        Ok((account, project, environment, key_field("cloudflare-pages", "token_key", token_key)?))
    }
}

impl SyncTarget for CloudflarePages {
    fn kind(&self) -> &str {
        "cloudflare-pages"
    }
    fn refuses(&self, name: &str) -> Option<String> {
        env_var_name("cloudflare-pages", name)
    }
    fn label(&self) -> &str {
        "Cloudflare Pages environment variables"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "account", label: "Account id", required: true, placeholder: "023e105f4ecef8ad9ca31a8372d0c353" },
            SyncField { name: "project", label: "Pages project", required: true, placeholder: "shop-web" },
            SyncField { name: "environment", label: "Pages environment", required: true, placeholder: "production or preview" },
            SyncField { name: "token_key", label: "Key holding the API token", required: true, placeholder: "CLOUDFLARE_API_TOKEN" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (account, project, environment, token_key) = self.target(t)?;
        let token = credential(p, &token_key)?;
        too_long(p, 5 * 1024, "a Pages variable's 5 KiB")?;
        let what = format!("cloudflare-pages {project} {environment}");
        let h = &self.0.http;
        let url = format!("{}/client/v4/accounts/{account}/pages/projects/{project}", h.cloudflare);
        block_on(async {
            // The environment's variables by name (a secret's value never comes back), when a name
            // this sync didn't make is to be set.
            let mut there = Default::default();
            if !p.unowned().is_empty() {
                let (status, v) = h.send(h.client.get(&url).bearer_auth(token), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: reading the project: {status} {}", cf_codes(&v))));
                }
                there = listed_there(p, v["result"]["deployment_configs"][environment.as_str()]["env_vars"].as_object().into_iter().flat_map(|o| o.keys().map(String::as_str)));
            }
            let (write, delete) = (p.writable(&there, &what), p.deletable());
            let mut vars = serde_json::Map::new();
            for name in &write {
                if let Some(v) = p.values.get(*name) {
                    vars.insert((*name).clone(), json!({ "type": "secret_text", "value": v.expose() }));
                }
            }
            for name in &delete {
                vars.insert((*name).clone(), Json::Null);
            }
            if vars.is_empty() {
                return Ok(());
            }
            let body = json!({ "deployment_configs": { environment.as_str(): { "env_vars": Json::Object(vars) } } });
            let (status, v) = h.send(h.client.patch(&url).bearer_auth(token).json(&body), &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: {status} {}", cf_codes(&v))));
            }
            write.iter().for_each(|n| p.owned.made(n));
            delete.iter().for_each(|n| p.owned.deleted(n));
            Ok(())
        })
    }
}

// ── azure-app-configuration ──

/// Key-values in an Azure App Configuration store, `<prefix><KEY>` under one label (none by
/// default), signed in as `azure-key-vault` is. Plain values: App Configuration's own guidance puts
/// secrets in Key Vault references, which is what `azure-key-vault` is for. Key-values roll creates
/// carry the tag `managed-by=roll-secrets`; only those are written or deleted.
pub(super) struct AzureAppConfig(pub(super) Guarded);

struct AacTarget {
    store: String,
    label: Option<String>,
    prefix: String,
    tenant: String,
    client_id: String,
    /// The key holding the client secret, or (`Err`) a federated credential.
    auth: std::result::Result<String, roll_secrets::clouds::Account>,
}

const AAC_API: &str = "api-version=2023-11-01";
/// A key-value's largest size (key, label, value and tags together).
const AAC_MAX: usize = 10_000;

impl AzureAppConfig {
    fn target(&self, t: &Json) -> Result<AacTarget> {
        let fields = [("store", true), ("label", false), ("prefix", false), ("tenant_id", true), ("client_id", true), ("client_secret_key", false)];
        let [store, label, prefix, tenant, client, secret] = target("azure-app-configuration", t, fields)?;
        let store = store.unwrap_or_default();
        // The store's name is the host's first label: nothing else gets in.
        if store.len() < 5 || !ident(&store, 50, "-") || store.starts_with('-') || store.ends_with('-') {
            return Err(bad("store is an App Configuration store's name (5–50 letters, digits and -, as in <store>.azconfig.io)"));
        }
        // No `*`, `,` or `\`: App Configuration's filters read them.
        if label.as_ref().is_some_and(|l| !ident(l, 128, "-_.:/")) {
            return Err(bad("label is letters, digits and -_.:/ (production)"));
        }
        let prefix = prefix.unwrap_or_default();
        if !prefix.is_empty() && (!ident(&prefix, 256, "-_.:/") || prefix == "." || prefix == "..") {
            return Err(bad("prefix is letters, digits and -_.:/ (shop:)"));
        }
        let tenant = tenant.unwrap_or_default();
        if !ident(&tenant, 64, "-.") {
            return Err(bad("tenant_id is a Microsoft Entra tenant's id or domain"));
        }
        let client_id = client.unwrap_or_default();
        if !ident(&client_id, 64, "-") {
            return Err(bad("client_id is an app registration's client id"));
        }
        let auth = azure_auth("azure-app-configuration", &tenant, &client_id, secret, aac_scope(&store))?;
        Ok(AacTarget { store, label, prefix, tenant, client_id, auth })
    }
}

/// The scope of an Entra token for one App Configuration store.
fn aac_scope(store: &str) -> String {
    format!("https://{store}.azconfig.io/.default")
}

/// App Configuration's problem `type`, its last part (`key-locked`); Entra's `error`. Never a
/// `title` or `detail`, which name the key or quote the request.
fn aac_code(v: &Json) -> String {
    v["type"].as_str().and_then(|t| t.rsplit('/').next()).or(v["error"].as_str()).or(v["error"]["code"].as_str()).unwrap_or_default().to_string()
}

impl SyncTarget for AzureAppConfig {
    fn kind(&self) -> &str {
        "azure-app-configuration"
    }
    fn label(&self) -> &str {
        "Azure App Configuration"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "store", label: "Store name", required: true, placeholder: "shop-config" },
            SyncField { name: "label", label: "Label (optional)", required: false, placeholder: "production" },
            SyncField { name: "prefix", label: "Key prefix (optional)", required: false, placeholder: "shop:" },
            SyncField { name: "tenant_id", label: "Tenant id", required: true, placeholder: "contoso.onmicrosoft.com" },
            SyncField { name: "client_id", label: "App registration's client id", required: true, placeholder: "00000000-0000-0000-0000-000000000000" },
            SyncField { name: "client_secret_key", label: "Key holding its client secret (none: a federated credential)", required: false, placeholder: "AZURE_SYNC_CLIENT_SECRET" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["client_secret_key"])
    }
    fn federation(&self, t: &Json) -> Option<roll_secrets::clouds::Account> {
        self.target(t).ok()?.auth.err()
    }
    fn stored_cloud_key(&self, t: &Json) -> Option<&'static str> {
        self.target(t).ok()?.auth.ok().map(|_| AZURE_INSTEAD)
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let t = self.target(t)?;
        too_long(p, AAC_MAX, "a key-value's 10 KB")?;
        let what = format!("azure-app-configuration {}", t.store);
        let h = &self.0.http;
        let store = self.0.azconfig.clone().unwrap_or_else(|| format!("https://{}.azconfig.io", t.store));
        // No label is `%00`, App Configuration's null label.
        let label = t.label.as_deref().map(|l| urlencoding::encode(l).into_owned()).unwrap_or_else(|| "%00".into());
        let url = |name: &str| format!("{store}/kv/{}?label={label}&{AAC_API}", urlencoding::encode(&format!("{}{name}", t.prefix)));
        let ours = |v: &Json| p.claims(v["tags"]["managed-by"] == "roll-secrets", v["tags"][SYNC_MARK].as_str());
        block_on(async {
            let token = azure_token(h, &h.client, &h.azure_login, p, &t.tenant, &t.client_id, t.auth.as_ref().ok().map(String::as_str), &aac_scope(&t.store), &what).await?;
            let token = token.as_str();
            for name in p.changed {
                let Some(v) = p.values.get(name) else { continue };
                // Whether it's roll's must be known before writing: a refused read stops here.
                let (status, got) = h.send(h.client.get(url(name)).bearer_auth(token), &what).await?;
                // Someone else's (or another sync's): left alone, the rest still push.
                if status.is_success()
                    && let Err(why) = ours(&got)
                {
                    p.owned.refuse(name, format!("{}{name} {why}", t.prefix));
                    continue;
                }
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: reading {}{name}: {status} {}", t.prefix, aac_code(&got))));
                }
                let body = json!({ "value": v.expose(), "tags": { "managed-by": "roll-secrets", SYNC_MARK: p.mark } });
                let put = h.client.put(url(name)).bearer_auth(token).header("content-type", "application/vnd.microsoft.appconfig.kv+json").body(serde_json::to_vec(&body).expect("JSON"));
                let (status, got) = h.send(put, &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: {}{name}: {status} {}", t.prefix, aac_code(&got))));
                }
            }
            for name in p.removed {
                let (status, got) = h.send(h.client.get(url(name)).bearer_auth(token), &what).await?;
                // Gone already, or someone else's: nothing of roll's to delete.
                if status == reqwest::StatusCode::NOT_FOUND || (status.is_success() && ours(&got).is_err()) {
                    continue;
                }
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: reading {}{name}: {status} {}", t.prefix, aac_code(&got))));
                }
                let (status, got) = h.send(h.client.delete(url(name)).bearer_auth(token), &what).await?;
                if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                    return Err(Error::Link(format!("{what}: deleting {}{name}: {status} {}", t.prefix, aac_code(&got))));
                }
            }
            Ok(())
        })
    }
}

// ── vault-kv ──

/// One secret on a HashiCorp Vault (or OpenBao) KV v2 mount holding the folder's keys, written
/// whole on each push (a removed key is simply left out). The server is the tenant's: fetched like
/// a webhook (`PublicOnly`, https, no redirects), with its own CA when given. Roll marks the secret
/// it creates with the custom metadata `managed-by=roll-secrets` and never replaces one without it.
pub(super) struct VaultKv(pub(super) Guarded);

struct VaultTarget {
    address: url::Url,
    mount: String,
    path: String,
    namespace: Option<String>,
    auth: VaultAuth,
    ca_key: Option<String>,
}

enum VaultAuth {
    /// The key holding a token.
    Token(String),
    /// AppRole: its mount, the role id, the key holding a secret id.
    AppRole { mount: String, role_id: String, secret_id_key: String },
}

/// What one secret holds at most, as JSON (Consul's storage entry limit).
const VAULT_MAX: usize = 512 * 1024;
const VAULT_MARK: (&str, &str) = ("managed-by", "roll-secrets");

/// A Vault path: `/`-separated parts of letters, digits and `-_.`, none of them `.` or `..`.
fn vault_path(s: &str, max: usize) -> bool {
    s.len() <= max && s.split('/').all(|p| ident(p, 128, "-_.") && p != "." && p != "..")
}

impl VaultKv {
    fn target(&self, t: &Json) -> Result<VaultTarget> {
        let fields = [
            ("address", true),
            ("mount", false),
            ("path", true),
            ("namespace", false),
            ("token_key", false),
            ("role_id", false),
            ("secret_id_key", false),
            ("approle_mount", false),
            ("ca_key", false),
        ];
        let [address, mount, path, namespace, token_key, role_id, secret_id_key, approle_mount, ca_key] = target("vault-kv", t, fields)?;
        let address = super::Hooks::new(self.0.allow_private).url(&address.unwrap_or_default()).map_err(|_| bad("address is the Vault server's public https:// URL"))?;
        if address.query().is_some() || address.fragment().is_some() || !address.username().is_empty() {
            return Err(bad("address is the Vault server's URL, without a query or credentials"));
        }
        let mount = mount.unwrap_or_else(|| "secret".into());
        let path = path.unwrap_or_default();
        if !vault_path(&mount, 256) || !vault_path(&path, 512) {
            return Err(bad("mount and path are Vault paths: letters, digits and -_. between /"));
        }
        if namespace.as_ref().is_some_and(|n| !vault_path(n, 256)) {
            return Err(bad("namespace is a Vault namespace's path (admin/shop)"));
        }
        let auth = match (token_key, role_id, secret_id_key) {
            (Some(k), None, None) => VaultAuth::Token(key_field("vault-kv", "token_key", Some(k))?),
            (None, Some(role_id), Some(k)) => {
                let mount = approle_mount.unwrap_or_else(|| "approle".into());
                if !ident(&role_id, 256, "-_.") || !vault_path(&mount, 256) {
                    return Err(bad("role_id is an AppRole's role id, approle_mount the AppRole auth mount (approle)"));
                }
                VaultAuth::AppRole { mount, role_id, secret_id_key: key_field("vault-kv", "secret_id_key", Some(k))? }
            }
            _ => return Err(bad("a vault-kv target signs in with token_key, or with role_id and secret_id_key (AppRole)")),
        };
        let ca_key = ca_key.map(|k| key_field("vault-kv", "ca_key", Some(k))).transpose()?;
        Ok(VaultTarget { address, mount, path, namespace, auth, ca_key })
    }
}

impl SyncTarget for VaultKv {
    fn kind(&self) -> &str {
        "vault-kv"
    }
    fn label(&self) -> &str {
        "HashiCorp Vault / OpenBao KV"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "address", label: "Vault address", required: true, placeholder: "https://vault.example.com:8200" },
            SyncField { name: "mount", label: "KV v2 mount (default secret)", required: false, placeholder: "secret" },
            SyncField { name: "path", label: "Secret path", required: true, placeholder: "shop/production" },
            SyncField { name: "namespace", label: "Namespace (Enterprise, HCP)", required: false, placeholder: "admin" },
            SyncField { name: "token_key", label: "Key holding a token (or use AppRole)", required: false, placeholder: "VAULT_TOKEN" },
            SyncField { name: "role_id", label: "AppRole role id", required: false, placeholder: "db02de05-fa39-4855-059b-67221c5c2f63" },
            SyncField { name: "secret_id_key", label: "Key holding the AppRole secret id", required: false, placeholder: "VAULT_SECRET_ID" },
            SyncField { name: "approle_mount", label: "AppRole mount (default approle)", required: false, placeholder: "approle" },
            SyncField { name: "ca_key", label: "Key holding the server's CA (PEM)", required: false, placeholder: "VAULT_CA" },
        ];
        F
    }
    fn credentials(&self, t: &Json) -> Vec<String> {
        credential_keys(t, &["token_key", "secret_id_key", "ca_key"])
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.target(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let v = self.target(t)?;
        let ca = v.ca_key.as_deref().map(|k| credential(p, k)).transpose()?;
        // The whole folder each time: removed keys just aren't in it.
        let all: std::collections::BTreeMap<&str, &str> = p.values.iter().map(|(k, v)| (k.as_str(), v.expose())).collect();
        let body = zeroize::Zeroizing::new(serde_json::to_vec(&json!({ "data": all })).expect("JSON"));
        drop(all);
        if body.len() > VAULT_MAX {
            return Err(bad(format!("the synced values come to {} bytes as JSON, over the {} KiB roll writes to one Vault secret", body.len(), VAULT_MAX >> 10)));
        }
        let mut h = self.0.http.clone();
        h.client = guarded_client(self.0.allow_private, ca)?;
        let base = v.address.as_str().trim_end_matches('/').to_string();
        let what = format!("vault-kv {}/{}", v.mount, v.path);
        let with = |r: reqwest::RequestBuilder, token: Option<&str>| {
            let r = match &v.namespace {
                Some(n) => r.header("x-vault-namespace", n),
                None => r,
            };
            match token {
                Some(t) => r.header("x-vault-token", t),
                None => r,
            }
        };
        block_on(async {
            // Vault's errors are messages, not codes: its status alone.
            let token = match &v.auth {
                VaultAuth::Token(k) => zeroize::Zeroizing::new(credential(p, k)?.to_string()),
                VaultAuth::AppRole { mount, role_id, secret_id_key } => {
                    let secret_id = credential(p, secret_id_key)?;
                    let req = with(h.client.post(format!("{base}/v1/auth/{mount}/login")), None).json(&json!({ "role_id": role_id, "secret_id": secret_id }));
                    let (status, got) = h.send(req, &what).await?;
                    match got["auth"]["client_token"].as_str() {
                        Some(tok) if status.is_success() => zeroize::Zeroizing::new(tok.to_string()),
                        _ => return Err(Error::Link(format!("{what}: AppRole login: {status}"))),
                    }
                }
            };
            let metadata = format!("{base}/v1/{}/metadata/{}", v.mount, v.path);
            let (status, got) = h.send(with(h.client.get(&metadata), Some(token.as_str())), &what).await?;
            if status.is_success() {
                let meta = &got["data"]["custom_metadata"];
                if let Err(why) = p.claims(meta[VAULT_MARK.0] == VAULT_MARK.1, meta[SYNC_MARK].as_str()) {
                    return Err(Error::Link(format!("{what}: the secret {why}")));
                }
            } else if status == reqwest::StatusCode::NOT_FOUND {
                // Marked first: a write that fails after it leaves a secret roll still knows as its own.
                let mark = json!({ "custom_metadata": { VAULT_MARK.0: VAULT_MARK.1, SYNC_MARK: p.mark, "roll-environment": p.environment, "roll-path": p.path } });
                let (status, _) = h.send(with(h.client.post(&metadata), Some(token.as_str())).json(&mark), &what).await?;
                if !status.is_success() {
                    return Err(Error::Link(format!("{what}: marking it roll's: {status}")));
                }
            } else {
                return Err(Error::Link(format!("{what}: reading its metadata: {status}")));
            }
            let req = with(h.client.post(format!("{base}/v1/{}/data/{}", v.mount, v.path)), Some(token.as_str())).header("content-type", "application/json").body(body.to_vec());
            let (status, _) = h.send(req, &what).await?;
            if !status.is_success() {
                return Err(Error::Link(format!("{what}: writing it: {status}")));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};

    /// Every request the mock got: method, path and query, and its JSON body.
    type Seen = Arc<Mutex<Vec<(String, String, Json)>>>;

    /// One mock for the three platforms. Vercel lists two `OLD`s: one of the sync's environment,
    /// one that also serves development (the team's own). SSM checks SigV4 with s3-proto's
    /// verifier, and has no parameter to delete.
    async fn mock() -> (String, Seen) {
        async fn any(State(seen): State<Seen>, method: Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes) -> (StatusCode, axum::Json<Json>) {
            let pq = uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
            // A form (Google's token request) is kept as its text.
            seen.lock().unwrap().push((method.to_string(), pq.clone(), serde_json::from_slice(&body).unwrap_or_else(|_| Json::String(String::from_utf8_lossy(&body).into()))));
            // Google: the token endpoint, then Secret Manager (OLD is roll's, NEW doesn't exist yet).
            // DigitalOcean: an app whose `web` service has OLD and KEEP.
            if pq == "/v2/apps/app-1" && method == Method::GET {
                return (StatusCode::OK, axum::Json(json!({ "app": { "spec": { "name": "shop", "services": [{ "name": "web", "envs": [
                    { "key": "OLD", "value": "EV[1:abc]", "type": "SECRET" },
                    { "key": "KEEP", "value": "EV[1:def]", "type": "SECRET" },
                ] }] } } })));
            }
            // Terraform Cloud: OLD is roll's, THEIRS isn't.
            if pq == "/api/v2/workspaces/ws-abc/vars" && method == Method::GET {
                return (StatusCode::OK, axum::Json(json!({ "data": [
                    { "id": "var-old", "attributes": { "key": "OLD", "category": "env", "description": "managed by roll secrets" } },
                    { "id": "var-theirs", "attributes": { "key": "THEIRS", "category": "env", "description": "" } },
                ] })));
            }
            // Bitbucket: OLD exists (by uuid), NEW doesn't.
            if pq.starts_with("/2.0/repositories/acme/web/pipelines_config/variables") && method == Method::GET {
                return (StatusCode::OK, axum::Json(json!({ "values": [{ "uuid": "{old-1}", "key": "OLD", "secured": true }, { "uuid": "{theirs-1}", "key": "THEIRS", "secured": false }] })));
            }
            // Azure DevOps: shop-production holds OLD (roll's, synced before), the team's KEEP (a
            // secret: no value comes back) and PLAIN; signed in with the PAT or an Entra token.
            if let Some(rest) = pq.strip_prefix("/acme/") {
                let auth = headers.get("authorization").and_then(|a| a.to_str().ok()).unwrap_or_default();
                if auth != "Basic OmFkby1wYXQtdGVzdA==" && auth != "Bearer akv.test" {
                    // What a refused PAT gets: a sign-in page.
                    return (StatusCode::NON_AUTHORITATIVE_INFORMATION, axum::Json(Json::Null));
                }
                return match (method.as_str(), rest) {
                    ("GET", "shop/_apis/distributedtask/variablegroups?groupName=shop-production&api-version=7.1") => (StatusCode::OK, axum::Json(json!({ "count": 2, "value": [
                        { "id": 8, "name": "shop-production-old", "type": "Vsts", "variables": {} },
                        { "id": 7, "name": "shop-production", "type": "Vsts", "description": "the shop's",
                          "variables": { "OLD": { "value": null, "isSecret": true }, "KEEP": { "value": null, "isSecret": true }, "PLAIN": { "value": "x" } },
                          "variableGroupProjectReferences": [{ "name": "shop-production", "projectReference": { "id": "00000000-0000-0000-0000-0000000000aa", "name": "shop" } }] },
                    ] }))),
                    ("GET", "shop/_apis/distributedtask/variablegroups?groupName=shop-staging&api-version=7.1") => (StatusCode::OK, axum::Json(json!({ "count": 1, "value": [
                        { "id": 9, "name": "shop-staging", "type": "Vsts",
                          "variables": { "OLD": { "value": null, "isSecret": true }, "PLAIN": { "value": "x" } },
                          "variableGroupProjectReferences": [{ "name": "shop-staging", "projectReference": { "id": "00000000-0000-0000-0000-0000000000aa", "name": "shop" } }] },
                    ] }))),
                    ("PUT", "_apis/distributedtask/variablegroups/7?api-version=7.1") => (StatusCode::OK, axum::Json(json!({ "id": 7 }))),
                    ("PUT", "_apis/distributedtask/variablegroups/9?api-version=7.1") => (StatusCode::OK, axum::Json(json!({ "id": 9 }))),
                    _ => (StatusCode::NOT_FOUND, axum::Json(json!({ "typeKey": "VariableGroupNotFoundException", "message": "no" }))),
                };
            }
            // Azure: sign-in, then Key Vault (OLD is roll's, NEW doesn't exist yet).
            if pq == "/contoso.onmicrosoft.com/oauth2/v2.0/token" {
                return (StatusCode::OK, axum::Json(json!({ "access_token": "akv.test", "token_type": "Bearer" })));
            }
            if pq.starts_with("/secrets/") {
                if headers.get("authorization").and_then(|a| a.to_str().ok()) != Some("Bearer akv.test") {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": { "code": "Unauthorized" } })));
                }
                return match (method.as_str(), pq.as_str()) {
                    ("GET", "/secrets/NEW?api-version=7.4") => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "code": "SecretNotFound" } }))),
                    ("GET", "/secrets/OLD?api-version=7.4") => (StatusCode::OK, axum::Json(json!({ "tags": { "managed-by": "roll-secrets" } }))),
                    _ => (StatusCode::OK, axum::Json(json!({}))),
                };
            }
            if pq == "/token" {
                return (StatusCode::OK, axum::Json(json!({ "access_token": "ya29.test", "expires_in": 3600 })));
            }
            if let Some(rest) = pq.strip_prefix("/v1/projects/shop-prod/secrets") {
                if headers.get("authorization").and_then(|a| a.to_str().ok()) != Some("Bearer ya29.test") {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": { "status": "UNAUTHENTICATED" } })));
                }
                return match (method.as_str(), rest) {
                    ("GET", "/NEW") => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "status": "NOT_FOUND" } }))),
                    ("GET", "/OLD") => (StatusCode::OK, axum::Json(json!({ "labels": { "managed-by": "roll-secrets" } }))),
                    _ => (StatusCode::OK, axum::Json(json!({}))),
                };
            }
            if let Some(target) = headers.get("x-amz-target") {
                use roll_crypto::sha2::{Digest, Sha256};
                let hs: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string())).collect();
                let hs: Vec<(&str, &str)> = hs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                let req = s3_proto::sigv4::Request { method: method.as_str(), path: uri.path(), query: uri.query().unwrap_or(""), headers: &hs };
                let hash: String = Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
                let target = target.to_str().unwrap();
                let service = if target.starts_with("secretsmanager.") { "secretsmanager" } else { "ssm" };
                // An IAM user's keys, or a role's session whose token is signed too.
                let secret = |ak: &str| match ak {
                    "AKIATEST" => Some("aws-secret".to_string()),
                    "ASIAFAKE" => Some("fake-session-secret".to_string()),
                    _ => None,
                };
                let verified = s3_proto::sigv4::authenticate_service(&req, chrono::Utc::now().timestamp(), service, &hash, secret);
                let auth = headers.get("authorization").and_then(|a| a.to_str().ok()).unwrap_or_default();
                let token = headers.get("x-amz-security-token").and_then(|t| t.to_str().ok());
                let session_ok = !auth.contains("Credential=ASIAFAKE/") || (token == Some("fake-session-token") && auth.contains("x-amz-security-token"));
                if !matches!(verified, Ok(Some(_))) || !session_ok {
                    return (StatusCode::FORBIDDEN, axum::Json(json!({ "__type": "InvalidSignatureException", "message": "no" })));
                }
                let asked: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
                return match target {
                    // The team's own parameter: written over only when asked to overwrite.
                    "AmazonSSM.PutParameter" if asked["Name"] == "/shop/production/THEIRS" && asked["Overwrite"] == false => (StatusCode::BAD_REQUEST, axum::Json(json!({ "__type": "com.amazonaws.ssm#ParameterAlreadyExists", "message": "exists" }))),
                    "AmazonSSM.DeleteParameter" => (StatusCode::BAD_REQUEST, axum::Json(json!({ "__type": "com.amazonaws.ssm#ParameterNotFound", "message": "gone" }))),
                    // Secrets Manager: someone else's secret exists untagged; ours doesn't yet.
                    "secretsmanager.DescribeSecret" if asked["SecretId"] == "theirs/production" => (StatusCode::OK, axum::Json(json!({ "Name": "theirs/production", "Tags": [] }))),
                    // Roll's, replicated to us-west-2 and ap-south-1.
                    "secretsmanager.DescribeSecret" if asked["SecretId"] == "shop/replicated" => (StatusCode::OK, axum::Json(json!({
                        "Name": "shop/replicated", "Tags": [{ "Key": "managed-by", "Value": "roll-secrets" }],
                        "ReplicationStatus": [{ "Region": "us-west-2", "Status": "InSync" }, { "Region": "ap-south-1", "Status": "InSync" }],
                    }))),
                    "secretsmanager.DescribeSecret" => (StatusCode::BAD_REQUEST, axum::Json(json!({ "__type": "ResourceNotFoundException", "message": "no" }))),
                    _ => (StatusCode::OK, axum::Json(json!({ "Version": 1 }))),
                };
            }
            // A variable named NEW doesn't exist yet anywhere; THEIRS is the team's own.
            if method == Method::GET && uri.path().ends_with("/NEW") {
                return (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "not found" })));
            }
            if method == Method::GET {
                // Vercel's list, which Heroku reads as its config vars (by name) too.
                let envs = json!({ "envs": [
                    { "id": "env_old", "key": "OLD", "target": ["production"] },
                    { "id": "env_theirs", "key": "OLD", "target": ["production", "development"] },
                    { "id": "env_their_own", "key": "THEIRS", "target": ["production"] },
                ], "THEIRS": "their-value" });
                return (StatusCode::OK, axum::Json(envs));
            }
            (StatusCode::OK, axum::Json(json!({ "success": true })))
        }
        let seen: Seen = Default::default();
        let app = axum::Router::new().fallback(any).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    /// Check `target`, then push `NEW` and remove `OLD` (which the sync made) with `credentials`,
    /// on a blocking thread as the store does.
    async fn push(t: Arc<dyn SyncTarget>, target: Json, credentials: &[(&str, &str)]) -> Result<()> {
        push_as(t, target, credentials, None).await
    }

    /// A role's session, as roll-secrets assumes one for a push: obviously fake.
    fn session() -> roll_secrets::aws::Session {
        roll_secrets::aws::Session { access_key_id: Value::new("ASIAFAKE"), secret_access_key: Value::new("fake-session-secret"), session_token: Value::new("fake-session-token"), expires_at: 0 }
    }

    /// [`push`], signed in as the project's AWS role when `aws` is given.
    async fn push_as(t: Arc<dyn SyncTarget>, target: Json, credentials: &[(&str, &str)], aws: Option<roll_secrets::aws::Session>) -> Result<()> {
        push_names(t, target, credentials, aws, ("NEW", "v-123"), "OLD", "OLD").await.0
    }

    /// The pushing sync's mark ([`Push::mark`]).
    const MARK: &str = "0123456789abcdef0123456789abcdef";

    /// Check `target`, then push `set` (changed) and remove `gone`, as a sync that made `made`.
    async fn push_names(t: Arc<dyn SyncTarget>, target: Json, credentials: &[(&str, &str)], aws: Option<roll_secrets::aws::Session>, set: (&str, &str), gone: &str, made: &str) -> (Result<()>, Arc<roll_secrets::syncs::Owned>) {
        let credentials: BTreeMap<String, Value> = credentials.iter().map(|(k, v)| (k.to_string(), Value::new(v.to_string()))).collect();
        let owned = Arc::new(roll_secrets::syncs::Owned::new([made.to_string()]));
        let (set, gone, held) = ((set.0.to_string(), set.1.to_string()), gone.to_string(), owned.clone());
        let pushed = tokio::task::spawn_blocking(move || {
            t.check("prj_1", &BTreeSet::new(), &target)?;
            let values = BTreeMap::from([(set.0.clone(), Value::new(set.1))]);
            let (changed, removed) = (vec![set.0], vec![gone]);
            let p = Push {
                sync: "syn_1",
                project: "prj_1",
                resources: &BTreeSet::new(),
                environment: "production",
                path: "/",
                digest: "d",
                at: 0,
                values: &values,
                changed: &changed,
                removed: &removed,
                secret: None,
                credentials: &credentials,
                aws: aws.as_ref(),
                cloud_token: None,
                owned: &held,
                mark: MARK,
            };
            t.push(&target, &p)
        })
        .await
        .unwrap();
        (pushed, owned)
    }

    /// #1839's rule on every kind that keeps no mark of its own: a variable the sync didn't make
    /// (the team's `THEIRS`) is never written over, and one it didn't make is never deleted
    /// (`ALSO_THEIRS`); the key is named under "not synced". Parameter Store is asked to write it
    /// only if none exists, and refuses.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_token_kind_leaves_a_variable_it_didnt_make_alone() {
        let (base, seen) = mock().await;
        fn kind(t: impl SyncTarget + 'static, target: Json) -> (Arc<dyn SyncTarget>, Json) {
            (Arc::new(t), target)
        }
        let kinds = [
            kind(Vercel(http(&base)), json!({ "project": "shop-web", "target": ["production"], "token_key": "T" })),
            kind(Render(http(&base)), json!({ "service": "srv-abc", "token_key": "T" })),
            kind(Netlify(http(&base)), json!({ "account": "acme", "site": "site-1", "token_key": "T" })),
            kind(Heroku(http(&base)), json!({ "app": "shop-web", "token_key": "T" })),
            kind(CircleCi(http(&base)), json!({ "project": "gh/acme/web", "token_key": "T" })),
            kind(Bitbucket(http(&base)), json!({ "workspace": "acme", "repo": "web", "token_key": "T" })),
            kind(GitLab { allow_private: true }, json!({ "base_url": base, "project": "acme/web", "token_key": "T" })),
            kind(Ssm(http(&base)), json!({ "region": "eu-west-1", "prefix": "/shop/production/", "access_key_id_key": "AK", "secret_access_key_key": "SK" })),
        ];
        let creds = [("T", "fake-token"), ("AK", "AKIATEST"), ("SK", "aws-secret")];
        for (kind, target) in kinds {
            let name = kind.kind().to_string();
            seen.lock().unwrap().clear();
            let (pushed, owned) = push_names(kind, target, &creds, None, ("THEIRS", "fake-roll-value"), "ALSO_THEIRS", "OLD").await;
            pushed.unwrap_or_else(|e| panic!("{name}: {e}"));
            let refused = owned.refused();
            assert!(!owned.owns("THEIRS") && refused["THEIRS"].contains("roll didn't make it"), "{name}: {refused:?}");
            for (method, path, body) in seen.lock().unwrap().iter().filter(|(m, ..)| m != "GET") {
                let touches = path.contains("THEIRS") || body.to_string().contains("THEIRS");
                assert!(!touches || body["Overwrite"] == false, "{name}: {method} {path} {body}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn google_secret_manager_signs_in_as_the_service_account_and_writes_only_its_own_secrets() {
        use rsa::pkcs8::{EncodePrivateKey, LineEnding};
        use rsa::signature::Verifier;
        let (base, seen) = mock().await;
        // A key made now: the repository holds none.
        let private = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let pem = private.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        let sa = json!({ "type": "service_account", "client_email": "sync@shop-prod.iam.gserviceaccount.com", "private_key": pem, "token_uri": "https://attacker.example/token" }).to_string();
        let t = json!({ "project": "shop-prod", "service_account_key": "GCP_SYNC_KEY" });
        push(Arc::new(GoogleSecrets(http(&base))), t, &[("GCP_SYNC_KEY", &sa)]).await.unwrap();
        let calls: Vec<(String, String, Json)> = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            route,
            [
                ("POST", "/token"),
                ("GET", "/v1/projects/shop-prod/secrets/NEW"),
                ("POST", "/v1/projects/shop-prod/secrets?secretId=NEW"),
                ("POST", "/v1/projects/shop-prod/secrets/NEW:addVersion"),
                ("GET", "/v1/projects/shop-prod/secrets/OLD"),
                ("DELETE", "/v1/projects/shop-prod/secrets/OLD"),
            ]
        );
        assert_eq!(calls[2].2["labels"], json!({ "managed-by": "roll-secrets", "roll-sync": MARK }));
        assert_eq!(calls[3].2["payload"]["data"], "di0xMjM=", "base64 of v-123");
        // The token request is a JWT the service account's key signed (RS256), for Google's endpoint.
        let form = calls[0].2.as_str().unwrap();
        let jwt = form.split("assertion=").nth(1).unwrap();
        let (signed, sig) = jwt.rsplit_once('.').unwrap();
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let key = rsa::pkcs1v15::VerifyingKey::<roll_crypto::sha2::Sha256>::new(private.to_public_key());
        key.verify(signed.as_bytes(), &rsa::pkcs1v15::Signature::try_from(b64.decode(sig).unwrap().as_slice()).unwrap()).expect("RS256 by the service account");
        let claims: Json = serde_json::from_slice(&b64.decode(signed.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!((claims["iss"].as_str(), claims["aud"].as_str()), (Some("sync@shop-prod.iam.gserviceaccount.com"), Some(format!("{base}/token").as_str())));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn azure_key_vault_signs_in_with_the_client_secret_and_writes_only_its_own_secrets() {
        let (base, seen) = mock().await;
        let t = json!({ "vault": "shop-prod", "tenant_id": "contoso.onmicrosoft.com", "client_id": "app-1", "client_secret_key": "AZURE_SECRET" });
        push(Arc::new(AzureKeyVault(http(&base))), t, &[("AZURE_SECRET", "s3cret&=")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            route,
            [
                ("POST", "/contoso.onmicrosoft.com/oauth2/v2.0/token"),
                ("GET", "/secrets/NEW?api-version=7.4"),
                ("PUT", "/secrets/NEW?api-version=7.4"),
                ("GET", "/secrets/OLD?api-version=7.4"),
                ("DELETE", "/secrets/OLD?api-version=7.4"),
            ]
        );
        assert!(calls[0].2.as_str().unwrap().contains("client_secret=s3cret%26%3D&scope=https%3A%2F%2Fvault.azure.net%2F.default"), "{}", calls[0].2);
        assert_eq!((calls[2].2["value"].as_str(), calls[2].2["tags"].clone()), (Some("v-123"), json!({ "managed-by": "roll-secrets", "roll-sync": MARK })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn azure_devops_writes_a_group_of_its_own_and_refuses_one_with_secrets_it_doesnt_manage() {
        let (base, seen) = mock().await;
        // A group holding a secret roll doesn't manage (KEEP) is refused, naming it: Azure DevOps never
        // returns a secret's value, so writing the group back could clear it.
        let t = json!({ "organization": "acme", "project": "shop", "group": "shop-production", "token_key": "ADO_PAT" });
        let refused = push(Arc::new(AzureDevOps(http(&base))), t.clone(), &[("ADO_PAT", "ado-pat-test")]).await.unwrap_err().to_string();
        assert!(refused.contains("KEEP") && refused.contains("group of its own") && !refused.contains("v-123"), "{refused}");
        assert!(seen.lock().unwrap().iter().all(|(m, _, _)| m != "PUT"), "nothing written");
        // A group of roll's own: OLD is gone, every roll value is sent with its value, PLAIN goes back as it came.
        seen.lock().unwrap().clear();
        let staging = json!({ "organization": "acme", "project": "shop", "group": "shop-staging", "token_key": "ADO_PAT" });
        push(Arc::new(AzureDevOps(http(&base))), staging, &[("ADO_PAT", "ado-pat-test")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            route,
            [("GET", "/acme/shop/_apis/distributedtask/variablegroups?groupName=shop-staging&api-version=7.1"), ("PUT", "/acme/_apis/distributedtask/variablegroups/9?api-version=7.1")]
        );
        let put = &calls[1].2;
        assert_eq!(put["variables"], json!({ "PLAIN": { "value": "x" }, "NEW": { "value": "v-123", "isSecret": true } }));
        assert_eq!((put["name"].as_str(), put["variableGroupProjectReferences"][0]["projectReference"]["name"].as_str()), (Some("shop-staging"), Some("shop")));
        // A refused PAT gets a sign-in page: the error says so, and holds neither token nor value.
        let refused = push(Arc::new(AzureDevOps(http(&base))), t, &[("ADO_PAT", "wrong-pat")]).await.unwrap_err().to_string();
        assert!(refused.contains("203") && !refused.contains("wrong-pat") && !refused.contains("v-123"), "{refused}");
        // Or as a service principal, for Azure DevOps' own resource.
        seen.lock().unwrap().clear();
        let sp = json!({ "organization": "acme", "project": "shop", "group": "shop-staging", "tenant_id": "contoso.onmicrosoft.com", "client_id": "app-1", "client_secret_key": "ADO_SECRET" });
        push(Arc::new(AzureDevOps(http(&base))), sp, &[("ADO_SECRET", "sp-secret-test")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        assert!(calls[0].2.as_str().unwrap().contains("scope=499b84ac-1321-427f-aa17-267ca6975798%2F.default"), "{}", calls[0].2);
        assert_eq!(calls.len(), 3);
        for bad in [json!({ "organization": "evil.com/x", "project": "shop", "group": "g", "token_key": "K" }), json!({ "organization": "acme", "project": "shop", "group": "g*", "token_key": "K" })] {
            assert!(AzureDevOps(http(&base)).check("p", &BTreeSet::new(), &bad).is_err(), "{bad}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn circleci_posts_changed_variables_and_deletes_removed_ones() {
        let (base, seen) = mock().await;
        push(Arc::new(CircleCi(http(&base))), json!({ "project": "gh/acme/web", "token_key": "CIRCLECI_TOKEN" }), &[("CIRCLECI_TOKEN", "cc")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(route, [("GET", "/project/gh/acme/web/envvar/NEW"), ("POST", "/project/gh/acme/web/envvar"), ("DELETE", "/project/gh/acme/web/envvar/OLD")]);
        assert_eq!(calls[1].2, json!({ "name": "NEW", "value": "v-123" }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bitbucket_lists_by_uuid_creates_secured_variables_and_deletes_removed_ones() {
        let (base, seen) = mock().await;
        push(Arc::new(Bitbucket(http(&base))), json!({ "workspace": "acme", "repo": "web", "token_key": "BB" }), &[("BB", "bb")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        let vars = "/2.0/repositories/acme/web/pipelines_config/variables";
        assert_eq!(route, [("GET", format!("{vars}?pagelen=100").as_str()), ("POST", vars), ("DELETE", format!("{vars}/%7Bold-1%7D").as_str())]);
        assert_eq!(calls[1].2, json!({ "key": "NEW", "value": "v-123", "secured": true }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn terraform_cloud_writes_sensitive_variables_and_only_its_own() {
        let (base, seen) = mock().await;
        push(Arc::new(TerraformCloud(http(&base))), json!({ "workspace_id": "ws-abc", "token_key": "TFC" }), &[("TFC", "tfc")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(route, [("GET", "/api/v2/workspaces/ws-abc/vars"), ("POST", "/api/v2/workspaces/ws-abc/vars"), ("DELETE", "/api/v2/workspaces/ws-abc/vars/var-old")]);
        assert_eq!(calls[1].2["data"]["attributes"], json!({ "key": "NEW", "value": "v-123", "category": "env", "sensitive": true, "description": format!("managed by roll secrets (roll-sync {MARK})") }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn digitalocean_changes_only_the_synced_keys_in_a_components_spec() {
        let (base, seen) = mock().await;
        push(Arc::new(DigitalOcean(http(&base))), json!({ "app": "app-1", "component": "web", "token_key": "DO" }), &[("DO", "dop")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(route, [("GET", "/v2/apps/app-1"), ("PUT", "/v2/apps/app-1")]);
        assert_eq!(
            calls[1].2["spec"]["services"][0]["envs"],
            json!([{ "key": "KEEP", "value": "EV[1:def]", "type": "SECRET" }, { "key": "NEW", "value": "v-123", "scope": "RUN_AND_BUILD_TIME", "type": "SECRET" }])
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn heroku_sets_changed_and_removes_gone_config_vars_in_one_patch() {
        let (base, seen) = mock().await;
        push(Arc::new(Heroku(http(&base))), json!({ "app": "shop-web", "token_key": "HEROKU_API_KEY" }), &[("HEROKU_API_KEY", "hk")]).await.unwrap();
        let (method, path, body) = seen.lock().unwrap().last().unwrap().clone();
        assert_eq!((method.as_str(), path.as_str(), body), ("PATCH", "/apps/shop-web/config-vars", json!({ "NEW": "v-123", "OLD": null })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn aws_secrets_manager_creates_one_tagged_json_secret_and_never_replaces_anothers() {
        let (base, seen) = mock().await;
        let t = |name: &str| json!({ "region": "us-east-1", "secret_name": name, "access_key_id_key": "AK", "secret_access_key_key": "SK" });
        let creds = [("AK", "AKIATEST"), ("SK", "aws-secret")];
        push(Arc::new(SecretsManager(http(&base))), t("shop/production"), &creds).await.expect("signed for secretsmanager, created");
        let created = seen.lock().unwrap().last().unwrap().2.clone();
        assert_eq!((created["Name"].as_str(), created["Tags"].clone()), (Some("shop/production"), json!([{ "Key": "managed-by", "Value": "roll-secrets" }, { "Key": "roll-sync", "Value": MARK }])));
        assert_eq!(serde_json::from_str::<Json>(created["SecretString"].as_str().unwrap()).unwrap(), json!({ "NEW": "v-123" }));
        let theirs = push(Arc::new(SecretsManager(http(&base))), t("theirs/production"), &creds).await.unwrap_err().to_string();
        assert!(theirs.contains("roll didn't create it"), "{theirs}");
    }

    fn http(base: &str) -> Http {
        Http::with_bases(base, base, Some(base), base, base)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn vercel_upserts_encrypted_and_deletes_only_its_own_environments_variables() {
        let (base, seen) = mock().await;
        let t = json!({ "project": "shop-web", "team": "team_1", "target": ["production"], "token_key": "VERCEL_TOKEN" });
        let missing = push(Arc::new(Vercel(http(&base))), t.clone(), &[]).await.unwrap_err().to_string();
        assert!(missing.contains("VERCEL_TOKEN"), "{missing}");
        push(Arc::new(Vercel(http(&base))), t, &[("VERCEL_TOKEN", "vtok")]).await.unwrap();
        {
            let seen = seen.lock().unwrap();
            // Listed first: NEW is no variable of the team's.
            assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("GET", "/v10/projects/shop-web/env?teamId=team_1"));
            assert_eq!((seen[1].0.as_str(), seen[1].1.as_str()), ("POST", "/v10/projects/shop-web/env?teamId=team_1&upsert=true"));
            assert_eq!(seen[1].2, json!([{ "key": "NEW", "value": "v-123", "type": "encrypted", "target": ["production"] }]));
            let deleted: Vec<&str> = seen.iter().filter(|s| s.0 == "DELETE").map(|s| s.1.as_str()).collect();
            assert_eq!(deleted, ["/v9/projects/shop-web/env/env_old?teamId=team_1"]);
        }
        // Vercel's `sensitive` type, which nobody reads back: for every name when asked (production
        // and preview only), and by default for a name that says it's a credential.
        let (base, seen) = mock().await;
        let all = json!({ "project": "shop-web", "target": ["production"], "token_key": "VERCEL_TOKEN", "sensitive": "all" });
        push(Arc::new(Vercel(http(&base))), all, &[("VERCEL_TOKEN", "vtok")]).await.unwrap();
        assert_eq!(seen.lock().unwrap()[1].2[0]["type"], "sensitive");
        let t = Vercel(http(&base)).target(&json!({ "project": "shop-web", "target": ["production"], "token_key": "VERCEL_TOKEN" })).unwrap();
        assert_eq!((t.kind_of("STRIPE_SECRET_KEY"), t.kind_of("API_URL")), ("sensitive", "encrypted"));
        let dev = json!({ "project": "shop-web", "target": ["production", "development"], "token_key": "VERCEL_TOKEN", "sensitive": "all" });
        assert!(Vercel(http(&base)).check("prj_1", &BTreeSet::new(), &dev).unwrap_err().to_string().contains("production and preview only"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cloudflare_puts_secret_text_and_deletes_removed_names() {
        let (base, seen) = mock().await;
        let t = json!({ "account": "acc1", "script": "shop-api", "token_key": "CLOUDFLARE_API_TOKEN" });
        push(Arc::new(Cloudflare(http(&base))), t, &[("CLOUDFLARE_API_TOKEN", "cftok")]).await.unwrap();
        let seen = seen.lock().unwrap();
        let path = "/client/v4/accounts/acc1/workers/scripts/shop-api/secrets";
        assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("GET", path));
        assert_eq!((seen[1].0.as_str(), seen[1].1.as_str(), &seen[1].2), ("PUT", path, &json!({ "name": "NEW", "text": "v-123", "type": "secret_text" })));
        assert_eq!((seen[2].0.as_str(), seen[2].1.as_str()), ("DELETE", format!("{path}/OLD").as_str()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn kubernetes_creates_then_replaces_its_own_secret_and_never_anyone_elses() {
        // A cluster with one Secret store: `theirs` is someone's own (no roll label).
        type Store = Arc<Mutex<BTreeMap<String, Json>>>;
        async fn api(State(store): State<Store>, method: Method, uri: Uri, body: axum::body::Bytes) -> (StatusCode, axum::Json<Json>) {
            let name = uri.path().rsplit('/').next().unwrap_or_default().to_string();
            let mut store = store.lock().unwrap();
            match method {
                Method::GET => match store.get(&name) {
                    Some(s) => (StatusCode::OK, axum::Json(s.clone())),
                    None => (StatusCode::NOT_FOUND, axum::Json(json!({ "kind": "Status", "reason": "NotFound" }))),
                },
                _ => {
                    let mut s: Json = serde_json::from_slice(&body).unwrap();
                    s["metadata"]["resourceVersion"] = json!(format!("{}", store.len() + 1));
                    store.insert(s["metadata"]["name"].as_str().unwrap().to_string(), s.clone());
                    (StatusCode::OK, axum::Json(s))
                }
            }
        }
        let store: Store = Arc::new(Mutex::new(BTreeMap::from([("theirs".to_string(), json!({ "metadata": { "name": "theirs", "labels": {} } }))])));
        let app = axum::Router::new().fallback(api).with_state(store.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let k = || Arc::new(Kubernetes { allow_private: true });
        let t = |name: &str| json!({ "server": base, "namespace": "shop", "secret": name, "token_key": "KUBE_TOKEN" });
        push(k(), t("shop-env"), &[("KUBE_TOKEN", "sa-token")]).await.unwrap();
        push(k(), t("shop-env"), &[("KUBE_TOKEN", "sa-token")]).await.unwrap();
        let s = store.lock().unwrap()["shop-env"].clone();
        assert_eq!((s["data"].clone(), s["metadata"]["labels"][K8S_OWNER.0].as_str()), (json!({ "NEW": "di0xMjM=" }), Some("roll-secrets")));
        let theirs = push(k(), t("theirs"), &[("KUBE_TOKEN", "sa-token")]).await.unwrap_err().to_string();
        assert!(theirs.contains("roll didn't create it") && !theirs.contains("v-123"), "{theirs}");
        assert!(Kubernetes { allow_private: false }.check("p", &BTreeSet::new(), &t("shop-env")).is_err(), "a private address");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn render_and_netlify_set_each_changed_variable_and_delete_removed_ones() {
        let (base, seen) = mock().await;
        push(Arc::new(Render(http(&base))), json!({ "service": "srv-abc", "token_key": "RENDER_API_KEY" }), &[("RENDER_API_KEY", "rnd")]).await.unwrap();
        push(Arc::new(Netlify(http(&base))), json!({ "account": "acme", "site": "site-1", "context": "production", "token_key": "NETLIFY_AUTH_TOKEN" }), &[("NETLIFY_AUTH_TOKEN", "nfp")]).await.unwrap();
        let seen = seen.lock().unwrap();
        let calls: Vec<(&str, &str)> = seen.iter().map(|s| (s.0.as_str(), s.1.as_str())).collect();
        assert_eq!(
            calls,
            [
                ("GET", "/v1/services/srv-abc/env-vars/NEW"),
                ("PUT", "/v1/services/srv-abc/env-vars/NEW"),
                ("DELETE", "/v1/services/srv-abc/env-vars/OLD"),
                ("GET", "/api/v1/accounts/acme/env/NEW?site_id=site-1"),
                ("PATCH", "/api/v1/accounts/acme/env/NEW?site_id=site-1"),
                ("DELETE", "/api/v1/accounts/acme/env/OLD?site_id=site-1"),
            ]
        );
        assert_eq!((seen[1].2.clone(), seen[4].2.clone()), (json!({ "value": "v-123" }), json!({ "context": "production", "value": "v-123" })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fly_and_railway_send_graphql_mutations_with_the_right_auth() {
        assert_eq!(fly_auth("FlyV1 fm2_abc,fm1r_def"), "FlyV1 fm2_abc,fm1r_def");
        assert_eq!(fly_auth("personal-oauth-token"), "Bearer personal-oauth-token");
        let (base, seen) = mock().await;
        push(Arc::new(Fly(http(&base))), json!({ "app": "shop-api", "token_key": "FLY_API_TOKEN" }), &[("FLY_API_TOKEN", "fm2_tok")]).await.unwrap();
        push(Arc::new(Railway(http(&base))), json!({ "project": "p1", "environment": "e1", "service": "s1", "token_key": "RAILWAY_TOKEN" }), &[("RAILWAY_TOKEN", "rw")]).await.unwrap();
        let seen = seen.lock().unwrap();
        let paths: Vec<&str> = seen.iter().map(|s| s.1.as_str()).collect();
        // Each lists the names first (NEW is no one's yet), then sets and unsets.
        assert_eq!(paths, ["/graphql", "/graphql", "/graphql", "/graphql/v2", "/graphql/v2", "/graphql/v2"]);
        assert_eq!(seen[0].2["variables"], json!({ "appName": "shop-api" }));
        assert_eq!(seen[1].2["variables"]["input"], json!({ "appId": "shop-api", "secrets": [{ "key": "NEW", "value": "v-123" }] }));
        assert_eq!(seen[2].2["variables"]["input"], json!({ "appId": "shop-api", "keys": ["OLD"] }));
        assert_eq!(seen[3].2["variables"], json!({ "p": "p1", "e": "e1", "s": "s1" }));
        assert_eq!(seen[4].2["variables"]["input"], json!({ "projectId": "p1", "environmentId": "e1", "serviceId": "s1", "variables": { "NEW": "v-123" } }));
        assert_eq!(seen[5].2["variables"]["input"]["name"], "OLD");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn gitlab_updates_or_creates_scoped_masked_variables_and_deletes_removed_ones() {
        let (base, seen) = mock().await;
        let t = json!({ "base_url": base, "project": "acme/web", "environment_scope": "production", "token_key": "GITLAB_TOKEN" });
        push(Arc::new(GitLab { allow_private: true }), t, &[("GITLAB_TOKEN", "glpat-x")]).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("GET", "/api/v4/projects/acme%2Fweb/variables/NEW?filter[environment_scope]=production"));
        assert_eq!((seen[1].0.as_str(), seen[1].1.as_str()), ("PUT", "/api/v4/projects/acme%2Fweb/variables/NEW?filter[environment_scope]=production"));
        assert_eq!(seen[1].2, json!({ "key": "NEW", "value": "v-123", "environment_scope": "production", "masked": false, "raw": true }));
        assert_eq!((seen[2].0.as_str(), seen[2].1.as_str()), ("DELETE", "/api/v4/projects/acme%2Fweb/variables/OLD?filter[environment_scope]=production"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ssm_puts_signed_secure_strings_and_a_missing_parameter_counts_as_deleted() {
        let (base, seen) = mock().await;
        let t = json!({ "region": "eu-west-1", "prefix": "/shop/production/", "access_key_id_key": "AK", "secret_access_key_key": "SK", "kms_key_id": "alias/shop" });
        push(Arc::new(Ssm(http(&base))), t.clone(), &[("AK", "AKIATEST"), ("SK", "aws-secret")]).await.expect("signed as s3-proto's verifier checks");
        let put = seen.lock().unwrap()[0].2.clone();
        // NEW isn't the sync's yet: written only if no parameter of the name exists.
        assert_eq!(put, json!({ "Name": "/shop/production/NEW", "Value": "v-123", "Type": "SecureString", "Overwrite": false, "Tier": "Standard", "KeyId": "alias/shop" }));
        let wrong = push(Arc::new(Ssm(http(&base))), t, &[("AK", "AKIATEST"), ("SK", "not-it")]).await.unwrap_err().to_string();
        assert!(wrong.contains("InvalidSignatureException") && !wrong.contains("not-it") && !wrong.contains("v-123"), "{wrong}");
        let host_in_region = json!({ "region": "evil.com/x", "prefix": "/a/", "access_key_id_key": "AK", "secret_access_key_key": "SK" });
        assert!(Ssm(http(&base)).check("p", &BTreeSet::new(), &host_in_region).is_err());
    }

    /// `role`: the push signs with the project role's session (its token signed too), and the
    /// sync names no key to keep; keys are what health flags.
    #[tokio::test(flavor = "multi_thread")]
    async fn aws_ssm_with_a_role_signs_with_the_session_and_keeps_no_key() {
        let (base, seen) = mock().await;
        let ssm = || Arc::new(Ssm(http(&base)));
        let t = json!({ "region": "eu-west-1", "prefix": "/shop/production/", "role": "parameters" });
        assert_eq!((ssm().aws_role(&t), ssm().credentials(&t), ssm().stored_cloud_key(&t)), (Some("parameters".into()), vec![], None));
        push_as(ssm(), t.clone(), &[], Some(session())).await.expect("signed with the session and its token");
        assert_eq!(seen.lock().unwrap()[0].2["Name"], "/shop/production/NEW");
        // Without the session's token the signature doesn't hold.
        let mut tokenless = session();
        tokenless.session_token = Value::new("another-token");
        assert!(push_as(ssm(), t, &[], Some(tokenless)).await.unwrap_err().to_string().contains("InvalidSignatureException"));
        let keys = json!({ "region": "eu-west-1", "prefix": "/a/", "access_key_id_key": "AK", "secret_access_key_key": "SK" });
        assert!(ssm().stored_cloud_key(&keys).is_some() && ssm().aws_role(&keys).is_none());
        for neither_or_both in [json!({ "region": "eu-west-1", "prefix": "/a/" }), json!({ "region": "eu-west-1", "prefix": "/a/", "role": "parameters", "access_key_id_key": "AK", "secret_access_key_key": "SK" })] {
            assert!(ssm().check("p", &BTreeSet::new(), &neither_or_both).is_err());
        }
    }

    /// `replica_regions`: a new secret is made with its replicas; roll's own secret gains the
    /// missing regions and loses the ones no longer listed.
    #[tokio::test(flavor = "multi_thread")]
    async fn aws_secrets_manager_keeps_replicas_in_the_listed_regions() {
        let (base, seen) = mock().await;
        let sm = || Arc::new(SecretsManager(http(&base)));
        let t = |name: &str| json!({ "region": "us-east-1", "secret_name": name, "role": "secrets", "replica_regions": "us-west-2, eu-west-1" });
        push_as(sm(), t("shop/production"), &[], Some(session())).await.unwrap();
        let created = seen.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(created["AddReplicaRegions"], json!([{ "Region": "eu-west-1" }, { "Region": "us-west-2" }]));
        seen.lock().unwrap().clear();
        push_as(sm(), t("shop/replicated"), &[], Some(session())).await.unwrap();
        let calls: Vec<Json> = seen.lock().unwrap().iter().map(|(_, _, b)| b.clone()).collect();
        assert_eq!(calls[2], json!({ "SecretId": "shop/replicated", "AddReplicaRegions": [{ "Region": "eu-west-1" }] }));
        assert_eq!(calls[3], json!({ "SecretId": "shop/replicated", "RemoveReplicaRegions": ["ap-south-1"] }));
        assert!(sm().check("p", &BTreeSet::new(), &json!({ "region": "us-east-1", "secret_name": "a", "role": "r", "replica_regions": ["us-east-1"] })).is_err(), "not its own region");
    }

    /// One fake for supabase, cloudflare-pages, azure-app-configuration and vault-kv. A request
    /// without the right credential gets an answer that quotes it and a value back, which no error
    /// may repeat. App Configuration has `shop:OLD` (roll's) and `shop:THEIRS` (not); Vault has
    /// `theirs/app` (not roll's), and keeps the metadata roll writes.
    async fn fake_more() -> (String, Seen) {
        type Marks = Arc<Mutex<BTreeMap<String, Json>>>;
        async fn any(State((seen, marks)): State<(Seen, Marks)>, method: Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes) -> (StatusCode, axum::Json<Json>) {
            let pq = uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
            seen.lock().unwrap().push((method.to_string(), pq.clone(), serde_json::from_slice(&body).unwrap_or_else(|_| Json::String(String::from_utf8_lossy(&body).into()))));
            let auth = headers.get("authorization").and_then(|a| a.to_str().ok()).unwrap_or_default().to_string();
            let leak = json!({ "message": format!("refused {auth} with v-123"), "errors": [{ "code": 10000, "message": format!("refused {auth} with v-123") }] });
            if pq.starts_with("/v1/projects/") {
                return if auth == "Bearer sbp_fake_token" { (StatusCode::CREATED, axum::Json(json!({}))) } else { (StatusCode::UNAUTHORIZED, axum::Json(leak)) };
            }
            if pq.starts_with("/client/v4/accounts/") {
                return if auth == "Bearer cf-fake-token" { (StatusCode::OK, axum::Json(json!({ "success": true, "errors": [] }))) } else { (StatusCode::FORBIDDEN, axum::Json(leak)) };
            }
            if pq == "/contoso.onmicrosoft.com/oauth2/v2.0/token" {
                return if String::from_utf8_lossy(&body).contains("client_secret=fake-client-secret") {
                    (StatusCode::OK, axum::Json(json!({ "access_token": "aac.fake", "token_type": "Bearer" })))
                } else {
                    (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": "invalid_client", "error_description": format!("{} v-123", String::from_utf8_lossy(&body)) })))
                };
            }
            if let Some(rest) = pq.strip_prefix("/kv/") {
                if auth != "Bearer aac.fake" {
                    return (StatusCode::UNAUTHORIZED, axum::Json(leak));
                }
                let key = rest.split('?').next().unwrap_or_default();
                return match (method.as_str(), key) {
                    ("GET", "shop%3AOLD") => (StatusCode::OK, axum::Json(json!({ "key": "shop:OLD", "value": "old-v", "tags": { "managed-by": "roll-secrets" } }))),
                    ("GET", "shop%3ATHEIRS") => (StatusCode::OK, axum::Json(json!({ "key": "shop:THEIRS", "value": "their-v", "tags": {} }))),
                    // Another sync's (another environment's, writing to the same store).
                    ("GET", "shop%3ASTAGING") => (StatusCode::OK, axum::Json(json!({ "key": "shop:STAGING", "value": "staging-v", "tags": { "managed-by": "roll-secrets", "roll-sync": "fedcba9876543210fedcba9876543210" } }))),
                    ("GET", _) => (StatusCode::NOT_FOUND, axum::Json(Json::Null)),
                    _ => (StatusCode::OK, axum::Json(json!({}))),
                };
            }
            if let Some(rest) = pq.strip_prefix("/v1/") {
                if rest == "auth/approle/login" {
                    let asked: Json = serde_json::from_slice(&body).unwrap_or_default();
                    return if asked["secret_id"] == "fake-secret-id" { (StatusCode::OK, axum::Json(json!({ "auth": { "client_token": "hvs.fake" } }))) } else { (StatusCode::BAD_REQUEST, axum::Json(json!({ "errors": [format!("invalid secret id {}", asked["secret_id"])] }))) };
                }
                if headers.get("x-vault-token").and_then(|t| t.to_str().ok()) != Some("hvs.fake") {
                    return (StatusCode::FORBIDDEN, axum::Json(json!({ "errors": ["permission denied v-123"] })));
                }
                let mut marks = marks.lock().unwrap();
                if let Some(path) = rest.strip_prefix("secret/metadata/") {
                    return match (method.as_str(), marks.get(path)) {
                        ("GET", Some(m)) => (StatusCode::OK, axum::Json(json!({ "data": { "custom_metadata": m } }))),
                        ("GET", None) => (StatusCode::NOT_FOUND, axum::Json(json!({ "errors": [] }))),
                        _ => {
                            let asked: Json = serde_json::from_slice(&body).unwrap_or_default();
                            marks.insert(path.to_string(), asked["custom_metadata"].clone());
                            (StatusCode::NO_CONTENT, axum::Json(Json::Null))
                        }
                    };
                }
                return (StatusCode::OK, axum::Json(json!({ "data": { "version": 1 } })));
            }
            (StatusCode::NOT_FOUND, axum::Json(Json::Null))
        }
        let seen: Seen = Default::default();
        let marks: Marks = Arc::new(Mutex::new(BTreeMap::from([("theirs/app".to_string(), json!({ "owner": "platform-team" }))])));
        let app = axum::Router::new().fallback(any).with_state((seen.clone(), marks));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    /// The kinds behind the guarded client, pointed at `base` (a loopback mock: private allowed).
    fn guarded(base: &str) -> Guarded {
        Guarded { http: http(base), allow_private: true, supabase: base.into(), azconfig: Some(base.into()) }
    }

    fn routes(seen: &Seen) -> Vec<(String, String)> {
        seen.lock().unwrap().iter().map(|(m, p, _)| (m.clone(), p.clone())).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn supabase_upserts_changed_secrets_deletes_removed_ones_and_refuses_its_reserved_names() {
        let (base, seen) = fake_more().await;
        let t = json!({ "project_ref": "abcdefghijklmnopqrst", "token_key": "SUPABASE_ACCESS_TOKEN" });
        push(Arc::new(Supabase(guarded(&base))), t.clone(), &[("SUPABASE_ACCESS_TOKEN", "sbp_fake_token")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let url = "/v1/projects/abcdefghijklmnopqrst/secrets";
        assert_eq!(routes(&seen), [("GET".to_string(), url.to_string()), ("POST".to_string(), url.to_string()), ("DELETE".to_string(), url.to_string())]);
        assert_eq!((calls[1].2.clone(), calls[2].2.clone()), (json!([{ "name": "NEW", "value": "v-123" }]), json!(["OLD"])));
        let wrong = push(Arc::new(Supabase(guarded(&base))), t, &[("SUPABASE_ACCESS_TOKEN", "sbp_wrong_token")]).await.unwrap_err().to_string();
        assert!(wrong.contains("401") && !wrong.contains("sbp_wrong_token") && !wrong.contains("v-123"), "{wrong}");
        let s = Supabase(guarded(&base));
        assert!(s.refuses("SUPABASE_URL").is_some_and(|w| w.contains("SUPABASE_ is Supabase's own")) && s.refuses("STRIPE_KEY").is_none());
        assert!(s.check("p", &BTreeSet::new(), &json!({ "project_ref": "../../v1/organizations", "token_key": "T" })).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cloudflare_pages_patches_secret_text_and_nulls_removed_variables() {
        let (base, seen) = fake_more().await;
        let t = json!({ "account": "acc1", "project": "shop-web", "environment": "preview", "token_key": "CLOUDFLARE_API_TOKEN" });
        push(Arc::new(CloudflarePages(guarded(&base))), t.clone(), &[("CLOUDFLARE_API_TOKEN", "cf-fake-token")]).await.unwrap();
        let (method, path, body) = seen.lock().unwrap()[1].clone();
        assert_eq!((method.as_str(), path.as_str()), ("PATCH", "/client/v4/accounts/acc1/pages/projects/shop-web"));
        assert_eq!(body, json!({ "deployment_configs": { "preview": { "env_vars": { "NEW": { "type": "secret_text", "value": "v-123" }, "OLD": null } } } }));
        let wrong = push(Arc::new(CloudflarePages(guarded(&base))), t.clone(), &[("CLOUDFLARE_API_TOKEN", "cf-wrong")]).await.unwrap_err().to_string();
        assert!(wrong.contains("403 Forbidden 10000") && !wrong.contains("cf-wrong") && !wrong.contains("v-123"), "{wrong}");
        let mut staging = t;
        staging["environment"] = json!("staging");
        assert!(CloudflarePages(guarded(&base)).check("p", &BTreeSet::new(), &staging).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn azure_app_configuration_signs_in_for_the_store_and_writes_only_its_own_key_values() {
        let (base, seen) = fake_more().await;
        let t = json!({ "store": "shop-config", "label": "production", "prefix": "shop:", "tenant_id": "contoso.onmicrosoft.com", "client_id": "app-1", "client_secret_key": "AZURE_SECRET" });
        push(Arc::new(AzureAppConfig(guarded(&base))), t.clone(), &[("AZURE_SECRET", "fake-client-secret")]).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let at = |k: &str| format!("/kv/shop%3A{k}?label=production&api-version=2023-11-01");
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            route,
            [
                ("POST", "/contoso.onmicrosoft.com/oauth2/v2.0/token"),
                ("GET", at("NEW").as_str()),
                ("PUT", at("NEW").as_str()),
                ("GET", at("OLD").as_str()),
                ("DELETE", at("OLD").as_str()),
            ]
        );
        assert!(calls[0].2.as_str().unwrap().contains("&scope=https%3A%2F%2Fshop-config.azconfig.io%2F.default"), "{}", calls[0].2);
        assert_eq!(calls[2].2, json!({ "value": "v-123", "tags": { "managed-by": "roll-secrets", "roll-sync": MARK } }));
        // Someone's own key-value and another sync's are left alone, named under "not synced"
        // with no value, and the free one still pushes.
        let before = seen.lock().unwrap().len();
        let refused = tokio::task::spawn_blocking({
            let (t, base) = (t.clone(), base.clone());
            move || {
                let values: BTreeMap<String, Value> = ["THEIRS", "STAGING", "FREE"].iter().map(|n| (n.to_string(), Value::new("v-123".to_string()))).collect();
                let creds = BTreeMap::from([("AZURE_SECRET".to_string(), Value::new("fake-client-secret".to_string()))]);
                let changed: Vec<String> = values.keys().cloned().collect();
                let owned = roll_secrets::syncs::Owned::default();
                let p = Push { sync: "syn_1", project: "prj_1", resources: &BTreeSet::new(), environment: "production", path: "/", digest: "d", at: 0, values: &values, changed: &changed, removed: &[], secret: None, credentials: &creds, aws: None, cloud_token: None, owned: &owned, mark: MARK };
                AzureAppConfig(guarded(&base)).push(&t, &p).map(|()| owned.refused())
            }
        })
        .await
        .unwrap()
        .unwrap();
        assert!(refused["THEIRS"].contains("roll didn't create it") && refused["STAGING"].contains("another roll sync made it") && !format!("{refused:?}").contains("v-123"), "{refused:?}");
        let puts: Vec<String> = seen.lock().unwrap()[before..].iter().filter(|(m, ..)| m == "PUT").map(|(_, p, _)| p.clone()).collect();
        assert_eq!(puts, [at("FREE")], "only the free name is written");
        let wrong = push(Arc::new(AzureAppConfig(guarded(&base))), t.clone(), &[("AZURE_SECRET", "not-the-secret")]).await.unwrap_err().to_string();
        assert!(wrong.contains("invalid_client") && !wrong.contains("not-the-secret") && !wrong.contains("v-123"), "{wrong}");
        let mut evil = t;
        evil["store"] = json!("evil.com/x?");
        assert!(AzureAppConfig(guarded(&base)).check("p", &BTreeSet::new(), &evil).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn vault_kv_writes_one_marked_secret_without_removed_keys_and_never_replaces_anothers() {
        let (base, seen) = fake_more().await;
        let t = |path: &str| json!({ "address": base, "path": path, "role_id": "role-1", "secret_id_key": "VAULT_SECRET_ID" });
        let creds = [("VAULT_SECRET_ID", "fake-secret-id")];
        push(Arc::new(VaultKv(guarded(&base))), t("shop/production"), &creds).await.unwrap();
        push(Arc::new(VaultKv(guarded(&base))), t("shop/production"), &creds).await.unwrap();
        let calls = seen.lock().unwrap().clone();
        let route: Vec<(&str, &str)> = calls.iter().map(|(m, p, _)| (m.as_str(), p.as_str())).collect();
        let (login, meta, data) = ("/v1/auth/approle/login", "/v1/secret/metadata/shop/production", "/v1/secret/data/shop/production");
        // The first push marks the new secret; the second finds it roll's.
        assert_eq!(route, [("POST", login), ("GET", meta), ("POST", meta), ("POST", data), ("POST", login), ("GET", meta), ("POST", data)]);
        assert_eq!(calls[2].2["custom_metadata"]["managed-by"], "roll-secrets");
        assert_eq!(calls[3].2, json!({ "data": { "NEW": "v-123" } }), "OLD left out");
        let theirs = push(Arc::new(VaultKv(guarded(&base))), t("theirs/app"), &creds).await.unwrap_err().to_string();
        assert!(theirs.contains("roll didn't create it"), "{theirs}");
        assert!(!seen.lock().unwrap().iter().any(|(m, p, _)| m == "POST" && p == "/v1/secret/data/theirs/app"));
        let wrong = push(Arc::new(VaultKv(guarded(&base))), json!({ "address": base, "path": "shop/production", "token_key": "VAULT_TOKEN" }), &[("VAULT_TOKEN", "hvs.wrong")]).await.unwrap_err().to_string();
        assert!(wrong.contains("403") && !wrong.contains("hvs.wrong") && !wrong.contains("v-123"), "{wrong}");
        let guarded_only = VaultKv(Guarded { allow_private: false, ..guarded(&base) });
        assert!(guarded_only.check("p", &BTreeSet::new(), &t("shop/production")).is_err(), "a private address");
        assert!(VaultKv(guarded(&base)).check("p", &BTreeSet::new(), &json!({ "address": base, "path": "shop/../sys", "token_key": "T" })).is_err());
    }

    // ── syncing without a cloud key ──

    /// What the fake Google and Microsoft endpoints saw: path, `authorization`, body.
    #[derive(Default)]
    struct Fed {
        secrets: std::sync::OnceLock<Arc<roll_secrets::Secrets>>,
        project: std::sync::OnceLock<String>,
        seen: Mutex<Vec<(String, String, String)>>,
    }

    const ISSUER: &str = "https://roll.test/v1/secrets/oidc";
    const PROVIDER: &str = "//iam.googleapis.com/projects/123456789/locations/global/workloadIdentityPools/roll/providers/roll";

    impl Fed {
        /// The claims of `jwt` if roll's issuer signed it (its JWKS, RS256) for `aud`, and its
        /// subject is one of this project's syncs (a provider named `loose` takes any subject).
        fn verified(&self, jwt: &str, aud: &str) -> Option<Json> {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
            let (signed, sig) = jwt.rsplit_once('.')?;
            let header: Json = serde_json::from_slice(&b64.decode(signed.split('.').next()?).ok()?).ok()?;
            let claims: Json = serde_json::from_slice(&b64.decode(signed.split('.').nth(1)?).ok()?).ok()?;
            let jwks = self.secrets.get()?.oidc_jwks().ok()?;
            let key = jwks["keys"].as_array()?.iter().find(|k| k["kid"] == header["kid"])?;
            let (n, e) = (b64.decode(key["n"].as_str()?).ok()?, b64.decode(key["e"].as_str()?).ok()?);
            roll_crypto::ring::signature::RsaPublicKeyComponents { n, e }.verify(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &b64.decode(sig).ok()?).ok()?;
            let ours = claims["sub"].as_str()?.starts_with(&format!("roll-secrets:{}:sync:syn_", self.project.get()?));
            (claims["iss"] == ISSUER && claims["aud"] == aud && (ours || aud.ends_with("/providers/loose"))).then_some(claims)
        }
    }

    /// Google's STS and IAM Credentials, Microsoft's sign-in, and Secret Manager and Key Vault
    /// taking only the tokens those gave.
    async fn clouds() -> (String, Arc<Fed>) {
        async fn any(State(f): State<Arc<Fed>>, method: Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes) -> (StatusCode, axum::Json<Json>) {
            let pq = uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
            let auth = headers.get("authorization").and_then(|a| a.to_str().ok()).unwrap_or_default().to_string();
            let text = String::from_utf8_lossy(&body).into_owned();
            f.seen.lock().unwrap().push((format!("{method} {pq}"), auth.clone(), text.clone()));
            let ok = |v: Json| (StatusCode::OK, axum::Json(v));
            match pq.as_str() {
                "/v1/token" => {
                    let b: Json = serde_json::from_str(&text).unwrap_or_default();
                    let aud = b["audience"].as_str().unwrap_or_default();
                    match f.verified(b["subjectToken"].as_str().unwrap_or_default(), aud) {
                        Some(_) if b["subjectTokenType"] == "urn:ietf:params:oauth:token-type:jwt" => ok(json!({ "access_token": "federated.fake", "expires_in": 3600 })),
                        _ => (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "invalid_grant", "error_description": "The given credential is rejected by the attribute condition." }))),
                    }
                }
                "/v1/projects/-/serviceAccounts/roll-sync@shop-prod.iam.gserviceaccount.com:generateAccessToken" if auth == "Bearer federated.fake" => ok(json!({ "accessToken": "ya29.wif-fake", "expireTime": "2030-01-01T00:00:00Z" })),
                "/contoso.onmicrosoft.com/oauth2/v2.0/token" => {
                    let form: std::collections::HashMap<String, String> = url::form_urlencoded::parse(text.as_bytes()).into_owned().collect();
                    let assertion = form.get("client_assertion").map(String::as_str).unwrap_or_default();
                    let fine = form.get("client_assertion_type").map(String::as_str) == Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
                        && !form.contains_key("client_secret")
                        && form.get("scope").map(String::as_str) == Some("https://vault.azure.net/.default")
                        && f.verified(assertion, "api://AzureADTokenExchange").is_some();
                    match fine {
                        true => ok(json!({ "access_token": "akv.wif-fake", "token_type": "Bearer", "expires_in": 3599 })),
                        false => (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "invalid_client", "error_description": "AADSTS70021: No matching federated identity record found." }))),
                    }
                }
                p if p.starts_with("/v1/projects/shop-prod/secrets") && auth == "Bearer ya29.wif-fake" => match method.as_str() {
                    "GET" => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "status": "NOT_FOUND" } }))),
                    _ => ok(json!({})),
                },
                p if p.starts_with("/secrets/") && auth == "Bearer akv.wif-fake" => match method.as_str() {
                    "GET" => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "code": "SecretNotFound" } }))),
                    _ => ok(json!({})),
                },
                _ => (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": { "status": "UNAUTHENTICATED", "code": "Unauthorized" } }))),
            }
        }
        let f: Arc<Fed> = Default::default();
        let app = axum::Router::new().fallback(any).with_state(f.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, f)
    }

    /// roll secrets with `kind` registered and roll's issuer exchanging its tokens at `clouds`;
    /// project `shop` with `API_KEY` in `production`, and an untrusted preview `pv-fork`.
    async fn federated(kind: Arc<dyn SyncTarget>, base: &str, fed: &Fed) -> (tempfile::TempDir, axum::Router, String) {
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let mut syncs = roll_secrets::syncs::Syncs::default();
        syncs.register(kind);
        let clouds = roll_secrets::clouds::Clouds { issuer: ISSUER.into(), tokens: Arc::new(crate::secrets::clouds::RollClouds::at(base, base, base)) };
        let opts = roll_secrets::Options { keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs, open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, github: None, clouds: Some(clouds), workloads: None, directory: None, gateways: None };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws, opts).unwrap());
        let _ = (fed.secrets.set(secrets.clone()), fed.project.set(project.clone()));
        let router = roll_secrets::router(secrets);
        for body in [json!({ "slug": "production" }), json!({ "slug": "pv-fork", "base": "production", "trusted": false })] {
            let (st, e) = call(&router, "POST", &format!("/v1/secrets/projects/{project}/environments"), Some(body)).await;
            assert!(st < 300 || st == 409, "{st} {e}");
        }
        let (st, e) = call(&router, "PUT", &format!("/v1/secrets/projects/{project}/environments/production/secrets/API_KEY"), Some(json!({ "value": "fake-api-value" }))).await;
        assert!(st < 300, "{st} {e}");
        (dir, router, project)
    }

    async fn call(router: &axum::Router, method: &str, path: &str, body: Option<Json>) -> (u16, Json) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map_or(axum::body::Body::empty(), |b| axum::body::Body::from(b.to_string()))).unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        (status, serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Json::Null))
    }

    /// Google: roll's issuer signs a token for the sync's own subject, Google's STS exchanges it
    /// and the service account is impersonated; Secret Manager gets that access token, and the
    /// sync names no key. A provider whose trust takes any of roll's syncs is refused when the
    /// sync is made; a sync keeping a service account key is what health flags.
    #[tokio::test(flavor = "multi_thread")]
    async fn google_secret_manager_signs_in_through_workload_identity_federation() {
        let (base, fed) = clouds().await;
        let (_dir, router, project) = federated(Arc::new(GoogleSecrets(http(&base))), &base, &fed).await;
        let target = |provider: &str| json!({ "project": "shop-prod", "workload_identity_provider": provider, "service_account_email": "roll-sync@shop-prod.iam.gserviceaccount.com" });
        let syncs = format!("/v1/secrets/projects/{project}/syncs");
        let (st, made) = call(&router, "POST", &syncs, Some(json!({ "environment": "production", "kind": "google-secret-manager", "target": target("projects/123456789/locations/global/workloadIdentityPools/roll/providers/roll") }))).await;
        assert_eq!(st, 201, "{made}");
        let id = made["id"].as_str().unwrap();
        assert_eq!(made["subject"], json!(format!("roll-secrets:{project}:sync:{id}")), "the subject its trust names");
        let (st, ran) = call(&router, "POST", &format!("{syncs}/{id}/run"), None).await;
        // Queued: the next pass pushes it.
        assert_eq!((st, ran["queued"].as_bool()), (202, Some(true)), "{ran}");
        let s = fed.secrets.get().unwrap().clone();
        tokio::task::spawn_blocking(move || s.sweep_due_syncs().unwrap()).await.unwrap();
        let (_, listed) = call(&router, "GET", &syncs, None).await;
        assert_eq!(listed["syncs"][0]["status"], "ok", "{listed}");
        let seen = fed.seen.lock().unwrap().clone();
        let routes: Vec<&str> = seen.iter().map(|(r, _, _)| r.as_str()).collect();
        assert_eq!(
            routes,
            [
                "POST /v1/token",
                "POST /v1/token",
                "POST /v1/projects/-/serviceAccounts/roll-sync@shop-prod.iam.gserviceaccount.com:generateAccessToken",
                "GET /v1/projects/shop-prod/secrets/API_KEY",
                "POST /v1/projects/shop-prod/secrets?secretId=API_KEY",
                "POST /v1/projects/shop-prod/secrets/API_KEY:addVersion"
            ],
            "the made-up project's token refused when the sync was made, then the push's exchanged"
        );
        let sts: Json = serde_json::from_str(&seen[1].2).unwrap();
        assert_eq!(sts["audience"], PROVIDER);
        assert!(seen[3..].iter().all(|(_, auth, _)| auth == "Bearer ya29.wif-fake"), "Secret Manager gets the impersonated token");
        assert!(seen[5].2.contains(&base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "fake-api-value")));
        // A trust that takes any of roll's syncs.
        let (st, e) = call(&router, "POST", &syncs, Some(json!({ "environment": "production", "kind": "google-secret-manager", "target": target("projects/123456789/locations/global/workloadIdentityPools/roll/providers/loose") }))).await;
        assert!(st == 400 && e.to_string().contains("takes any of roll's syncs"), "{st} {e}");
        // A stored service account key: health recommends federation for that sync only.
        let (st, keyed) = call(&router, "POST", &syncs, Some(json!({ "environment": "production", "kind": "google-secret-manager", "target": { "project": "shop-prod", "service_account_key": "GCP_SYNC_KEY" } }))).await;
        assert_eq!(st, 201, "{keyed}");
        let (_, health) = call(&router, "GET", &format!("/v1/secrets/projects/{project}/health"), None).await;
        let flagged: Vec<&str> = health.as_array().into_iter().flatten().filter(|f| f["issue"] == "stored_cloud_key").filter_map(|f| f["key"].as_str()).collect();
        assert_eq!(flagged, [keyed["id"].as_str().unwrap()], "{health}");
    }

    /// Azure: the token request carries a client assertion roll's issuer signed for the sync's
    /// subject (no secret), and Key Vault gets the token it answered. Never from an untrusted
    /// environment.
    #[tokio::test(flavor = "multi_thread")]
    async fn azure_key_vault_signs_in_with_a_client_assertion_from_rolls_issuer() {
        let (base, fed) = clouds().await;
        let (_dir, router, project) = federated(Arc::new(AzureKeyVault(http(&base))), &base, &fed).await;
        let syncs = format!("/v1/secrets/projects/{project}/syncs");
        let sync = |env: &str| json!({ "environment": env, "kind": "azure-key-vault", "target": { "vault": "shop-prod", "tenant_id": "contoso.onmicrosoft.com", "client_id": "00000000-0000-0000-0000-0000000000aa" } });
        let (st, e) = call(&router, "POST", &syncs, Some(sync("pv-fork"))).await;
        assert!(st == 400 && e.to_string().contains("untrusted environment"), "{st} {e}");
        let (st, made) = call(&router, "POST", &syncs, Some(sync("production"))).await;
        assert_eq!(st, 201, "{made}");
        let (st, ran) = call(&router, "POST", &format!("{syncs}/{}/run", made["id"].as_str().unwrap()), None).await;
        // Queued: the next pass pushes it.
        assert_eq!((st, ran["queued"].as_bool()), (202, Some(true)), "{ran}");
        let s = fed.secrets.get().unwrap().clone();
        tokio::task::spawn_blocking(move || s.sweep_due_syncs().unwrap()).await.unwrap();
        let (_, listed) = call(&router, "GET", &syncs, None).await;
        assert_eq!(listed["syncs"][0]["status"], "ok", "{listed}");
        let seen = fed.seen.lock().unwrap().clone();
        let signed_in = seen.iter().filter(|(r, _, _)| r == "POST /contoso.onmicrosoft.com/oauth2/v2.0/token").count();
        assert_eq!(signed_in, 2, "the made-up project's assertion, refused; then the push's");
        let put = seen.iter().find(|(r, _, _)| r == "PUT /secrets/API-KEY?api-version=7.4").expect("the push wrote the value");
        assert_eq!(put.1, "Bearer akv.wif-fake");
        assert_eq!(serde_json::from_str::<Json>(&put.2).unwrap()["value"], "fake-api-value");
    }
}

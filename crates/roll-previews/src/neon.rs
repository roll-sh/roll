//! A preview's database from Neon's branch API (docs/previews.md, "A database that isn't
//! roll's"): until roll's Postgres runs on the fleet, a preview gets a branch of the project's
//! own Neon project, made with the project's own API key in roll secrets ([`Settings::database`]).
//! It's one more [`Brancher`], so it's branched, reset and deleted by the same converge and
//! teardown as roll's own branches.
//!
//! Only roll's own process calls Neon. The key is read from roll secrets as whoever wrote it into
//! the rules, may now, at every call ([`Engine::neon_access`]); it's held for that call only, and
//! never goes in a service's environment, a log line, an error or a `Debug`.
//!
//! Neon's API v2 (<https://api-docs.neon.tech/reference/getting-started-with-neon-api>), bearer
//! auth:
//! - `POST /projects/{project_id}/branches` ("Create branch"): the branch, its endpoints and its
//!   `connection_uris`, with `branch.expires_at` so Neon deletes it if roll never can
//!   (<https://neon.com/docs/guides/branch-expiration>);
//! - `PATCH /projects/{project_id}/branches/{branch_id}` ("Update branch"): that expiry pushed
//!   back while the preview lasts ([`Engine::renew_neon`]);
//! - `POST /projects/{project_id}/branches/{branch_id}/roles/{role_name}/reset_password` ("Reset
//!   branch role password",
//!   <https://neon.com/docs/reference/api/branches/reset-project-branch-role-password>): the
//!   branch's role gets a password of its own, never the parent's ([`Branches::own_password`]);
//! - `GET /projects/{project_id}/operations/{operation_id}` ("Retrieve operation details"): waited
//!   on until the branch's compute is up and its new password applied;
//! - `GET /projects/{project_id}/branches?search=…` ("List branches", `search` by name or id):
//!   finding a branch roll made again after a crash;
//! - `GET /projects/{project_id}/branches/{branch_id}` ("Retrieve branch details"): checked before
//!   a delete;
//! - `DELETE /projects/{project_id}/branches/{branch_id}` ("Delete branch");
//! - `GET /projects/{project_id}/branches/{branch_id}/databases` ("List databases") and
//!   `GET /projects/{project_id}/connection_uri` ("Retrieve connection URI"): the connection string
//!   when a create answered none (a project with several databases or roles).
//!
//! [`Settings::database`]: crate::settings::Settings::database

use crate::engine::Engine;
use crate::ports::{Branched, Brancher, Usage};
use crate::{Kind, Mode};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Neon's API.
pub const BASE: &str = "https://console.neon.tech/api/v2";
/// The most of an answer of Neon's read (a branch's creation with its operations is a few KiB).
const MAX_BODY: usize = 1 << 20;
/// How long one call may take.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Calls Neon refuses while another operation on the project runs (423) or for its rate (429):
/// asked again this many times, a second apart, before the converge's own backoff takes over.
const BUSY_TRIES: u32 = 4;
/// How long past its preview's expected end a branch lasts before Neon deletes it on its own (roll's
/// teardown deletes it first; this is for a branch roll can no longer reach: its key rotated, or its
/// writer's rights gone).
const EXPIRES_MARGIN_MS: i64 = 2 * 86_400_000;
/// Neon's furthest expiry is 30 days ahead: an hour short of it, for clocks.
const EXPIRES_MAX_MS: i64 = 30 * 86_400_000 - 3_600_000;
/// A branch's expiry is pushed back once what it should be is this much later than what it is
/// (about once a day for a kept preview, never every discovery).
const RENEW_SLACK_MS: i64 = 86_400_000;
/// How long Neon's operations on a new branch may take (its compute starting, a password applied).
const OPS_WAIT: Duration = Duration::from_secs(120);

/// When a branch of a preview expected to go at `goes_at` expires: that plus a margin, at least the
/// margin from `now` (a preview about to go, or held), and never past Neon's 30 days.
fn expiry(goes_at: i64, now: i64) -> i64 {
    (goes_at + EXPIRES_MARGIN_MS).clamp(now + EXPIRES_MARGIN_MS, now + EXPIRES_MAX_MS)
}

/// Unix milliseconds as Neon takes a time: RFC 3339, to the second, in UTC.
fn rfc3339(ms: i64) -> String {
    humantime::format_rfc3339_seconds(std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)).to_string()
}

/// A name as one segment of an API path.
fn segment(name: &str) -> String {
    percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// The client roll calls Neon with: `roll_net::PublicOnly`, no redirects, IP literals checked, a
/// bounded read. Its base is Neon's own, or the operator's (`ROLL_PREVIEWS_NEON_URL`, for tests
/// and local development), never a tenant's.
#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    base: url::Url,
    /// The operator named the base: a private address is theirs to choose.
    private_ok: bool,
}

impl Api {
    /// Neon's API, or the operator's `base` instead.
    pub fn new(base: Option<&str>) -> anyhow::Result<Api> {
        let client = reqwest::Client::builder().dns_resolver(Arc::new(roll_net::PublicOnly)).redirect(reqwest::redirect::Policy::none()).timeout(TIMEOUT).build()?;
        let raw = base.unwrap_or(BASE).trim_end_matches('/');
        let url = url::Url::parse(raw).map_err(|e| anyhow::anyhow!("Neon's API URL {raw:?}: {e}"))?;
        anyhow::ensure!(matches!(url.scheme(), "https" | "http"), "Neon's API URL {raw:?} isn't http(s)");
        Ok(Api { client, base: url, private_ok: base.is_some_and(|b| b.trim_end_matches('/') != BASE) })
    }

    fn url(&self, path: &str) -> anyhow::Result<url::Url> {
        let url = url::Url::parse(&format!("{}{path}", self.base.as_str().trim_end_matches('/')))?;
        anyhow::ensure!(self.private_ok || !roll_net::literal_private_host(&url), "Neon's API is at a private address");
        Ok(url)
    }

    /// One call: its status and JSON answer (`Null` for none), asked again while Neon is busy.
    async fn call(&self, key: &Key, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<(u16, Value)> {
        let url = self.url(path)?;
        let mut tries = 0;
        loop {
            tries += 1;
            let mut req = self.client.request(method.clone(), url.clone()).bearer_auth(&key.0).header("accept", "application/json");
            if let Some(b) = &body {
                req = req.json(b);
            }
            // reqwest's error names the URL, never a header: the key stays out of it.
            let mut resp = req.send().await.map_err(|e| anyhow::anyhow!("calling Neon: {}", e.without_url()))?;
            let status = resp.status().as_u16();
            let mut bytes = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow::anyhow!("reading Neon's answer: {}", e.without_url()))? {
                anyhow::ensure!(bytes.len() + chunk.len() <= MAX_BODY, "Neon's answer is over {MAX_BODY} bytes");
                bytes.extend_from_slice(&chunk);
            }
            if matches!(status, 423 | 429) && tries < BUSY_TRIES {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
            return Ok((status, value));
        }
    }

    /// A call that must succeed: its answer, or Neon's status and message (never the key).
    async fn ok(&self, key: &Key, method: reqwest::Method, path: &str, body: Option<Value>, what: &str) -> anyhow::Result<Value> {
        let (status, value) = self.call(key, method, path, body).await?;
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let said: String = value["message"].as_str().unwrap_or("").chars().take(300).collect();
        let said = key.hide(&said);
        anyhow::bail!("Neon answered {status} to {what}{}", if said.is_empty() { String::new() } else { format!(": {said}") })
    }
}

/// A Neon API key, for one call. No `Display`; its `Debug` says nothing.
pub struct Key(String);

impl Key {
    /// `text` with the key, if it's there, taken out.
    fn hide(&self, text: &str) -> String {
        if self.0.len() >= 8 { text.replace(&self.0, "***") } else { text.to_string() }
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

/// What a preview's branch is made, reset or deleted with ([`Engine::neon_access`]).
pub(crate) struct Access {
    pub api: Api,
    pub key: Key,
    /// The rules' reference the key was read through, and who wrote it (kept with the branch, so
    /// it can still be deleted once the rules name another project or none).
    pub reference: String,
    pub by: String,
    /// When the branch should expire now (unix ms): its preview's expected end plus a margin.
    pub expires_at: i64,
}

/// What's kept with a Neon branch (sealed at rest with the preview's resources, never returned by
/// the API): its connection string, the reference and writer its key was read through, and when
/// Neon was last told to expire it (unix ms).
#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    uri: String,
    key: String,
    by: String,
    #[serde(default)]
    expires_at: i64,
}

/// The name roll gives a preview's Neon branch: `roll-pv-<preview id>`, so it finds its own again
/// and never takes another for one.
fn neon_name(name: &str) -> String {
    format!("roll-{name}")
}

/// The preview a branch name is of (`pv-<id>`, [`crate::branch_name`]), if it's one.
fn preview_of(name: &str) -> Option<String> {
    let id = format!("pv_{}", name.strip_prefix("pv-")?);
    (crate::branch_name(&id) == name && id.len() > 3 && id[3..].bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())).then_some(id)
}

/// `<project>` or `<project>/<branch>`, as [`crate::settings::Database::resource`] records it.
fn split(parent: &str) -> (&str, Option<&str>) {
    match parent.split_once('/') {
        Some((p, b)) => (p, Some(b)),
        None => (parent, None),
    }
}

/// Neon's branches, behind the port every product's branches are.
pub struct Branches {
    engine: Weak<Engine>,
}

impl Branches {
    pub fn new(engine: Weak<Engine>) -> Branches {
        Branches { engine }
    }

    async fn access(&self, parent: &str, name: &str) -> anyhow::Result<Access> {
        self.access_if_any(parent, name).await?.ok_or_else(|| anyhow::anyhow!("the rules name no Neon project {parent} and its branch kept no key to reach it with"))
    }

    /// [`Self::access`], or none when nothing names a key for `parent` any more.
    async fn access_if_any(&self, parent: &str, name: &str) -> anyhow::Result<Option<Access>> {
        let engine = self.engine.upgrade().ok_or_else(|| anyhow::anyhow!("previews are stopping"))?;
        let preview = preview_of(name).ok_or_else(|| anyhow::anyhow!("{name} isn't a preview's branch: Neon branches are only a preview's own"))?;
        engine.neon_access(&preview, parent).await
    }

    /// The branch named `name` roll made of `parent`, if Neon has one (several: the newest).
    async fn named(&self, a: &Access, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let (project, from) = split(parent);
        let wanted = neon_name(name);
        let q: String = url::form_urlencoded::byte_serialize(wanted.as_bytes()).collect();
        let v = a.api.ok(&a.key, reqwest::Method::GET, &format!("/projects/{project}/branches?search={q}"), None, "listing branches").await?;
        let ours = v["branches"].as_array().into_iter().flatten().filter(|b| b["name"].as_str() == Some(wanted.as_str()) && from.is_none_or(|f| b["parent_id"].as_str() == Some(f)));
        Ok(ours.max_by_key(|b| b["created_at"].as_str().unwrap_or("").to_string()).and_then(|b| b["id"].as_str()).map(String::from))
    }

    /// A fresh branch of `parent` (as of `at`, unix seconds, where given) named for the preview.
    /// One a crash left under the name is deleted first: what a preview gets is always new.
    async fn make(&self, parent: &str, name: &str, at: Option<i64>) -> anyhow::Result<Branched> {
        let a = self.access(parent, name).await?;
        if let Some(old) = self.named(&a, parent, name).await? {
            self.delete_with(&a, parent, &old, name).await?;
        }
        let (project, from) = split(parent);
        let mut branch = json!({ "name": neon_name(name), "expires_at": rfc3339(a.expires_at) });
        if let Some(f) = from {
            branch["parent_id"] = json!(f);
        }
        if let Some(at) = at {
            let when = std::time::UNIX_EPOCH + Duration::from_secs(at.max(0) as u64);
            branch["parent_timestamp"] = json!(humantime::format_rfc3339_seconds(when).to_string());
        }
        let body = json!({ "branch": branch, "endpoints": [{ "type": "read_write" }] });
        let v = a.api.ok(&a.key, reqwest::Method::POST, &format!("/projects/{project}/branches"), Some(body), "creating a branch").await?;
        let id = v["branch"]["id"].as_str().ok_or_else(|| anyhow::anyhow!("Neon made a branch but named no id"))?.to_string();
        let uri = match self.own_password(&a, project, &id, &v).await {
            Ok(uri) => uri,
            // Never handed out with the parent's password: the branch goes, and the start fails.
            Err(e) => match self.delete_with(&a, parent, &id, name).await {
                Ok(()) => anyhow::bail!("{e:#}: the Neon branch {id} was deleted rather than handed out with its parent's password"),
                Err(d) => anyhow::bail!("{e:#}, and deleting the Neon branch {id} failed too ({d:#}): it's never handed out"),
            },
        };
        let kept = Kept { uri, key: a.reference, by: a.by, expires_at: a.expires_at };
        Ok(Branched { r#ref: id, kept: Some(serde_json::to_string(&kept)?) })
    }

    /// The new branch's connection string, with a password of its own on the branch's own endpoint.
    /// Neon copies the parent's roles into a child branch, passwords included
    /// (<https://neon.com/docs/manage/roles>), so the string a create answers holds the parent's
    /// (production's) owner password, for anyone who can read the preview's connection. The role's
    /// password is reset on this branch alone ("Reset branch role password": `POST
    /// /projects/{project_id}/branches/{branch_id}/roles/{role_name}/reset_password`, no body,
    /// answering `role.password`, in use once its `operations` finish:
    /// <https://neon.com/docs/reference/api/branches/reset-project-branch-role-password>). A role of
    /// the branch's own (`POST …/branches/{branch_id}/roles`) wouldn't own the parent's tables, so
    /// the app couldn't run against its schema as it does on production: resetting the owner role's
    /// password keeps the app's role and changes only its secret.
    async fn own_password(&self, a: &Access, project: &str, branch: &str, made: &Value) -> anyhow::Result<String> {
        let endpoints = made["endpoints"].as_array().map(Vec::as_slice).unwrap_or_default();
        let endpoint = endpoints.iter().find(|e| e["type"].as_str() == Some("read_write")).or(endpoints.first());
        let host = endpoint.and_then(|e| e["host"].as_str()).ok_or_else(|| anyhow::anyhow!("Neon made the branch {branch} without naming its endpoint's host"))?;
        let raw = match made["connection_uris"][0]["connection_uri"].as_str() {
            Some(u) => u.to_string(),
            None => self.connection_uri(a, project, branch).await?,
        };
        // Never in an error: it holds the inherited password.
        let mut uri = url::Url::parse(&raw).map_err(|_| anyhow::anyhow!("Neon's connection string for the branch {branch} isn't a URL"))?;
        let role = percent_encoding::percent_decode_str(uri.username()).decode_utf8().map_err(|_| anyhow::anyhow!("Neon's connection string for the branch {branch} names no role"))?.into_owned();
        anyhow::ensure!(!role.is_empty(), "Neon's connection string for the branch {branch} names no role");
        // The create's operations (its compute starting) first: Neon refuses a reset meanwhile.
        self.settle(a, project, made).await?;
        let path = format!("/projects/{project}/branches/{branch}/roles/{}/reset_password", segment(&role));
        let v = a.api.ok(&a.key, reqwest::Method::POST, &path, None, "resetting the branch's role password").await.map_err(|e| anyhow::anyhow!("giving the branch's role {role:?} a password of its own: {e:#}"))?;
        let password = v["role"]["password"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| anyhow::anyhow!("Neon reset the branch's role {role:?} but gave no password"))?;
        self.settle(a, project, &v).await.map_err(|e| anyhow::anyhow!("applying the branch's role {role:?}'s new password: {e:#}"))?;
        let inherited = uri.password().map(String::from);
        uri.set_host(Some(host)).map_err(|_| anyhow::anyhow!("Neon named the branch {branch}'s endpoint host {host:?}, which isn't a host"))?;
        uri.set_password(Some(password)).map_err(|_| anyhow::anyhow!("Neon's connection string for the branch {branch} takes no password"))?;
        anyhow::ensure!(uri.password().is_some() && uri.password() != inherited.as_deref(), "Neon reset the branch's role {role:?} to the password it had: the parent's");
        Ok(uri.to_string())
    }

    /// Wait for the operations a Neon answer lists to finish (each asked about until it has), for
    /// at most [`OPS_WAIT`]; one that failed, or didn't finish by then, fails this.
    async fn settle(&self, a: &Access, project: &str, answer: &Value) -> anyhow::Result<()> {
        let deadline = tokio::time::Instant::now() + OPS_WAIT;
        for op in answer["operations"].as_array().into_iter().flatten() {
            let Some(id) = op["id"].as_str() else { continue };
            let mut status = op["status"].as_str().unwrap_or("").to_string();
            loop {
                match status.as_str() {
                    "finished" | "skipped" => break,
                    "failed" | "error" | "cancelling" | "cancelled" => anyhow::bail!("Neon's operation {id} ({}) {status}", op["action"].as_str().unwrap_or("?")),
                    _ => {}
                }
                anyhow::ensure!(tokio::time::Instant::now() < deadline, "Neon's operation {id} ({}) didn't finish in {} s", op["action"].as_str().unwrap_or("?"), OPS_WAIT.as_secs());
                tokio::time::sleep(Duration::from_millis(500)).await;
                let v = a.api.ok(&a.key, reqwest::Method::GET, &format!("/projects/{project}/operations/{}", segment(id)), None, "reading an operation").await?;
                status = v["operation"]["status"].as_str().unwrap_or("").to_string();
            }
        }
        Ok(())
    }

    /// The branch's connection string from its first database and that database's owner.
    async fn connection_uri(&self, a: &Access, project: &str, branch: &str) -> anyhow::Result<String> {
        let v = a.api.ok(&a.key, reqwest::Method::GET, &format!("/projects/{project}/branches/{branch}/databases"), None, "listing the branch's databases").await?;
        let db = v["databases"].as_array().and_then(|d| d.first()).ok_or_else(|| anyhow::anyhow!("the Neon branch {branch} has no database"))?;
        let (Some(name), Some(owner)) = (db["name"].as_str(), db["owner_name"].as_str()) else { anyhow::bail!("Neon named the branch {branch}'s database without its owner") };
        let q: String = url::form_urlencoded::Serializer::new(String::new()).append_pair("branch_id", branch).append_pair("database_name", name).append_pair("role_name", owner).finish();
        let v = a.api.ok(&a.key, reqwest::Method::GET, &format!("/projects/{project}/connection_uri?{q}"), None, "reading the branch's connection string").await?;
        v["uri"].as_str().map(String::from).ok_or_else(|| anyhow::anyhow!("Neon gave the branch {branch} no connection string"))
    }

    /// Delete `branch` once Neon says it's the preview's: named for it, and a child of the
    /// recorded parent branch (where one was named). Gone already is fine.
    async fn delete_with(&self, a: &Access, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let (project, from) = split(parent);
        anyhow::ensure!(Some(branch) != from, "refusing to delete the Neon branch {branch}: it's the preview's parent");
        let (status, v) = a.api.call(&a.key, reqwest::Method::GET, &format!("/projects/{project}/branches/{branch}"), None).await?;
        if status == 404 {
            return Ok(());
        }
        anyhow::ensure!((200..300).contains(&status), "Neon answered {status} to reading the branch {branch}");
        let b = &v["branch"];
        let named = b["name"].as_str().unwrap_or("");
        if named != neon_name(name) || b["default"].as_bool() == Some(true) || b["primary"].as_bool() == Some(true) {
            anyhow::bail!("refusing to delete the Neon branch {branch}: it's {named:?}, not this preview's {}", neon_name(name));
        }
        if let Some(f) = from
            && b["parent_id"].as_str() != Some(f)
        {
            anyhow::bail!("refusing to delete the Neon branch {branch}: it isn't a branch of {f}");
        }
        let (status, v) = a.api.call(&a.key, reqwest::Method::DELETE, &format!("/projects/{project}/branches/{branch}"), None).await?;
        match status {
            200..=299 | 404 => Ok(()),
            _ => anyhow::bail!("Neon answered {status} to deleting the branch {branch}{}", v["message"].as_str().map(|m| format!(": {}", a.key.hide(&m.chars().take(300).collect::<String>()))).unwrap_or_default()),
        }
    }
}

#[async_trait]
impl Brancher for Branches {
    fn kind(&self) -> Kind {
        Kind::Neon
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        anyhow::ensure!(mode == Mode::Branch, "a Neon branch can only be a full one");
        self.make(parent, name, None).await
    }

    async fn branch_at(&self, parent: &str, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        anyhow::ensure!(mode == Mode::Branch, "a Neon branch can only be a full one");
        self.make(parent, name, Some(at)).await.map(Some)
    }

    /// Deleted and made again (a new id and connection string), as Redis's is.
    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        anyhow::ensure!(mode == Mode::Branch, "a Neon branch can only be a full one");
        let a = self.access(parent, name).await?;
        self.delete_with(&a, parent, branch, name).await?;
        self.make(parent, name, None).await
    }

    async fn reset_at(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        anyhow::ensure!(mode == Mode::Branch, "a Neon branch can only be a full one");
        let a = self.access(parent, name).await?;
        self.delete_with(&a, parent, branch, name).await?;
        self.make(parent, name, Some(at)).await.map(Some)
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let a = self.access(parent, name).await?;
        self.delete_with(&a, parent, branch, name).await
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Kept = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the Neon branch {branch} has no connection string kept"))?;
        Ok(vec![("DATABASE_URL".into(), kept.uri)])
    }

    /// Neon bills the project its branches are in, not roll: nothing counted here.
    async fn usage(&self, _parent: &str, _branch: &str) -> anyhow::Result<Usage> {
        Ok(Usage::default())
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        if preview_of(name).is_none() {
            return Ok(None);
        }
        // Never made with a key the rules still name or it kept: there's nothing roll could reach.
        match self.access_if_any(parent, name).await? {
            Some(a) => self.named(&a, parent, name).await,
            None => Ok(None),
        }
    }

    /// Neon branches are never copied (flows and replays say so), so there's no copy to find.
    async fn find_snapshot(&self, _parent: &str, _from: &str, _name: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

impl Engine {
    /// What preview `preview`'s Neon branch of `parent` is made, reset or deleted with: the key the
    /// rules name for that Neon project and branch now, else the one the branch was made with (the
    /// rules moved on since, and it's still to be deleted). Read by roll secrets as whoever wrote
    /// it into the rules, may now (`Reveal::read`: roll secrets' `resolve_as`, audited there),
    /// as the preview's repo, untrusted unless the preview's secrets read as trusted
    /// ([`Engine::secrets_trusted`]: the project trusts its changes with production, and each
    /// rule reading an environment that asks for approved reveals, `database.key` too, still
    /// holds its lasting approval).
    /// `None`: neither the rules nor the branch name a key for it.
    pub(crate) async fn neon_access(&self, preview: &str, parent: &str) -> anyhow::Result<Option<Access>> {
        let api = self.neon.get().cloned().ok_or_else(|| anyhow::anyhow!("Neon isn't reachable from this node"))?;
        let reveal = self.reveal.get().cloned().ok_or_else(|| anyhow::anyhow!("a Neon key is read from roll secrets, which isn't on this node"))?;
        let r = self.store.row(preview)?;
        let s = self.store.settings(&r.project_id)?;
        let now = s.database.as_ref().filter(|d| d.resource().1 == parent).map(|d| d.key.clone());
        let (reference, by) = match now {
            Some(reference) => {
                let writers = self.store.env_ref_writers(&r.project_id)?;
                let by = writers.into_iter().find(|(scope, name, kept, _)| scope == crate::settings::DATABASE_SCOPE && name == "key" && *kept == reference).map(|(_, _, _, by)| by);
                (reference, by.ok_or_else(|| anyhow::anyhow!("database.key has no writer kept: save the rules again"))?)
            }
            None => {
                let kept = self.store.resources(preview)?.into_iter().find(|x| x.kind == Kind::Neon && x.parent == parent).and_then(|x| x.kept);
                let Some(kept) = kept.and_then(|k| serde_json::from_str::<Kept>(&k).ok()) else { return Ok(None) };
                (kept.key, kept.by)
            }
        };
        let now_ms = self.store.now_ms()?;
        let expires_at = self.neon_expiry(&r, &s, false, now_ms)?;
        let untrusted = !self.secrets_trusted(&r, &s).await?;
        let (project, repo, at, writer) = (r.project_id.clone(), r.repo.clone(), reference.clone(), by.clone());
        let key = tokio::task::spawn_blocking(move || reveal.read(&project, crate::canvas_resource(&repo), untrusted, &at, &writer))
            .await?
            .map_err(|why| anyhow::anyhow!("database.key: {why}"))?;
        Ok(Some(Access { api, key: Key(key), reference, by, expires_at }))
    }

    /// When preview `r`'s Neon branch should expire now: when the preview is expected to go (its
    /// TTL from its last use, its fixed expiry, its keep) plus a margin, within Neon's 30 days; a
    /// `held` one (a baseline its changes still compare with) as far as Neon allows.
    fn neon_expiry(&self, r: &crate::store::Row, s: &crate::settings::Settings, held: bool, now: i64) -> anyhow::Result<i64> {
        if held {
            return Ok(now + EXPIRES_MAX_MS);
        }
        let kept_until = self.store.kept_until(&r.id)?.filter(|t| *t > now);
        let (goes_at, _) = crate::engine::goes(r.last_active_at, r.expires_at, kept_until, s.ttl_hours);
        Ok(expiry(goes_at, now))
    }

    /// Preview `r`'s Neon branch's expiry pushed back to follow when the preview now goes, from its
    /// project's discovery (every [`crate::engine::Config::discover_every`], and at once on a keep):
    /// a branch roll can't delete any more (its key rotated, its writer's rights gone) still goes
    /// by itself, never billed for good. Neon is called, and the key read, only once it's due
    /// ([`RENEW_SLACK_MS`]).
    pub(crate) async fn renew_neon(&self, r: &crate::store::Row, s: &crate::settings::Settings, held: bool, now: i64) -> anyhow::Result<()> {
        if s.database.is_none() {
            return Ok(());
        }
        for res in self.store.resources(&r.id)?.into_iter().filter(|x| x.kind == Kind::Neon) {
            let (Some(branch), Some(kept)) = (res.r#ref.clone(), res.kept.as_deref().and_then(|k| serde_json::from_str::<Kept>(k).ok())) else { continue };
            let wanted = self.neon_expiry(r, s, held, now)?;
            if wanted < kept.expires_at + RENEW_SLACK_MS {
                continue;
            }
            let Some(a) = self.neon_access(&r.id, &res.parent).await? else { continue };
            let (project, _) = split(&res.parent);
            let body = json!({ "branch": { "expires_at": rfc3339(wanted) } });
            a.api.ok(&a.key, reqwest::Method::PATCH, &format!("/projects/{project}/branches/{branch}"), Some(body), "pushing back the branch's expiry").await?;
            self.store.set_resource(&r.id, Kind::Neon, &res.parent, |row| {
                if row.r#ref.as_deref() != Some(branch.as_str()) {
                    return;
                }
                if let Some(mut k) = row.kept.as_deref().and_then(|k| serde_json::from_str::<Kept>(k).ok()) {
                    k.expires_at = wanted;
                    row.kept = serde_json::to_string(&k).ok();
                }
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_name_is_a_previews_or_nothing() {
        let id = crate::new_id();
        assert_eq!(preview_of(&crate::branch_name(&id)), Some(id));
        for name in ["pv-", "main", "pv-abc/../x", "pv-ABC", "x-pv-abc"] {
            assert_eq!(preview_of(name), None, "{name}");
        }
    }

    #[test]
    fn an_operators_base_alone_reaches_a_private_address() {
        let neon = Api::new(None).unwrap();
        assert!(!neon.private_ok);
        assert!(neon.url("/projects/p/branches").unwrap().as_str().starts_with("https://console.neon.tech/api/v2/projects/p/"));
        assert!(Api::new(Some("http://127.0.0.1:9/api/v2")).unwrap().url("/x").is_ok());
    }

    #[test]
    fn a_branch_expires_within_neons_bounds() {
        let (now, day) = (1_800_000_000_000, 86_400_000);
        assert_eq!(expiry(now + 7 * day, now), now + 9 * day, "its preview's end plus the margin");
        assert_eq!(expiry(now - day, now), now + 2 * day, "never in the past");
        assert_eq!(expiry(now + 90 * day, now), now + EXPIRES_MAX_MS, "never past Neon's 30 days");
        assert_eq!(rfc3339(1_800_000_000_123), "2027-01-15T08:00:00Z");
    }

    #[test]
    fn a_key_says_nothing() {
        let k = Key("napi_secretsecret".into());
        assert_eq!(format!("{k:?}"), "Key(<redacted>)");
        assert_eq!(k.hide("bad key napi_secretsecret"), "bad key ***");
    }
}

//! `roll login` and `roll logout`: a person signs the CLI in through the browser, as `gh auth
//! login` does (docs/permissions.md, "Signing the CLI in"). The CLI signs in as roll's own public
//! OAuth client (the server's `roll_cli_client_id`; registering as one, RFC 7591, on an older roll)
//! with a loopback redirect on a port it holds (RFC 8252), opens roll's consent screen with PKCE,
//! and keeps what the exchange answers in `~/.config/roll/logins.json`
//! (0600), one entry per API URL. Commands use it only when no other credential is set
//! (`ROLL_TOKEN`, `ROLL_IDENTITY`, `ROLL_ADMIN_TOKEN`), refreshing it as it ends; `roll logout`
//! revokes it and forgets it.
//!
//! Each login makes a DPoP key of its own (RFC 9449), kept with its tokens in the same 0600 file:
//! roll binds the tokens to it, so a copy of them alone opens nothing. Every request with the
//! login's token carries a fresh proof by the key ([`RollAuth::roll_auth`]).

use anyhow::{Context, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use roll_crypto::sha2::Digest as _;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(clap::Args)]
pub struct Login {
    /// The roll to sign in to (default: `ROLL_API_URL`, else your last login's). Commands then go
    /// to it when `ROLL_API_URL` isn't set.
    pub url: Option<String>,
    /// The preset the consent screen starts from (you choose what it may do there): developer
    /// (`roll run` reveals in environments that aren't protected; protected ones ask), read-only,
    /// agent, project, development, previews.
    #[arg(long, default_value = "developer")]
    scope: String,
    /// Don't open a browser here: show a code to enter on roll in any browser (over SSH, in a
    /// container). Over SSH it's the default.
    #[arg(long)]
    no_browser: bool,
    /// For an AI agent signing its person up: roll emails them a 6-digit code (it makes their
    /// account), and prints a link for someone who has an account. Finish with `--code` or `--wait`.
    #[arg(long, value_name = "ADDRESS", conflicts_with = "no_browser")]
    email: Option<String>,
    /// Finish `--email`: the code they read to you.
    #[arg(long, value_name = "CODE", conflicts_with_all = ["email", "wait", "no_browser"])]
    code: Option<String>,
    /// Finish `--email`: they opened the link and allowed it.
    #[arg(long, conflicts_with_all = ["email", "no_browser"])]
    wait: bool,
}

/// One API's login.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    client_id: String,
    grant_id: String,
    access_token: String,
    refresh_token: String,
    /// When the access token ends (ms).
    expires_at: i64,
    token_endpoint: String,
    revocation_endpoint: String,
    /// When it was last signed in to or picked (ms): with several logins and no `ROLL_API_URL`,
    /// commands go to the newest.
    #[serde(default)]
    used_at: i64,
    /// The login's DPoP key (base64url PKCS#8), when roll bound its tokens to it (an older roll
    /// answers bearer tokens, and none is kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dpop_key: Option<String>,
    /// What `roll run --fallback` and `roll secrets agent --fallback` key their file with under
    /// this login (32 random bytes, base64url): unlike the access token, it outlives an hour, and
    /// a refresh, so the file opens in an outage that stops the login refreshing. Made at login,
    /// or the first time a fallback needs it (a login from before); gone with the login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback_key: Option<String>,
}

/// The API whose login is this run's credential, once [`token`] was asked for it (even when it
/// couldn't refresh it: a fallback file still opens with the login's own secret).
static IN_USE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The secret a fallback file is keyed with under `api`'s login, made and kept with it when it has
/// none; `None` when this run's credential isn't `api`'s login. Never printed.
pub fn fallback_secret(api: &str) -> Option<anyhow::Result<String>> {
    if IN_USE.lock().unwrap_or_else(|e| e.into_inner()).as_deref() != Some(api) {
        return None;
    }
    let made = || {
        if let Some(k) = load()?.get(api).and_then(|s| s.fallback_key.clone()) {
            return Ok(k);
        }
        // Made under the lock a refresh takes, so two runs never keep two.
        let _lock = Lock::take()?;
        let mut all = load()?;
        let s = all.get_mut(api).context("your roll login is gone: run `roll login`")?;
        if let Some(k) = &s.fallback_key {
            return Ok(k.clone());
        }
        let k = random(32);
        s.fallback_key = Some(k.clone());
        save(&all)?;
        Ok(k)
    };
    Some(made())
}

/// This run's login token and the key it's bound to, once [`token`] handed it out: a request
/// that carries that token goes with a proof by the key.
static BOUND: std::sync::Mutex<Option<(String, std::sync::Arc<roll_auth::dpop::Key>)>> = std::sync::Mutex::new(None);

fn remember(token: &str, key: Option<&str>) -> anyhow::Result<()> {
    let key = match key {
        Some(k) => Some(std::sync::Arc::new(roll_auth::dpop::Key::from_pkcs8(k).map_err(anyhow::Error::msg).context("your roll login's DPoP key: run `roll login`")?)),
        None => None,
    };
    *BOUND.lock().unwrap_or_else(|e| e.into_inner()) = key.map(|k| (token.to_string(), k));
    Ok(())
}

fn bound_key(token: &str) -> Option<std::sync::Arc<roll_auth::dpop::Key>> {
    BOUND.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(t, _)| t == token).map(|(_, k)| k.clone())
}

/// The `Authorization` (and `DPoP`) headers for one request to `url` carrying `token`: `DPoP`
/// with a fresh proof for this login's own bound token, `Bearer` for any other.
pub(crate) fn authorization(method: &str, url: &str, token: &str) -> Vec<(String, String)> {
    match bound_key(token) {
        Some(key) => vec![("authorization".into(), format!("DPoP {token}")), ("dpop".into(), key.proof(method, url, Some(token)))],
        None => vec![("authorization".into(), format!("Bearer {token}"))],
    }
}

/// `headers` for one request to `url` (a WebSocket's, built by hand): a `Bearer` token among them
/// that's this login's bound one goes as `DPoP`, with a fresh proof for this request.
pub(crate) fn with_proof(method: &str, url: &str, headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .flat_map(|(k, v)| match v.strip_prefix("Bearer ").filter(|_| k.eq_ignore_ascii_case("authorization")) {
            Some(t) => authorization(method, url, t),
            None => vec![(k.clone(), v.clone())],
        })
        .collect()
}

/// A credential for git (which sends one header on every request, so no proof): `token` itself,
/// unless it's this login's bound one, which is exchanged (RFC 8693, with a proof by its key) for
/// a bearer child of the same rules that ends in 15 minutes.
pub(crate) async fn for_git(api: &str, token: &str) -> anyhow::Result<String> {
    let Some(key) = bound_key(token) else { return Ok(token.to_string()) };
    let endpoint = format!("{api}/v1/access/oauth/token");
    let fields = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"),
        ("subject_token", token),
        ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token"),
        ("expires_in", "900"),
        ("name", "roll CLI (git push)"),
        ("dpop_bound", "false"),
    ];
    let res = proven(form(oauth_client().post(&endpoint), &fields), Some(&key), &endpoint).send().await.with_context(|| format!("can't reach {api}"))?;
    let ok = res.status().is_success();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !ok {
        bail!("a credential for git: {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("refused"));
    }
    str_of(&v, "access_token")
}

/// [`authorization`] on a request being built: what every request to roll with a token uses in
/// place of `bearer_auth`.
pub(crate) trait RollAuth {
    fn roll_auth<T: std::fmt::Display>(self, token: T) -> Self;
}

impl RollAuth for reqwest::RequestBuilder {
    fn roll_auth<T: std::fmt::Display>(self, token: T) -> Self {
        let token = token.to_string();
        if bound_key(&token).is_none() {
            return self.bearer_auth(token);
        }
        let (client, req) = self.build_split();
        // A request that doesn't build (a bad URL or header) fails to send either way.
        let Ok(mut req) = req else { return reqwest::RequestBuilder::from_parts(client, reqwest::Request::new(reqwest::Method::GET, url::Url::parse("http://request.invalid/").expect("a URL"))) };
        for (k, v) in authorization(req.method().as_str(), req.url().as_str(), &token) {
            if let (Ok(k), Ok(mut v)) = (reqwest::header::HeaderName::from_bytes(k.as_bytes()), reqwest::header::HeaderValue::from_str(&v)) {
                v.set_sensitive(true);
                req.headers_mut().insert(k, v);
            }
        }
        reqwest::RequestBuilder::from_parts(client, req)
    }
}

fn logins_path() -> anyhow::Result<PathBuf> {
    Ok(crate::sys::config_base()?.join("roll").join("logins.json"))
}

/// The roll commands go to when neither `ROLL_API_URL` nor `--api` names one: the only login's
/// URL, else the one last signed in to or picked (said on stderr), else the one picked here in a
/// terminal. `None` with no login (the local default then). Whichever it is, only that URL's own
/// token goes with the command: tokens are kept, and looked up, by the URL that issued them.
pub fn chosen() -> anyhow::Result<Option<String>> {
    let Ok(all) = load() else { return Ok(None) };
    let mut newest: Vec<(&String, &Saved)> = all.iter().collect();
    newest.sort_by_key(|(_, s)| std::cmp::Reverse(s.used_at));
    match newest.as_slice() {
        [] => Ok(None),
        [(url, _)] => Ok(Some(url.to_string())),
        [(url, a), (_, b), ..] if a.used_at > b.used_at => {
            eprintln!("note: using {url}, your last roll login of {} (ROLL_API_URL or `roll login <url>` picks another)", all.len());
            Ok(Some(url.to_string()))
        }
        _ => {
            use std::io::IsTerminal;
            let urls: Vec<&String> = all.keys().collect();
            if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
                bail!("you're signed in to {} rolls ({}): set ROLL_API_URL to the one this command is for, or run `roll login <url>` to make it the one commands use", urls.len(), urls.iter().map(|u| u.as_str()).collect::<Vec<_>>().join(", "));
            }
            eprintln!("You're signed in to {} rolls. Which one is this for?", urls.len());
            for (i, u) in urls.iter().enumerate() {
                eprintln!("  {}) {u}", i + 1);
            }
            eprint!("Number (it's remembered; ROLL_API_URL picks another): ");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let url = line.trim().parse::<usize>().ok().and_then(|n| urls.get(n.wrapping_sub(1))).with_context(|| format!("{:?} isn't one of 1 to {}", line.trim(), urls.len()))?.to_string();
            let _lock = Lock::take()?;
            let mut all = load()?;
            if let Some(s) = all.get_mut(&url) {
                s.used_at = now_ms();
                save(&all)?;
            }
            Ok(Some(url))
        }
    }
}

/// Where this API's login is kept, when there is one (for `roll token whoami`).
pub fn kept(api: &str) -> Option<PathBuf> {
    load().ok()?.contains_key(api).then(|| logins_path().ok()).flatten()
}

fn load() -> anyhow::Result<BTreeMap<String, Saved>> {
    let path = logins_path()?;
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} isn't roll's logins", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Write the logins readable only by this user (written aside and renamed into place). On Windows
/// the file is under `%APPDATA%`, which only the user (and the machine's administrators) can open.
fn save(all: &BTreeMap<String, Saved>) -> anyhow::Result<()> {
    write_private(&logins_path()?, serde_json::to_string_pretty(all)?.as_bytes())
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = path.parent().context("the config path has no directory")?;
    private_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    // A fresh file of our own: never one someone left there, never through a symlink, 0600 even
    // when a umask or an old file would say otherwise.
    let tmp = dir.join(format!(".logins.json.{}", random(9)));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    crate::sys::acl::exclusive(&mut o);
    let mut f = o.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    #[cfg(windows)]
    crate::sys::acl::private(&f).with_context(|| format!("making {} private", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Held while a login is read and refreshed, so two commands never spend one refresh token
/// (roll revokes a connection whose spent refresh token comes back).
struct Lock(std::fs::File);

impl Lock {
    fn take() -> anyhow::Result<Lock> {
        let path = logins_path()?.with_file_name("logins.lock");
        if let Some(dir) = path.parent() {
            private_dir(dir)?;
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let f = o.open(&path).with_context(|| format!("opening {}", path.display()))?;
        // flock(2) on Linux and macOS, LockFileEx on Windows.
        f.lock().with_context(|| format!("locking {}", path.display()))?;
        Ok(Lock(f))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // The lock also goes when the file closes.
        let _ = self.0.unlock();
    }
}

/// `dir` and its parents, 0700 where they're made (on Windows, as the parent's ACL says).
/// The logins' directory, made when it doesn't exist. On Windows it's refused when someone else
/// owns it (`%APPDATA%\roll` is in the user's profile, so only an administrator could have).
fn private_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)?;
    #[cfg(windows)]
    crate::sys::acl::trusted_dir(dir, crate::sys::acl::Owners::User)?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default()
}

fn random(n: usize) -> String {
    let mut b = vec![0u8; n];
    roll_crypto::random(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// The access token of this API's login, refreshed when it ends within a minute; `None` when
/// there's no login, or it ended (said once on stderr: the command goes on without it).
/// The client OAuth's calls go through: it never follows a redirect (a 307 from a token endpoint
/// would send the refresh token wherever it points).
fn oauth_client() -> reqwest::Client {
    crate::http().build().expect("an HTTP client")
}

pub async fn token(api: &str) -> Option<String> {
    let http = &oauth_client();
    let fresh = |s: &Saved| s.expires_at - now_ms() > 60_000;
    let kept = |s: &Saved, token: String| match remember(&token, s.dpop_key.as_deref()) {
        Ok(()) => Some(token),
        Err(e) => {
            eprintln!("note: {e:#}");
            None
        }
    };
    match load() {
        Ok(all) => match all.get(api) {
            Some(s) => {
                *IN_USE.lock().unwrap_or_else(|e| e.into_inner()) = Some(api.to_string());
                if fresh(s) {
                    return kept(s, s.access_token.clone());
                }
            }
            None => return None,
        },
        Err(e) => {
            eprintln!("note: {e:#}");
            return None;
        }
    }
    let refreshed = async {
        let _lock = Lock::take()?;
        // Another command may have refreshed it while this one waited.
        let mut all = load()?;
        let Some(s) = all.get(api).cloned() else { return Ok(None) };
        if fresh(&s) {
            return Ok(Some((s.access_token.clone(), s)));
        }
        let fields = [("grant_type", "refresh_token"), ("refresh_token", s.refresh_token.as_str()), ("client_id", s.client_id.as_str())];
        let key = s.dpop_key.as_deref().map(roll_auth::dpop::Key::from_pkcs8).transpose().map_err(anyhow::Error::msg).context("your roll login's DPoP key: run `roll login`")?;
        let res = proven(form(http.post(&s.token_endpoint), &fields), key.as_ref(), &s.token_endpoint).send().await.with_context(|| format!("can't reach {api} to refresh your login"))?;
        let status = res.status();
        let v: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_server_error() {
            bail!("can't refresh your roll login for {api}: it answered {status}");
        }
        if !status.is_success() {
            bail!("your roll login for {api} ended ({}): run `roll login`", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("refused"));
        }
        let next = Saved { access_token: str_of(&v, "access_token")?, refresh_token: str_of(&v, "refresh_token")?, expires_at: now_ms() + v["expires_in"].as_i64().unwrap_or(3600) * 1000, ..s };
        let access = next.access_token.clone();
        all.insert(api.to_string(), next.clone());
        save(&all)?;
        Ok::<_, anyhow::Error>(Some((access, next)))
    };
    match refreshed.await {
        Ok(Some((t, s))) => kept(&s, t),
        Ok(None) => None,
        Err(e) => {
            eprintln!("note: {e:#}");
            None
        }
    }
}

/// A token request with a DPoP proof by `key` for `endpoint`, when there is one.
fn proven(req: reqwest::RequestBuilder, key: Option<&roll_auth::dpop::Key>, endpoint: &str) -> reqwest::RequestBuilder {
    match key {
        Some(k) => req.header("dpop", k.proof("POST", endpoint, None)),
        None => req,
    }
}

/// An `application/x-www-form-urlencoded` body (OAuth's token and revocation endpoints).
pub(crate) fn form(req: reqwest::RequestBuilder, pairs: &[(&str, &str)]) -> reqwest::RequestBuilder {
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
    req.header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(body)
}

fn str_of(v: &Value, k: &str) -> anyhow::Result<String> {
    v[k].as_str().map(str::to_string).with_context(|| format!("the answer has no {k}"))
}

async fn get_json(http: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    let res = http.get(url).send().await.with_context(|| format!("can't reach {url}"))?;
    let status = res.status();
    if !status.is_success() {
        bail!("{url}: {status}");
    }
    res.json().await.with_context(|| format!("{url} didn't answer with JSON"))
}

/// What the browser came back with: the query of the redirect.
struct Callback {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

fn parse_callback(url: &url::Url) -> Callback {
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    Callback { code: get("code"), state: get("state"), iss: get("iss"), error: get("error_description").or(get("error")) }
}

/// The next request to `/callback` on the loopback listener; other paths (a favicon) get a 404.
/// A connection has 5 seconds to send its request line, so one that sends nothing stalls nothing.
async fn serve_callback(listener: &tokio::net::TcpListener, base: &str) -> anyhow::Result<url::Url> {
    loop {
        let (mut conn, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let mut n = 0;
        let read = async {
            while n < buf.len() && !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                match conn.read(&mut buf[n..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(m) => n += m,
                }
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(5), read).await.is_err() {
            continue;
        }
        let head = String::from_utf8_lossy(&buf[..n]);
        let target = head.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("");
        let Ok(url) = url::Url::parse(&format!("{base}{target}")) else { continue };
        if url.path() != "/callback" {
            let _ = conn.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
            continue;
        }
        let page = "<!doctype html><meta charset=utf-8><title>roll</title><body style=\"background:#000;color:#ededed;font:14px system-ui;display:grid;place-items:center;height:90vh\"><p>Back to your terminal: roll has your answer. You can close this tab.</p>";
        let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{page}", page.len()).as_bytes()).await;
        return Ok(url);
    }
}

/// Lines pasted on stdin (the address a browser on another machine ended on), from one thread of
/// its own, not `spawn_blocking`: the runtime would wait for it at exit, and a login the browser
/// answered must not wait for Enter. The channel closes at the end of input.
fn pasted_lines() -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn hostname() -> String {
    crate::sys::hostname().map(|h| h.chars().take(40).collect()).unwrap_or_else(|| "this machine".into())
}

/// The endpoints `/.well-known/oauth-authorization-server` names.
#[derive(Serialize, Deserialize)]
struct Server {
    issuer: Option<String>,
    authorize: String,
    token: String,
    register: String,
    revocation: String,
    /// RFC 8628's, when the server signs devices in.
    device: Option<String>,
    /// roll's own client id for its CLI (`roll_cli_client_id`): used rather than registering, so the
    /// consent screen knows it's roll's CLI and offers its `developer` preset. An older roll has
    /// none: the CLI registers then, as any client does.
    cli_client: Option<String>,
}

/// The CLI's client id: roll's own when the server has one, else registered as a public client
/// with a loopback redirect, or (`None`) for the device flow only.
async fn register(http: &reqwest::Client, server: &Server, redirect: Option<&str>) -> anyhow::Result<String> {
    if let Some(id) = &server.cli_client {
        return Ok(id.clone());
    }
    let name = format!("roll CLI on {}", hostname());
    let body = match redirect {
        Some(r) => json!({ "client_name": name, "redirect_uris": [r], "token_endpoint_auth_method": "none", "grant_types": ["authorization_code", "refresh_token"] }),
        None => json!({ "client_name": name, "redirect_uris": [], "token_endpoint_auth_method": "none", "grant_types": [DEVICE_GRANT, "refresh_token"] }),
    };
    let reg = http.post(&server.register).json(&body).send().await.with_context(|| format!("can't reach {}", server.register))?;
    let ok = reg.status().is_success();
    let reg: Value = reg.json().await.unwrap_or(Value::Null);
    if !ok {
        bail!("registering the CLI: {}", reg["error_description"].as_str().or(reg["error"].as_str()).unwrap_or("refused"));
    }
    str_of(&reg, "client_id")
}

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// What the token endpoint answered, kept as this API's login: with its DPoP key when roll bound
/// the tokens to it.
fn saved(v: &Value, client_id: String, server: &Server, key: &roll_auth::dpop::Key) -> anyhow::Result<Saved> {
    let bound = v["token_type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("dpop"));
    Ok(Saved {
        dpop_key: bound.then(|| key.pkcs8()),
        client_id,
        grant_id: str_of(v, "grant_id")?,
        access_token: str_of(v, "access_token")?,
        refresh_token: str_of(v, "refresh_token")?,
        expires_at: now_ms() + v["expires_in"].as_i64().unwrap_or(3600) * 1000,
        token_endpoint: server.token.clone(),
        revocation_endpoint: server.revocation.clone(),
        used_at: now_ms(),
        fallback_key: Some(random(32)),
    })
}

/// The server is the API this login is for (RFC 8414 3.3: its issuer is the address asked), and
/// what gets tokens is on that origin. Otherwise one roll's metadata could name another's
/// endpoints: the login, a real token, would be kept under the first's address and sent there.
fn trusted(api: &str, server: &Server) -> anyhow::Result<()> {
    let issuer = server.issuer.as_deref().unwrap_or_default().trim_end_matches('/');
    if issuer != api {
        bail!("{api} says it's {}: sign in to that address (ROLL_API_URL={})", if issuer.is_empty() { "nothing" } else { issuer }, if issuer.is_empty() { api } else { issuer });
    }
    let origin = |u: &str| url::Url::parse(u).ok().map(|u| u.origin());
    let ours = origin(api);
    for (what, u) in [("token", Some(&server.token)), ("registration", Some(&server.register)), ("revocation", Some(&server.revocation)), ("device authorization", server.device.as_ref())] {
        if let Some(u) = u
            && (ours.is_none() || origin(u) != ours)
        {
            bail!("{api}'s {what} endpoint is elsewhere ({u}): not signing in");
        }
    }
    if !matches!(url::Url::parse(&server.authorize).map(|u| u.scheme().to_string()).as_deref(), Ok("https" | "http")) {
        bail!("{api}'s sign-in page isn't a web address: not opening it");
    }
    Ok(())
}

/// Open `url` in this machine's browser: `$BROWSER` when set (as `gh` does), else the system's.
fn open_browser(url: &str) -> bool {
    let opener = std::env::var("BROWSER").ok().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| if cfg!(target_os = "macos") { "open" } else { "xdg-open" }.into());
    std::process::Command::new(opener).arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
}

pub async fn login(api: &str, json_out: bool, l: Login) -> anyhow::Result<()> {
    let http = &oauth_client();
    if l.code.is_some() || l.wait {
        return finish_agent(http, json_out, l.code.as_deref()).await;
    }
    let meta = get_json(http, &format!("{api}/.well-known/oauth-authorization-server")).await.context("this roll doesn't sign in through the browser")?;
    let server = Server {
        issuer: meta["issuer"].as_str().map(str::to_string),
        authorize: str_of(&meta, "authorization_endpoint")?,
        token: str_of(&meta, "token_endpoint")?,
        register: str_of(&meta, "registration_endpoint")?,
        revocation: str_of(&meta, "revocation_endpoint")?,
        device: meta["device_authorization_endpoint"].as_str().map(str::to_string),
        cli_client: meta["roll_cli_client_id"].as_str().filter(|id| !id.is_empty() && id.len() <= 64).map(str::to_string),
    };
    trusted(api, &server)?;
    // Over SSH the browser is on another machine: a code to enter there beats a redirect to a
    // port it can't reach (as `gh auth login` does).
    let remote = std::env::var_os("SSH_CONNECTION").is_some() && std::env::var_os("BROWSER").is_none();
    // This login's own key: its tokens are bound to it.
    let key = roll_auth::dpop::Key::generate().map_err(anyhow::Error::msg)?;
    if let Some(email) = &l.email {
        return start_agent(api, http, json_out, server, email.trim(), &l.scope, &key).await;
    }
    let saved = match &server.device {
        Some(device) if l.no_browser || remote => device_flow(http, &server, device, &l.scope, &key).await?,
        // No browser opens here: a code instead.
        Some(device) => match browser_flow(http, &server, &l.scope, false, true, &key).await? {
            Some(s) => s,
            None => device_flow(http, &server, device, &l.scope, &key).await?,
        },
        None => browser_flow(http, &server, &l.scope, l.no_browser, false, &key).await?.context("no browser opened")?,
    };
    finish(api, http, json_out, saved).await
}

/// A device request this CLI made: its secret, and what its person is shown.
struct Device {
    client_id: String,
    device_code: String,
    user_code: String,
    page: String,
    link: String,
    interval: u64,
    expires_in: u64,
}

async fn start_device(http: &reqwest::Client, server: &Server, endpoint: &str, scope: &str) -> anyhow::Result<Device> {
    let client_id = register(http, server, None).await?;
    let res = form(http.post(endpoint), &[("client_id", client_id.as_str()), ("scope", scope)]).send().await.with_context(|| format!("can't reach {endpoint}"))?;
    let ok = res.status().is_success();
    let d: Value = res.json().await.unwrap_or(Value::Null);
    if !ok {
        bail!("starting the sign-in: {}", d["error_description"].as_str().or(d["error"].as_str()).unwrap_or("refused"));
    }
    let page = str_of(&d, "verification_uri")?;
    Ok(Device {
        client_id,
        device_code: str_of(&d, "device_code")?,
        user_code: str_of(&d, "user_code")?,
        link: d["verification_uri_complete"].as_str().unwrap_or(&page).to_string(),
        page,
        interval: d["interval"].as_u64().unwrap_or(5).max(1),
        expires_in: d["expires_in"].as_u64().unwrap_or(600),
    })
}

/// One poll of the token endpoint with a device code: its tokens, or `None` while nobody has
/// decided (`slow_down` makes `interval` longer).
async fn poll_device(http: &reqwest::Client, token_endpoint: &str, client_id: &str, device_code: &str, key: &roll_auth::dpop::Key, interval: &mut u64) -> anyhow::Result<Option<Value>> {
    let fields = [("grant_type", DEVICE_GRANT), ("device_code", device_code), ("client_id", client_id)];
    let res = proven(form(http.post(token_endpoint), &fields), Some(key), token_endpoint).send().await.with_context(|| format!("can't reach {token_endpoint}"))?;
    let ok = res.status().is_success();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if ok {
        return Ok(Some(v));
    }
    match v["error"].as_str() {
        Some("authorization_pending") => {}
        Some("slow_down") => *interval += 5,
        Some("access_denied") => bail!("not signed in: it was refused"),
        Some("expired_token") => bail!("no one entered the code in time: run `roll login` again"),
        _ => bail!("signing in: {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("refused")),
    }
    Ok(None)
}

/// RFC 8628: show a code to enter on roll in any browser, and poll until its person decides.
async fn device_flow(http: &reqwest::Client, server: &Server, endpoint: &str, scope: &str, key: &roll_auth::dpop::Key) -> anyhow::Result<Saved> {
    let d = start_device(http, server, endpoint, scope).await?;
    eprintln!("To sign this CLI in, open this on any device and choose what it may do:\n\n  {}\n\nor go to {} and enter the code {}. Waiting…", d.link, d.page, d.user_code);
    let mut interval = d.interval;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(d.expires_in);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        if std::time::Instant::now() > deadline {
            bail!("no one entered the code in time: run `roll login` again");
        }
        if let Some(v) = poll_device(http, &server.token, &d.client_id, &d.device_code, key, &mut interval).await? {
            return saved(&v, d.client_id, server, key);
        }
    }
}

/// A sign-in an AI agent started for its person (`--email`), kept until a second command finishes
/// it: an agent's shell doesn't wait while someone reads their mail.
#[derive(Serialize, Deserialize)]
struct Pending {
    api: String,
    email: String,
    server: Server,
    client_id: String,
    device_code: String,
    /// Where someone with an account allows it.
    link: String,
    /// The mailed code's; none when no code went out.
    challenge: Option<String>,
    interval: u64,
    /// ms.
    expires_at: i64,
    /// The login's DPoP key (base64url PKCS#8).
    key: String,
}

/// How long one `--wait` waits: less than an agent's shell gives a command.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

fn pending_path() -> anyhow::Result<PathBuf> {
    Ok(logins_path()?.with_file_name("pending-login.json"))
}

/// `roll login --email`: the device request, and a code mailed that will allow it (docs/accounts.md,
/// "Signing up from an agent"). Says what to tell the person, and returns.
async fn start_agent(api: &str, http: &reqwest::Client, json_out: bool, server: Server, email: &str, scope: &str, key: &roll_auth::dpop::Key) -> anyhow::Result<()> {
    let device = server.device.clone().context("this roll signs in through its own browser only: run `roll login`")?;
    let d = start_device(http, &server, &device, scope).await?;
    let url = format!("{api}/v1/accounts/agent/start");
    let res = http.post(&url).json(&json!({ "email": email, "user_code": d.user_code })).send().await.with_context(|| format!("can't reach {api}"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    let challenge = match v["challenge"].as_str() {
        Some(c) if status.is_success() => Some(c.to_string()),
        // A bad address, or one that has no way in.
        _ if status == reqwest::StatusCode::BAD_REQUEST || v["code"] == "domain_not_allowed" => bail!("{}", v["error"].as_str().unwrap_or("that address was refused")),
        // No code from this roll (no mail, their company's own sign-in): the link still works.
        _ => None,
    };
    let p = Pending {
        api: api.to_string(),
        email: email.to_string(),
        client_id: d.client_id,
        device_code: d.device_code,
        link: d.link,
        challenge,
        interval: d.interval,
        expires_at: now_ms() + d.expires_in as i64 * 1000,
        key: key.pkcs8(),
        server,
    };
    write_private(&pending_path()?, serde_json::to_string_pretty(&p)?.as_bytes())?;
    let (mailed, link) = (p.challenge.is_some(), &p.link);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "status": "waiting", "email": p.email, "code_mailed": mailed, "link": link, "expires_at": p.expires_at }))?);
        return Ok(());
    }
    let minutes = (d.expires_in / 60).max(1);
    if mailed {
        println!("Tell them this:\n\n  roll just emailed you a 6-digit code. Read it to me and I'll set up your account.\n  Already have a roll account? Open this and press Allow instead: {link}\n");
        println!("Then, within {minutes} minutes:\n\n  roll login --code <code>   they read you the code\n  roll login --wait          they pressed Allow");
    } else {
        println!("No code was sent. Tell them this:\n\n  Open this and press Allow to connect me to roll: {link}\n\nThen, within {minutes} minutes:\n\n  roll login --wait");
    }
    Ok(())
}

/// The second command: with the code they read out, or once they allowed the link.
async fn finish_agent(http: &reqwest::Client, json_out: bool, code: Option<&str>) -> anyhow::Result<()> {
    let path = pending_path()?;
    let again = "no sign-in is waiting, or it ran out: start with `roll login <url> --email <address>`";
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("{again}"),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let p: Pending = serde_json::from_str(&text).with_context(|| format!("{} isn't a waiting sign-in", path.display()))?;
    let forget = || drop(std::fs::remove_file(&path));
    if p.expires_at <= now_ms() {
        forget();
        bail!("{again}");
    }
    let key = roll_auth::dpop::Key::from_pkcs8(&p.key).map_err(anyhow::Error::msg)?;
    if let Some(code) = code {
        let challenge = p.challenge.as_deref().with_context(|| format!("no code was sent for this sign-in: they open {} and press Allow, then `roll login --wait`", p.link))?;
        let url = format!("{}/v1/accounts/agent/verify", p.api);
        let res = http.post(&url).json(&json!({ "challenge": challenge, "code": code.trim() })).send().await.with_context(|| format!("can't reach {}", p.api))?;
        let ok = res.status().is_success();
        let v: Value = res.json().await.unwrap_or(Value::Null);
        match v["code"].as_str() {
            _ if ok => {}
            Some("beta_requested") => {
                forget();
                bail!("not signed in yet: roll is in beta, and {} is on the list now. roll emails them when it's their turn; run `roll login {} --email {}` again then", p.email, p.api, p.email);
            }
            // They may have allowed the link as well as read out the code: the poll says.
            Some("approve_in_browser") => eprintln!("{}", v["error"].as_str().unwrap_or("allow it in the browser")),
            Some("bad_code") => bail!("that code isn't right, or it was used: check it with them and run this again (five wrong tries end it)"),
            _ => bail!("{}", v["error"].as_str().unwrap_or("the code was refused")),
        }
    }
    let mut interval = p.interval;
    // The code allowed it already: one look is enough.
    let until = std::time::Instant::now() + if code.is_some() { std::time::Duration::ZERO } else { WAIT };
    let v = loop {
        match poll_device(http, &p.server.token, &p.client_id, &p.device_code, &key, &mut interval).await {
            Ok(Some(v)) => break v,
            Ok(None) => {}
            Err(e) => {
                // A refusal is for good; a network that's away isn't.
                if e.chain().all(|c| c.downcast_ref::<reqwest::Error>().is_none()) {
                    forget();
                }
                return Err(e);
            }
        }
        let next = std::time::Duration::from_secs(interval);
        if std::time::Instant::now() + next > until {
            bail!("not allowed yet. They open this and press Allow:\n\n  {}\n\nthen run `roll login --wait` (again)", p.link);
        }
        tokio::time::sleep(next).await;
    };
    let login = saved(&v, p.client_id.clone(), &p.server, &key)?;
    finish(&p.api, http, json_out, login).await?;
    forget();
    Ok(())
}

/// The browser on this machine, back through a loopback port (RFC 8252). `None` when no browser
/// opened and `else_device` (the server signs devices in instead); otherwise the address the
/// browser ends on can be pasted back.
async fn browser_flow(http: &reqwest::Client, server: &Server, scope: &str, no_browser: bool, else_device: bool, key: &roll_auth::dpop::Key) -> anyhow::Result<Option<Saved>> {
    // A port of our own on loopback, registered exactly (the consent screen matches it exactly).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.context("opening a port on 127.0.0.1 for the browser to come back to")?;
    let base = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let redirect = format!("{base}/callback");
    let verifier = random(32);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(roll_crypto::sha2::Sha256::digest(verifier.as_bytes()));
    let state = random(16);
    let client_id = register(http, server, Some(&redirect)).await?;
    let mut url = url::Url::parse(&server.authorize).context("the authorization endpoint isn't a URL")?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("scope", scope);

    let opened = !no_browser && open_browser(url.as_str());
    if opened {
        eprintln!("Opened roll in your browser to choose what this CLI may do. If nothing opened, go to:\n\n  {url}\n");
    } else if else_device {
        return Ok(None);
    } else {
        eprintln!("Open this address in a browser (any machine) and choose what this CLI may do:\n\n  {url}\n");
        eprintln!("If the browser isn't on this machine, paste the address it ends on (http://127.0.0.1…) here:");
    }
    // Until an answer for this login comes: one whose state isn't ours (a stray tab, a page that
    // found the port) is ignored, not the end of the login.
    let mut lines = pasted_lines();
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(600));
    tokio::pin!(deadline);
    let cb = loop {
        let back = tokio::select! {
            r = serve_callback(&listener, &base) => r?,
            Some(line) = lines.recv() => match url::Url::parse(line.trim()) {
                Ok(u) => u,
                Err(_) if line.trim().is_empty() => continue,
                Err(_) => {
                    eprintln!("That isn't the address the browser ended on: paste all of it.");
                    continue;
                }
            },
            _ = &mut deadline => bail!("no answer from the browser in 10 minutes: run `roll login` again"),
        };
        let cb = parse_callback(&back);
        if cb.state.as_deref() == Some(state.as_str()) {
            break cb;
        }
        eprintln!("Ignored an answer that isn't for this login.");
    };
    if let Some(e) = cb.error {
        bail!("not signed in: {e}");
    }
    // RFC 9207: the answer names who issued it, and it's who we asked.
    if let (Some(iss), Some(want)) = (&cb.iss, &server.issuer)
        && iss != want
    {
        bail!("the answer came from {iss}, not {want}");
    }
    let code = cb.code.context("the answer has no code")?;
    let fields = [("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", redirect.as_str()), ("client_id", client_id.as_str()), ("code_verifier", verifier.as_str())];
    let res = proven(form(http.post(&server.token), &fields), Some(key), &server.token).send().await.with_context(|| format!("can't reach {}", server.token))?;
    let ok = res.status().is_success();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !ok {
        bail!("exchanging the code: {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("refused"));
    }
    Ok(Some(saved(&v, client_id, server, key)?))
}

/// Keep the login, end the one it replaces, and say who it is.
async fn finish(api: &str, http: &reqwest::Client, json_out: bool, saved: Saved) -> anyhow::Result<()> {
    let access = saved.access_token.clone();
    remember(&access, saved.dpop_key.as_deref())?;
    let replaced = {
        let _lock = Lock::take()?;
        let mut all = load()?;
        let old = all.insert(api.to_string(), saved);
        save(&all)?;
        old
    };
    // The login this one replaces ends now, rather than lingering for its 30 days.
    if let Some(old) = replaced {
        let _ = form(http.post(&old.revocation_endpoint), &[("token", old.refresh_token.as_str())]).send().await;
    }

    let me = http.get(format!("{api}/v1/access")).roll_auth(&access).send().await?.json::<Value>().await.unwrap_or(Value::Null);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "api": api, "grant": me["grant"] }))?);
        return Ok(());
    }
    let g = &me["grant"];
    println!("Signed in to {api} as {} ({}).", g["name"].as_str().unwrap_or("roll CLI"), g["id"].as_str().unwrap_or_default());
    if g["pending"] == true {
        println!("It waits for an admin's approval (they're mailed): commands work once one approves it.");
    }
    println!("Commands use it when ROLL_TOKEN, ROLL_IDENTITY and ROLL_ADMIN_TOKEN aren't set, and go to {api} when ROLL_API_URL isn't. `roll logout` ends it.");
    println!("Agents here learn to use it with `roll skill install`.");
    Ok(())
}

pub async fn logout(api: &str, json_out: bool) -> anyhow::Result<()> {
    let http = &oauth_client();
    let gone = {
        let _lock = Lock::take()?;
        let mut all = load()?;
        let gone = all.remove(api);
        if gone.is_some() {
            save(&all)?;
        }
        gone
    };
    let Some(s) = gone else {
        if json_out {
            println!("{}", json!({ "api": api, "signed_out": false }));
        } else {
            println!("Not signed in to {api}.");
        }
        return Ok(());
    };
    // Revoking the refresh token ends the connection and every access token it gave (RFC 7009).
    let revoked = form(http.post(&s.revocation_endpoint), &[("token", s.refresh_token.as_str())]).send().await.is_ok_and(|r| r.status().is_success());
    if json_out {
        println!("{}", json!({ "api": api, "signed_out": true, "revoked": revoked, "grant_id": s.grant_id }));
    } else if revoked {
        println!("Signed out of {api}: {} is revoked.", s.grant_id);
    } else {
        println!("Signed out here, but {api} couldn't be reached to revoke {}: revoke it with `roll token revoke {}`.", s.grant_id, s.grant_id);
    }
    Ok(())
}

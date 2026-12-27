//! The `pool.*` commands (docs/code/bots.md §6.3): this daemon hosting an org's pool
//! (`crate::pool`). Only roll's relay sends them. Each maps onto the proxy's management API
//! through `crate::pool::Management`, whose calls are fixed. A command that changes the pool
//! stores what it changes before it replies.
//!
//! Sign-ins never leave the proxy: the pasted address arrives sealed to this daemon and goes
//! straight to the proxy; a client key leaves only sealed to the home that asked for it.

use super::{Fail, Host, Res};
use crate::pool::{self, Call, Credentials, Ignored, Management, Stored};
use agent_proto::*;
use std::sync::Weak;

/// How often the accounts' health is read (and their caps held) while the pool runs.
const PASS_EVERY: std::time::Duration = std::time::Duration::from_secs(120);

/// The pool hosted here: commands change it one at a time.
#[derive(Default)]
pub(crate) struct Pooling {
    changing: tokio::sync::Mutex<()>,
    proxy: std::sync::Mutex<Option<tokio::process::Child>>,
    pass: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
    /// What streams from the org's other machines reach (`crate::pool::front`), once one came.
    front: tokio::sync::Mutex<Option<crate::pool::front::Front>>,
}

fn unix_now() -> i64 {
    (super::now() / 1000) as i64
}

impl Host {
    pub(super) fn pool_host(&self) -> Res<&crate::config::PoolHost> {
        self.config.pool.as_ref().ok_or_else(|| Fail::Invalid("this machine can't host a pool: its config.toml has no [pool] naming the proxy".into()))
    }

    fn pool_dir(&self) -> std::path::PathBuf {
        self.config.home.join("pool")
    }

    fn pool_stored(&self) -> Res<Stored> {
        self.store.setting::<Stored>(pool::SETTING)?.ok_or_else(|| Fail::NotFound("there's no pool on this machine: set it up first".into()))
    }

    /// The management API of the proxy this daemon started (none running: calls are refused where
    /// agents run as their own user, `pool.rs`'s "Who gets the key").
    fn pool_management(&self, stored: &Stored) -> Res<Management> {
        let proxy = self.pool.proxy.lock().unwrap().as_ref().and_then(|c| c.id());
        Ok(Management::new(self.pool_host()?.port, stored.management_key.clone(), proxy)?)
    }

    fn local_url(&self) -> Res<String> {
        Ok(format!("http://127.0.0.1:{}", self.pool_host()?.port))
    }

    /// At start: a pool set up here before runs again.
    pub(crate) fn spawn_pool_start(&self) {
        if self.config.pool.is_none() || !matches!(self.store.setting::<Stored>(pool::SETTING), Ok(Some(_))) {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(host) = me.upgrade() else { return };
            let _guard = host.pool.changing.lock().await;
            match host.pool_stored() {
                Ok(stored) => {
                    if let Err(e) = host.pool_run(&stored).await {
                        tracing::warn!("starting the pool's proxy: {e:?}");
                    }
                }
                Err(e) => tracing::warn!("starting the pool's proxy: {e:?}"),
            }
        });
    }

    /// Writes the proxy's config and starts it unless it runs, then waits for it to answer.
    /// Callers hold `changing`.
    async fn pool_run(&self, stored: &Stored) -> Res<()> {
        let cfg = self.pool_host()?;
        let dir = self.pool_dir();
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [dir.clone(), dir.join("auths")] {
                std::fs::create_dir_all(&d).map_err(|e| Fail::Internal(anyhow::anyhow!("making {}: {e}", d.display())))?;
                std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).map_err(|e| Fail::Internal(anyhow::anyhow!("{}: {e}", d.display())))?;
            }
        }
        let running = {
            let mut proxy = self.pool.proxy.lock().unwrap();
            match proxy.as_mut().map(|c| c.try_wait()) {
                Some(Ok(None)) => true,
                Some(_) => {
                    *proxy = None;
                    false
                }
                None => false,
            }
        };
        if running {
            return Ok(());
        }
        let yaml = pool::config_yaml(cfg.listen.as_deref(), cfg.port, &dir, stored)?;
        let path = dir.join("config.yaml");
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path).map_err(|e| Fail::Internal(anyhow::anyhow!("writing {}: {e}", path.display())))?;
            f.write_all(yaml.as_bytes()).map_err(|e| Fail::Internal(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        }
        if let Some(want) = &cfg.sha256
            && !pool::digest_matches(&cfg.proxy, want)?
        {
            return Err(Fail::Invalid(format!("{} isn't the pinned proxy release (its SHA-256 differs from [pool] sha256)", cfg.proxy.display())));
        }
        let child = tokio::process::Command::new(&cfg.proxy)
            .arg("-config")
            .arg(&path)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Fail::Invalid(format!("starting the pool's proxy {}: {e}", cfg.proxy.display())))?;
        *self.pool.proxy.lock().unwrap() = Some(child);
        let management = self.pool_management(stored)?;
        // Up when its management API answers.
        let mut last = None;
        for _ in 0..50 {
            match management.call::<Credentials>(Call::Credentials).await {
                Ok(_) => {
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        if let Some(e) = last {
            return Err(Fail::Internal(e.context("the pool's proxy started but doesn't answer")));
        }
        self.spawn_pool_pass();
        Ok(())
    }

    fn spawn_pool_pass(&self) {
        let mut pass = self.pool.pass.lock().unwrap();
        if pass.as_ref().is_some_and(|p| !p.is_finished()) {
            return;
        }
        let me: Weak<Host> = self.me.clone();
        *pass = Some(
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(PASS_EVERY).await;
                    let Some(host) = me.upgrade() else { return };
                    if let Err(e) = host.pool_status().await {
                        tracing::debug!("the pool's health pass: {e:?}");
                    }
                }
            })
            .abort_handle(),
        );
    }

    /// `pool.setup`.
    pub(crate) async fn pool_setup(&self, settings: PoolSettings) -> Res<Reply> {
        self.pool_host()?;
        {
            let _guard = self.pool.changing.lock().await;
            let mut stored = self.store.setting::<Stored>(pool::SETTING)?.unwrap_or_else(|| Stored { management_key: pool::new_key("rmk_"), ..Stored::default() });
            stored.settings = settings;
            self.store.put_setting(pool::SETTING, &stored)?;
            self.pool_run(&stored).await?;
            // A proxy that was running has an older config: what changes goes through its API.
            let management = self.pool_management(&stored)?;
            management.call::<Ignored>(Call::Strategy { strategy: stored.settings.strategy }).await?;
            management.call::<Ignored>(Call::ClientKeys { keys: stored.clients.values().map(|k| k.as_str()).collect() }).await?;
        }
        self.pool_status().await
    }

    /// `pool.settings`: the routing strategy.
    pub(crate) async fn pool_settings(&self, settings: PoolSettings) -> Res<Reply> {
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        stored.settings = settings;
        self.store.put_setting(pool::SETTING, &stored)?;
        self.pool_management(&stored)?.call::<Ignored>(Call::Strategy { strategy: stored.settings.strategy }).await?;
        Ok(Reply::Ok)
    }

    /// `pool.status`: the accounts' health, holding each member's cap on the way: an account at
    /// its cap is turned off in the proxy until its window resets, then on again (unless its
    /// member turned it off).
    pub(crate) async fn pool_status(&self) -> Res<Reply> {
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        let cfg = self.pool_host()?;
        let management = self.pool_management(&stored)?;
        let mut status = PoolStatus {
            running: false,
            version: cfg.version.clone(),
            url: cfg.url.clone(),
            local_url: self.local_url()?,
            accounts: Vec::new(),
            clients: stored.clients.keys().cloned().collect(),
            error: None,
        };
        if let Err(e) = self.pool_run(&stored).await {
            status.error = Some(match e {
                Fail::Internal(e) => format!("{e:#}"),
                Fail::Invalid(m) | Fail::NotFound(m) | Fail::Conflict(m) | Fail::Provider(m) => m,
            });
            return Ok(Reply::PoolStatus(status));
        }
        let creds = match management.call::<Credentials>(Call::Credentials).await {
            Ok(c) => c,
            Err(e) => {
                status.error = Some(format!("{e:#}"));
                return Ok(Reply::PoolStatus(status));
            }
        };
        status.running = true;
        let now = unix_now();
        let mut changed = false;
        for cred in creds.files.iter().take(pool_limits::ACCOUNTS) {
            let hold = stored.accounts.entry(cred.name.clone()).or_default();
            let over = cred.over_cap(hold, now);
            let capped = over.is_some();
            if capped != hold.capped || over.flatten() != hold.capped_until {
                hold.capped = capped;
                hold.capped_until = over.flatten();
                changed = true;
            }
            let disabled = !hold.enabled || hold.capped;
            if disabled != cred.disabled {
                management.call::<Ignored>(Call::CredentialStatus { name: &cred.name, disabled }).await?;
            }
            let mut health = cred.health(hold, now);
            if health.state == PoolAccountState::Off && hold.enabled && !disabled {
                // Back on just now: its summary was read before.
                health.state = if health.windows.is_empty() { PoolAccountState::Unknown } else { PoolAccountState::Ready };
            }
            let requests = match (cred.success, cred.failed) {
                (None, None) => None,
                (s, f) => Some(s.unwrap_or(0) + f.unwrap_or(0)),
            };
            status.accounts.push(PoolAccountInfo { name: cred.name.clone(), provider: cred.provider(), health, requests });
        }
        // Accounts the proxy no longer has are forgotten.
        let before = stored.accounts.len();
        stored.accounts.retain(|name, _| creds.files.iter().any(|c| &c.name == name));
        if changed || before != stored.accounts.len() {
            self.store.put_setting(pool::SETTING, &stored)?;
        }
        Ok(Reply::PoolStatus(status))
    }

    /// `pool.signin.start`.
    pub(crate) async fn pool_signin_start(&self, provider: &str) -> Res<Reply> {
        if !pool_limits::PROVIDERS.contains(&provider) {
            return Err(Fail::Invalid(format!("the pool takes accounts of {}", pool_limits::PROVIDERS.join(", "))));
        }
        let stored = self.pool_stored()?;
        let started: pool::AuthUrl = self.pool_management(&stored)?.call(Call::SigninStart { provider }).await?;
        check_id("the sign-in's state", &started.state).map_err(Fail::Invalid)?;
        if started.url.len() > 8192 || !started.url.starts_with("https://") {
            return Err(Fail::Invalid("the proxy's sign-in link isn't an https address".into()));
        }
        Ok(Reply::PoolSignin(PoolSigninStarted { url: started.url, state: started.state }))
    }

    /// `pool.signin.finish`: opens the pasted address (sealed to this daemon for this sign-in),
    /// checks it's this sign-in's, and hands it to the proxy. It's never stored or logged.
    pub(crate) async fn pool_signin_finish(&self, signin: &str, state: &str, sealed: &SealedSecret) -> Res<Reply> {
        check_id("the sign-in", signin).map_err(Fail::Invalid)?;
        check_id("the sign-in's state", state).map_err(Fail::Invalid)?;
        let opened = self.seal.open_with(&agent_proto::pool::signin_context(signin), sealed).map_err(|_| Fail::Invalid("the address wasn't sealed to the pool's machine for this sign-in".into()))?;
        let address = opened.expose().trim();
        let url = reqwest::Url::parse(address).map_err(|_| Fail::Invalid("paste the whole address the browser shows".into()))?;
        if address.len() > 8192 || !url.query_pairs().any(|(k, v)| k == "state" && v == state) {
            return Err(Fail::Invalid("that address isn't this sign-in's: start again and paste the address it ends on".into()));
        }
        let stored = self.pool_stored()?;
        self.pool_management(&stored)?.call::<Ignored>(Call::SigninFinish { state, redirect_url: address }).await?;
        Ok(Reply::Ok)
    }

    /// `pool.signin.status`: once it's `ok`, the account it made, by the proxy's name for it.
    pub(crate) async fn pool_signin_status(&self, state: &str) -> Res<Reply> {
        check_id("the sign-in's state", state).map_err(Fail::Invalid)?;
        let stored = self.pool_stored()?;
        let management = self.pool_management(&stored)?;
        let status: pool::AuthStatus = management.call(Call::SigninStatus { state }).await?;
        let answer = match status.status.as_str() {
            "wait" => PoolSigninStatus { state: PoolSigninState::Wait, error: None, account: None },
            "ok" => {
                let creds = management.call::<Credentials>(Call::Credentials).await?;
                let account = status.auth_id.and_then(|id| creds.files.into_iter().find(|c| c.id.as_deref() == Some(id.as_str()) || c.name == id)).map(|c| c.name);
                PoolSigninStatus { state: PoolSigninState::Ok, error: None, account }
            }
            // The proxy's own words can quote the provider's answer: roll says it in its own.
            _ => PoolSigninStatus { state: PoolSigninState::Error, error: Some("the provider didn't finish the sign-in: start again".into()), account: None },
        };
        Ok(Reply::PoolSigninStatus(answer))
    }

    /// `pool.signin.cancel`.
    pub(crate) async fn pool_signin_cancel(&self, state: &str) -> Res<Reply> {
        check_id("the sign-in's state", state).map_err(Fail::Invalid)?;
        let stored = self.pool_stored()?;
        self.pool_management(&stored)?.call::<Ignored>(Call::SigninCancel { state }).await?;
        Ok(Reply::Ok)
    }

    /// `pool.account.set`: its order to the proxy; its switch and cap kept here and held.
    pub(crate) async fn pool_account_set(&self, account: &str, settings: PoolAccountSettings) -> Res<Reply> {
        check_id("the account", account).map_err(Fail::Invalid)?;
        settings.check().map_err(Fail::Invalid)?;
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        let management = self.pool_management(&stored)?;
        let creds = management.call::<Credentials>(Call::Credentials).await?;
        let cred = creds.files.iter().find(|c| c.name == account).ok_or_else(|| Fail::NotFound(format!("the pool has no account {account}")))?;
        management.call::<Ignored>(Call::CredentialOrder { name: account, priority: settings.priority, weight: settings.weight }).await?;
        let hold = stored.accounts.entry(account.to_string()).or_default();
        hold.set(&settings);
        let over = cred.over_cap(hold, unix_now());
        hold.capped = over.is_some();
        hold.capped_until = over.flatten();
        let disabled = !hold.enabled || hold.capped;
        self.store.put_setting(pool::SETTING, &stored)?;
        if disabled != cred.disabled {
            management.call::<Ignored>(Call::CredentialStatus { name: account, disabled }).await?;
        }
        Ok(Reply::Ok)
    }

    /// `pool.account.remove`: the proxy deletes the account's sign-in from its disk.
    pub(crate) async fn pool_account_remove(&self, account: &str) -> Res<Reply> {
        check_id("the account", account).map_err(Fail::Invalid)?;
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        self.pool_management(&stored)?.call::<Ignored>(Call::CredentialDelete { name: account }).await?;
        if stored.accounts.remove(account).is_some() {
            self.store.put_setting(pool::SETTING, &stored)?;
        }
        Ok(Reply::Ok)
    }

    /// The pool's front's port, the proxy started first when it isn't running.
    pub(crate) async fn pool_front(&self) -> Res<u16> {
        let port = self.pool_host()?.port;
        {
            let _guard = self.pool.changing.lock().await;
            let stored = self.pool_stored()?;
            self.pool_run(&stored).await?;
        }
        let mut front = self.pool.front.lock().await;
        if let Some(f) = front.as_ref().filter(|f| f.proxy_port == port) {
            return Ok(f.port);
        }
        let f = crate::pool::front::start(port).await.map_err(Fail::Internal)?;
        let at = f.port;
        *front = Some(f);
        Ok(at)
    }

    /// `pool.client`: the home's client key (made the first time), sealed to the home (as
    /// `endpoint`'s key, for a machine on the pool).
    pub(crate) async fn pool_client(&self, client: &str, seal_key: &str, endpoint: Option<&str>) -> Res<Reply> {
        check_id("the client", client).map_err(Fail::Invalid)?;
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        let key = match stored.clients.get(client) {
            Some(k) => k.clone(),
            None => {
                if stored.clients.len() >= pool_limits::CLIENTS {
                    return Err(Fail::Invalid(format!("a pool has at most {} client keys", pool_limits::CLIENTS)));
                }
                let key = pool::new_key("rpk_");
                stored.clients.insert(client.to_string(), key.clone());
                self.store.put_setting(pool::SETTING, &stored)?;
                self.pool_management(&stored)?.call::<Ignored>(Call::ClientKeys { keys: stored.clients.values().map(|k| k.as_str()).collect() }).await?;
                key
            }
        };
        let context = match endpoint {
            Some(e) => SealedSecret::context(e),
            None => agent_proto::pool::client_context(client),
        };
        let sealed = seal::seal_with(seal_key, &context, &key).map_err(Fail::Invalid)?;
        let cfg = self.pool_host()?;
        Ok(Reply::PoolClient(PoolClientKey { client: client.to_string(), sealed, url: cfg.url.clone(), local_url: self.local_url()? }))
    }

    /// `pool.client.revoke`.
    pub(crate) async fn pool_client_revoke(&self, client: &str) -> Res<Reply> {
        let _guard = self.pool.changing.lock().await;
        let mut stored = self.pool_stored()?;
        if stored.clients.remove(client).is_some() {
            self.store.put_setting(pool::SETTING, &stored)?;
            self.pool_management(&stored)?.call::<Ignored>(Call::ClientKeys { keys: stored.clients.values().map(|k| k.as_str()).collect() }).await?;
        }
        Ok(Reply::Ok)
    }

    /// `pool.cooldown.reset`.
    pub(crate) async fn pool_cooldown_reset(&self) -> Res<Reply> {
        let stored = self.pool_stored()?;
        self.pool_management(&stored)?.call::<Ignored>(Call::CooldownReset).await?;
        Ok(Reply::Ok)
    }

    /// `pool.remove`: the proxy stopped, and everything of the pool here deleted, every sign-in
    /// included.
    pub(crate) async fn pool_remove(&self) -> Res<Reply> {
        let _guard = self.pool.changing.lock().await;
        if let Some(pass) = self.pool.pass.lock().unwrap().take() {
            pass.abort();
        }
        self.pool.front.lock().await.take();
        let child = self.pool.proxy.lock().unwrap().take();
        if let Some(mut child) = child {
            let _ = child.kill().await;
        }
        let dir = self.pool_dir();
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| Fail::Internal(anyhow::anyhow!("deleting {}: {e}", dir.display())))?;
        }
        self.store.delete_setting(pool::SETTING)?;
        Ok(Reply::Ok)
    }
}

fn check_id(what: &str, id: &str) -> Result<(), String> {
    agent_proto::pool::check_id(what, id)
}

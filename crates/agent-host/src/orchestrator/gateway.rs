//! The `gateway.*` commands (docs/code/gateway.md): this daemon hosting roll's model gateway
//! (`crate::gateway`). Each command that changes something stores it, applies it, says `hello`
//! again and only then replies. A client key is minted by the gateway, sealed at once to the
//! machine that will use it (as its `roll-gateway` endpoint's key) and dropped: it is never
//! stored here, logged or put in a reply in the clear.
//!
//! Subscriptions (`gateway.signin.*`, `gateway.account.remove`): the gateway signs an account in
//! on this machine and keeps its tokens in `gateway.db`; replies carry a sign-in's address and
//! code, an account's id and health, never a token. The first account of a provider adds the
//! upstream `<provider>-subscription` (its default models) unless one of that provider is there.
//!
//! Moving it (`gateway.export` here, `gateway.import` on the machine it moves to; only roll's
//! relay sends either): the keys and sign-ins leave in one box sealed to the other daemon for
//! that move, and nothing changes here until the relay removes the gateway, once the other machine
//! took them in.
//!
//! Also the member side's hooks: whether a provider's gateway endpoint is used for its next
//! process (the fallback) and the per-thread attribution variables.

use super::{Fail, Host, Res};
use crate::endpoints::{self, Live};
use crate::gateway::{self, Hosted, Stored};
use agent_proto::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Weak;
use std::time::Duration;

/// The hosted gateway: commands change it one at a time, readers take a clone.
#[derive(Default)]
pub(crate) struct Hosting {
    changing: tokio::sync::Mutex<()>,
    live: std::sync::Mutex<Option<Hosted>>,
}

impl Host {
    fn hosted(&self) -> Option<Hosted> {
        self.gateway.live.lock().unwrap().clone()
    }

    fn hosted_or_404(&self) -> Res<Hosted> {
        self.hosted().ok_or_else(|| Fail::NotFound("there's no gateway on this machine: set it up first".into()))
    }

    /// Where a relay-forwarded stream to the gateway goes (docs/code/gateway.md, "Reachability"):
    /// its IPv4 loopback listener, only while that one is bound. Never another address.
    pub(crate) fn gateway_port(&self) -> Result<u16, String> {
        let Some(hosted) = self.hosted() else { return Err("there's no gateway on this machine".into()) };
        let port = hosted.stored.settings.port;
        let loopback = format!("{}:{port}", std::net::Ipv4Addr::LOCALHOST);
        match hosted.gateway.run_state() {
            GatewayRun::Running { addresses, .. } | GatewayRun::Failed { addresses, .. } if addresses.contains(&loopback) => Ok(port),
            GatewayRun::Failed { error, .. } => Err(format!("the gateway isn't serving on its machine: {error}")),
            _ => Err("the gateway is turned off on its machine".into()),
        }
    }

    /// Tests only: the hosted gateway (to point its providers at a mock).
    #[doc(hidden)]
    pub fn hosted_gateway_for_tests(&self) -> Option<model_gateway::Gateway> {
        self.hosted().map(|h| h.gateway)
    }

    /// What `hello` says about the hosted gateway.
    pub(crate) fn gateway_info(&self) -> Option<Box<GatewayInfo>> {
        self.hosted().map(|h| Box::new(h.info()))
    }

    fn gateway_dir(&self) -> std::path::PathBuf {
        self.config.home.join("gateway")
    }

    /// At start: a gateway set up here before runs again (in the background: 1Password may wait
    /// on its unlock).
    pub(crate) fn spawn_gateway_start(&self) {
        let stored = match self.store.setting::<Stored>(gateway::SETTING) {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => return tracing::warn!("ignoring the machine's stored gateway: {e:#}"),
        };
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(host) = me.upgrade() else { return };
            let _guard = host.gateway.changing.lock().await;
            if let Err(e) = host.gateway_apply(stored).await {
                tracing::warn!("starting the gateway: {e:?}");
            }
            host.publish_info().await;
        });
    }

    /// Opens the gateway if it isn't, reads references, and applies `stored`. Callers hold
    /// `changing` and have stored it.
    async fn gateway_apply(&self, stored: Stored) -> Res<Hosted> {
        let previous = self.hosted();
        let gw = match &previous {
            Some(h) => h.gateway.clone(),
            None => {
                let dir = self.gateway_dir();
                std::fs::create_dir_all(&dir).map_err(|e| Fail::Internal(anyhow::anyhow!("making {}: {e}", dir.display())))?;
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
                }
                model_gateway::Gateway::open(&dir).await?
            }
        };
        let refs = gateway::resolve_refs(&stored.settings, previous.as_ref().map_or(&BTreeMap::new(), |h| &h.refs)).await;
        let watcher = match previous.as_ref().and_then(|h| h.watcher.clone()) {
            Some(w) => Some(w),
            None => Some(spawn_watcher(self.me.clone(), gw.clone())),
        };
        let hosted = Hosted { gateway: gw, stored, refs, watcher };
        hosted.gateway.refuse_keys(hosted.refused());
        let run = hosted.gateway.apply(hosted.stored.settings.clone(), hosted.keys()).await;
        tracing::info!("the gateway is {}", describe(&run));
        *self.gateway.live.lock().unwrap() = Some(hosted.clone());
        Ok(hosted)
    }

    /// `gateway.configure`: check, store (keys of upstreams that are gone, and sealed keys of
    /// upstreams that now read 1Password, are forgotten), apply, `hello`, reply.
    pub(crate) async fn gateway_configure(&self, settings: GatewaySettings) -> Res<Reply> {
        let settings = settings.check().map_err(Fail::Invalid)?;
        let _guard = self.gateway.changing.lock().await;
        let mut stored = self.hosted().map(|h| h.stored).unwrap_or_default();
        stored.keys.retain(|id, _| settings.upstream(id).is_some_and(|u| u.key_ref.is_none()));
        stored.settings = settings;
        self.store.put_setting(gateway::SETTING, &stored)?;
        self.gateway_apply(stored).await?;
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.key`: an upstream's key, sealed to this daemon for that upstream, or cleared.
    pub(crate) async fn gateway_key(&self, upstream: &str, key: KeyChange) -> Res<Reply> {
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.hosted_or_404()?;
        let spec = hosted.stored.settings.upstream(upstream).ok_or_else(|| Fail::NotFound(format!("upstream {upstream}")))?;
        let mut stored = hosted.stored.clone();
        match key {
            KeyChange::Keep => return Ok(Reply::Ok),
            KeyChange::Clear => {
                stored.keys.remove(upstream);
            }
            KeyChange::Set { sealed } => {
                if spec.key_ref.is_some() {
                    return Err(Fail::Invalid(format!("{upstream}'s key is a reference: clear it to seal one")));
                }
                let opened = self.seal.open_with(&gateway::upstream_key_context(upstream), &sealed).map_err(Fail::Invalid)?;
                stored.keys.insert(upstream.to_string(), zeroize::Zeroizing::new(opened.expose().to_string()));
            }
        }
        self.store.put_setting(gateway::SETTING, &stored)?;
        self.gateway_apply(stored).await?;
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.upstream_key`: an upstream's `roll://` key from roll's relay, or why roll secrets
    /// won't give it. Kept in memory only; applied at once (a refusal also bars the upstream's
    /// provider), then `hello`.
    pub(crate) async fn gateway_upstream_key(&self, upstream: &str, key: RefKey) -> Res<Reply> {
        let _guard = self.gateway.changing.lock().await;
        let mut hosted = self.hosted_or_404()?;
        let reference = match hosted.stored.settings.upstream(upstream) {
            Some(u) if u.roll_ref().is_some() => u.key_ref.clone().unwrap_or_default(),
            _ => return Err(Fail::NotFound(format!("upstream {upstream} with a roll:// key"))),
        };
        let resolved = match key {
            RefKey::Set { sealed } => {
                let opened = self.seal.open_with(&gateway::upstream_ref_context(upstream), &sealed).map_err(Fail::Invalid)?;
                gateway::Resolved { reference, value: Ok(opened), refused: false }
            }
            RefKey::Refused { reason } => gateway::Resolved { reference, value: Err(format!("roll secrets: {}", reason.chars().take(500).collect::<String>())), refused: true },
        };
        hosted.refs.insert(upstream.to_string(), resolved);
        hosted.gateway.refuse_keys(hosted.refused());
        hosted.gateway.apply(hosted.stored.settings.clone(), hosted.keys()).await;
        *self.gateway.live.lock().unwrap() = Some(hosted);
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.client.issue`: a new client key, sealed to `seal_key` and dropped: a machine's as
    /// its `roll-gateway` endpoint's key (the member's own `endpoint.set` opens it), a public
    /// one with [`agent_proto::gateway::PUBLIC_KEY_CONTEXT`] for the browser that asked. The reply
    /// carries the key's hash (the relay keeps it to refuse unknown keys and revoke leaked ones).
    pub(crate) async fn gateway_client_issue(&self, new: model_gateway::store::NewClient, seal_key: &str) -> Res<Reply> {
        let name = new.name.trim();
        if name.is_empty() || name.len() > gateway_limits::NAME || name.chars().any(char::is_control) {
            return Err(Fail::Invalid(format!("a client's name is one line of 1 to {} bytes", gateway_limits::NAME)));
        }
        if new.public && new.machine.is_some() {
            return Err(Fail::Invalid("a key for the public address is a person's or a computer's, not a machine's".into()));
        }
        new.limits.clone().check().map_err(Fail::Invalid)?;
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.hosted_or_404()?;
        let (client, key, hash) = hosted.gateway.issue_client_with(&new)?;
        let sealed = match new.public {
            true => endpoints::seal_with(seal_key, agent_proto::gateway::PUBLIC_KEY_CONTEXT, key.expose()),
            false => endpoints::seal(seal_key, gateway_limits::ENDPOINT_ID, key.expose()),
        };
        drop(key);
        let sealed = match sealed {
            Ok(s) => s,
            Err(e) => {
                // Nobody can ever use it: take it back.
                if let Err(e) = hosted.gateway.revoke_client(&client.id) {
                    tracing::warn!(client = %client.id, "revoking a client key nobody got: {e:#}");
                }
                return Err(Fail::Invalid(format!("the seal key isn't one: {e}")));
            }
        };
        self.publish_info().await;
        Ok(Reply::GatewayClient(IssuedClient { client, sealed, key_hash: Some(hash) }))
    }

    /// `gateway.client.limits`: a client's name or limits, from its next request.
    pub(crate) async fn gateway_client_limits(&self, client: &str, name: Option<&str>, limits: KeyLimits) -> Res<Reply> {
        let limits = limits.check().map_err(Fail::Invalid)?;
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.hosted_or_404()?;
        if !hosted.gateway.set_client_limits(client, name, limits).map_err(|e| Fail::Invalid(format!("{e:#}")))? {
            return Err(Fail::NotFound(format!("client {client}")));
        }
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    pub(crate) async fn gateway_client_revoke(&self, client: &str) -> Res<Reply> {
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.hosted_or_404()?;
        if !hosted.gateway.revoke_client(client)? {
            return Err(Fail::NotFound(format!("client {client}")));
        }
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    pub(crate) async fn gateway_test(&self, upstream: Option<&str>) -> Res<Reply> {
        let hosted = self.hosted_or_404()?;
        if let Some(u) = upstream
            && hosted.stored.settings.upstream(u).is_none()
        {
            return Err(Fail::NotFound(format!("upstream {u}")));
        }
        Ok(Reply::GatewayTested { checks: hosted.gateway.test(upstream).await })
    }

    /// `gateway.remove`: stop it and forget it here: settings, keys, clients and history. Done
    /// when there's nothing to remove.
    pub(crate) async fn gateway_remove(&self) -> Res<Reply> {
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.gateway.live.lock().unwrap().take();
        self.store.delete_setting(gateway::SETTING)?;
        if let Some(h) = hosted {
            if let Some(w) = &h.watcher {
                w.abort();
            }
            h.gateway.wipe().await?;
        }
        let dir = self.gateway_dir();
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("removing {}: {e}", dir.display());
        }
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.signin.start`: asks the provider for a device code, or makes a browser
    /// sign-in's address. The reply is what the person opens (and the code they type).
    /// `added_by` is who the account will be (a roll user id; the relay says, whoever asked).
    pub(crate) async fn gateway_signin_start(&self, provider: SubscriptionProvider, flow: Option<SigninFlow>, added_by: Option<String>) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        let added_by = added_by.filter(|b| !b.is_empty() && b.len() <= gateway_limits::USER_ID && !b.chars().any(char::is_control));
        Ok(Reply::GatewaySignin(gw.signin_start(provider, flow, added_by).await.map_err(signin_fail)?))
    }

    /// `gateway.signin.finish`: a browser sign-in's pasted address (or code), sealed to this
    /// daemon for this sign-in; the gateway exchanges it and keeps the account.
    pub(crate) async fn gateway_signin_finish(&self, id: &str, sealed: &SealedSecret) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        let opened = self.seal.open_with(&gateway::signin_context(id), sealed).map_err(Fail::Invalid)?;
        let pasted = model_gateway::Secret::new(opened.expose().to_string());
        drop(opened);
        let status = gw.signin_finish(id, &pasted).await.map_err(signin_fail)?;
        Ok(Reply::GatewaySigninStatus(status))
    }

    pub(crate) async fn gateway_signin_status(&self, id: &str) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        gw.signin_status(id).map(Reply::GatewaySigninStatus).ok_or_else(|| Fail::NotFound(format!("sign-in {id}")))
    }

    pub(crate) async fn gateway_signin_cancel(&self, id: &str) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        if !gw.signin_cancel(id) {
            return Err(Fail::NotFound(format!("sign-in {id}")));
        }
        Ok(Reply::Ok)
    }

    /// `gateway.account.remove`: signs an account out here (its tokens are deleted).
    pub(crate) async fn gateway_account_remove(&self, account: &str) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        if !gw.remove_account(account)? {
            return Err(Fail::NotFound(format!("account {account}")));
        }
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.account.pause`: no request goes to it until it's resumed (it stays signed in).
    pub(crate) async fn gateway_account_pause(&self, account: &str, paused: bool) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        if !gw.pause_account(account, paused).await? {
            return Err(Fail::NotFound(format!("account {account}")));
        }
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.restart`: stop it and open it again from what's stored (listeners bound again;
    /// circuits, cool-downs and sign-ins in progress forgotten). Its `roll://` keys stay as the
    /// relay last sent them.
    pub(crate) async fn gateway_restart(&self) -> Res<Reply> {
        let _guard = self.gateway.changing.lock().await;
        let Some(old) = self.gateway.live.lock().unwrap().take() else {
            return Err(Fail::NotFound("there's no gateway on this machine: set it up first".into()));
        };
        if let Some(w) = &old.watcher {
            w.abort();
        }
        old.gateway.stop().await;
        let Hosted { stored, refs, .. } = old;
        let gw = match model_gateway::Gateway::open(&self.gateway_dir()).await {
            Ok(gw) => gw,
            Err(e) => {
                // Not running now; at the next start it opens from what's stored.
                self.publish_info().await;
                return Err(e.into());
            }
        };
        let hosted = Hosted { watcher: Some(spawn_watcher(self.me.clone(), gw.clone())), gateway: gw, stored, refs };
        hosted.gateway.refuse_keys(hosted.refused());
        let run = hosted.gateway.apply(hosted.stored.settings.clone(), hosted.keys()).await;
        tracing::info!("the gateway restarted: {}", describe(&run));
        *self.gateway.live.lock().unwrap() = Some(hosted);
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `gateway.export`: everything of the hosted gateway that's secret (its upstreams' sealed
    /// keys, its accounts' sign-ins) sealed to `seal_key` for `move_id`, and what can't move. The
    /// reply is the box alone; nothing changes here (the relay removes the gateway here only once
    /// the other machine took the box in).
    pub(crate) async fn gateway_export(&self, move_id: &str, seal_key: &str) -> Res<Reply> {
        check_move(move_id)?;
        let _guard = self.gateway.changing.lock().await;
        let hosted = self.hosted_or_404()?;
        let (accounts, left) = hosted.gateway.export_accounts()?;
        let clients = hosted.gateway.export_clients()?;
        let moving = gateway::Moving { keys: hosted.stored.keys.clone(), accounts, left, clients };
        let plain = zeroize::Zeroizing::new(serde_json::to_string(&moving).map_err(|e| Fail::Internal(e.into()))?);
        drop(moving);
        let sealed = endpoints::seal_with(seal_key, &gateway::move_context(move_id), &plain).map_err(|e| Fail::Invalid(format!("the machine's seal key isn't one: {e}")))?;
        drop(plain);
        agent_proto::gateway::check_move_box(&sealed).map_err(|_| Fail::Invalid("the gateway holds more than one move carries (2 MiB): remove accounts or keys it no longer uses first".into()))?;
        Ok(Reply::GatewayExported { sealed })
    }

    /// `gateway.import`: the gateway runs here with `settings` and what the box carries (opened
    /// only with this move's context). Keys are stored as `gateway.key` stores them, accounts
    /// taken in beside any here. Replies what it took and what it couldn't, once applied.
    pub(crate) async fn gateway_import(&self, move_id: &str, settings: GatewaySettings, sealed: &SealedSecret) -> Res<Reply> {
        check_move(move_id)?;
        let settings = settings.check().map_err(Fail::Invalid)?;
        let plain = self.seal.open_bytes(&gateway::move_context(move_id), sealed, gateway_limits::MOVE_SEALED).map_err(|e| Fail::Invalid(format!("the gateway's box: {e}")))?;
        let moving: gateway::Moving = serde_json::from_slice(&plain).map_err(|_| Fail::Invalid("the gateway's box doesn't read".into()))?;
        drop(plain);
        let _guard = self.gateway.changing.lock().await;
        let mut stored = self.hosted().map(|h| h.stored).unwrap_or_default();
        let gateway::Moving { keys, accounts, left: carried, clients } = moving;
        let mut taken = 0;
        for (id, key) in keys {
            if settings.upstream(&id).is_some_and(|u| u.key_ref.is_none()) {
                stored.keys.insert(id, key);
                taken += 1;
            }
        }
        stored.keys.retain(|id, _| settings.upstream(id).is_some_and(|u| u.key_ref.is_none()));
        stored.settings = settings;
        self.store.put_setting(gateway::SETTING, &stored)?;
        let hosted = self.gateway_apply(stored).await?;
        let (took, mut left) = hosted.gateway.import_accounts(accounts).await;
        left.splice(0..0, carried);
        if let Err(e) = hosted.gateway.import_clients(&clients) {
            left.push(MoveLeft { what: "the public address's keys".into(), why: format!("they couldn't be kept here ({e:#}): make new ones") });
        }
        // A 1Password key is read where the gateway runs: here, now.
        for u in &hosted.stored.settings.upstreams {
            if u.key_ref.is_some()
                && u.roll_ref().is_none()
                && let Some(Err(e)) = hosted.refs.get(&u.id).map(|r| &r.value)
            {
                left.push(MoveLeft { what: format!("{}'s key", u.name), why: format!("its 1Password reference couldn't be read on this machine: {e}") });
            }
        }
        tracing::info!(accounts = took, keys = taken, left = left.len(), "the gateway moved here");
        self.publish_info().await;
        Ok(Reply::GatewayImported(GatewayImported { accounts: took, keys: taken, left }))
    }

    /// The first account of a provider: its upstream, when the settings have none of that
    /// provider (the owner may remove or change it after; it's only added again by a new
    /// account).
    async fn gateway_add_subscriptions(&self, providers: &[SubscriptionProvider]) {
        let _guard = self.gateway.changing.lock().await;
        let Some(hosted) = self.hosted() else { return };
        let mut settings = hosted.stored.settings.clone();
        let mut added = Vec::new();
        for &p in providers {
            let id = p.upstream_id();
            if settings.upstreams.iter().any(|u| u.provider == Some(p) || u.id == id) || added.contains(&p) {
                continue;
            }
            settings.upstreams.push(UpstreamSpec {
                id,
                name: format!("{} subscription", p.label()),
                kind: UpstreamKind::Subscription,
                base_url: None,
                region: None,
                project: None,
                models: p.default_models().iter().map(|m| m.to_string()).collect(),
                responses: false,
                headers: vec![],
                allow_private: false,
                key_ref: None,
                disabled: false,
                provider: Some(p),
                cloak: None,
                priority: None,
                weight: None,
                disable_cooling: None,
            });
            added.push(p);
        }
        if added.is_empty() {
            return;
        }
        let settings = match settings.check() {
            Ok(s) => s,
            Err(e) => return tracing::warn!("adding a subscription upstream: {e}"),
        };
        let mut stored = hosted.stored.clone();
        stored.settings = settings;
        if let Err(e) = self.store.put_setting(gateway::SETTING, &stored) {
            return tracing::warn!("storing the gateway's settings: {e:#}");
        }
        if let Err(e) = self.gateway_apply(stored).await {
            tracing::warn!("applying the gateway's settings: {e:?}");
        }
        tracing::info!("the gateway serves {} through their subscriptions", added.iter().map(|p| p.label()).collect::<Vec<_>>().join(", "));
    }

    pub(crate) async fn gateway_status(&self) -> Res<Reply> {
        Ok(Reply::GatewayStatus(self.hosted_or_404()?.gateway.status().await))
    }

    pub(crate) async fn gateway_usage(&self, from: Millis, to: Millis, by: UsageBy, bucket: UsageBucket, clients: &[String]) -> Res<Reply> {
        if from > to {
            return Err(Fail::Invalid("usage is from a time to a later one".into()));
        }
        if clients.len() > gateway_limits::USAGE_CLIENTS {
            return Err(Fail::Invalid(format!("usage is narrowed to at most {} client keys", gateway_limits::USAGE_CLIENTS)));
        }
        let gw = self.hosted_or_404()?.gateway;
        Ok(Reply::GatewayUsage(gw.usage(from, to, by, bucket, clients)?))
    }

    pub(crate) async fn gateway_log(&self, after: Option<u64>, before: Option<u64>, limit: u16, errors: bool) -> Res<Reply> {
        let limit = if limit == 0 { gateway_limits::LOG_PAGE } else { limit.min(gateway_limits::LOG_PAGE) };
        let gw = self.hosted_or_404()?.gateway;
        Ok(Reply::GatewayLog { entries: gw.log(after, before, limit, errors)? })
    }

    pub(crate) async fn gateway_log_body(&self, seq: u64) -> Res<Reply> {
        let gw = self.hosted_or_404()?.gateway;
        gw.log_body(seq)?.map(Reply::GatewayLogBody).ok_or_else(|| Fail::NotFound(format!("no bodies kept for request {seq}")))
    }

    /// The daemon is stopping: the gateway stops listening (requests in flight finish).
    pub(crate) async fn stop_gateway(&self) {
        let Some(h) = self.hosted() else { return };
        if let Some(w) = &h.watcher {
            w.abort();
        }
        h.gateway.stop().await;
    }

    // ── the member side ──

    /// Whether `live`'s variables are left off a provider's processes: a gateway endpoint with
    /// `fallback` that didn't answer its last health check.
    pub(crate) fn fallen_back(&self, live: &Live) -> bool {
        let spec = &live.stored.spec;
        spec.kind == EndpointKind::Gateway && spec.fallback && self.gateway_health.known_down(&spec.base_url)
    }

    /// Before a provider's process starts: if it uses a gateway endpoint with `fallback`, ask the
    /// gateway whether it answers (cached), and when that changed, give the providers their new
    /// config and say so in `hello` (the status says "roll gateway offline: using its own login").
    pub(crate) async fn check_gateway(&self, id: &ProviderId) {
        let base = {
            let endpoints = self.endpoints.lock().unwrap();
            let Some(live) = endpoints.iter().find(|l| l.stored.spec.serves(id)) else { return };
            let spec = &live.stored.spec;
            if spec.kind != EndpointKind::Gateway || !spec.fallback {
                return;
            }
            spec.base_url.clone()
        };
        let (up, changed) = self.gateway_health.check(&base).await;
        if changed {
            tracing::info!(provider = %id.0, "the roll gateway at {base} {}", if up { "answers again" } else { "doesn't answer: its providers use their own logins" });
            self.configure_providers();
            let me = self.me.clone();
            tokio::spawn(async move {
                if let Some(host) = me.upgrade() {
                    host.publish_info().await;
                }
            });
        }
    }

    /// The attribution variables for a session of `thread` (in `project`) on `id`, when that
    /// provider's requests go through a gateway now ([`gateway::attribution_env`]).
    pub(crate) fn gateway_attribution(&self, id: &ProviderId, env: &[(String, String)], thread: &ThreadId, project: &ProjectId) -> Vec<(String, String)> {
        let endpoints = self.endpoints.lock().unwrap();
        match endpoints.iter().find(|l| l.stored.spec.serves(id)) {
            Some(live) if live.stored.spec.kind == EndpointKind::Gateway && !self.fallen_back(live) => gateway::attribution_env(env, thread.as_str(), project.as_str()),
            _ => Vec::new(),
        }
    }
}

/// Says `hello` again whenever the gateway's run state changes (a listener failing, a retry
/// binding it) or its accounts do (at most twice a second); a new account of a provider the
/// settings don't serve adds its upstream.
fn spawn_watcher(me: Weak<Host>, gw: model_gateway::Gateway) -> tokio::task::AbortHandle {
    let mut run = gw.watch_run();
    let mut accounts = gw.watch_accounts();
    tokio::spawn(async move {
        let mut known: HashSet<String> = gw.accounts().into_iter().map(|a| a.id).collect();
        loop {
            tokio::select! {
                r = run.changed() => if r.is_err() { return },
                r = accounts.changed() => {
                    if r.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    accounts.borrow_and_update();
                    let now = gw.accounts();
                    let new: Vec<SubscriptionProvider> = now.iter().filter(|a| !known.contains(&a.id)).map(|a| a.provider).collect();
                    known = now.into_iter().map(|a| a.id).collect();
                    if !new.is_empty() && let Some(host) = me.upgrade() {
                        host.gateway_add_subscriptions(&new).await;
                    }
                }
            }
            let Some(host) = me.upgrade() else { return };
            host.publish_info().await;
        }
    })
    .abort_handle()
}

fn check_move(move_id: &str) -> Res<()> {
    agent_proto::gateway::check_move_id(move_id).map_err(Fail::Invalid)
}

fn signin_fail(e: model_gateway::subscription::SigninError) -> Fail {
    match e {
        model_gateway::subscription::SigninError::NotFound => Fail::NotFound("no such sign-in (it may have expired)".into()),
        model_gateway::subscription::SigninError::Invalid(why) => Fail::Invalid(why),
    }
}

fn describe(run: &GatewayRun) -> String {
    match run {
        GatewayRun::Stopped => "stopped".into(),
        GatewayRun::Running { addresses, .. } => format!("listening on {}", addresses.join(", ")),
        GatewayRun::Failed { error, .. } => format!("not serving: {error}"),
    }
}

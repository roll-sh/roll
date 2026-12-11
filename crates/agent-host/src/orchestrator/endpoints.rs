//! `endpoint.set`, `endpoint.remove` and `endpoint.check` (docs/code/agents.md, "Endpoints"), and
//! how endpoints reach the providers: [`Host::provider_config`] lays the endpoint a provider uses
//! over its config ([`crate::provider::Provider::endpoint_use`]), so its next process gets the base
//! URL and key, and nothing else does (terminals, records, `hello`).

use super::{Fail, Host, Res, now};
use crate::endpoints::{self, Live, Stored};
use crate::provider::ProviderConfig;
use agent_proto::*;
use std::time::Instant;

/// The bots' keys on the model gateway a machine keeps at most.
const BOT_GATEWAY_KEYS: usize = 64;

/// A `roll://` key's state until roll's relay sends it.
const WAITING: &str = "waiting for roll's relay to send this key from roll secrets";

impl Host {
    /// The stored endpoints; ones that no longer parse are dropped with a warning.
    pub(crate) fn stored_endpoints(store: &crate::store::Store) -> Vec<Live> {
        match store.setting::<Vec<Stored>>(endpoints::SETTING) {
            Ok(s) => s.unwrap_or_default().into_iter().map(Live::new).collect(),
            Err(e) => {
                tracing::warn!("ignoring the machine's stored endpoints: {e:#}");
                Vec::new()
            }
        }
    }

    fn save_endpoints(&self, list: &[Live]) -> Res<()> {
        let stored: Vec<&Stored> = list.iter().map(|l| &l.stored).collect();
        self.store.put_setting(endpoints::SETTING, &stored)?;
        Ok(())
    }

    /// `cfg` with the endpoint `id` uses laid over it, if it uses one.
    pub(crate) fn with_endpoint(&self, id: &ProviderId, cfg: ProviderConfig) -> ProviderConfig {
        let Ok(provider) = self.provider(id) else { return cfg };
        let live = self.endpoints.lock().unwrap().iter().find(|l| l.stored.spec.serves(id)).cloned();
        let Some(live) = live else { return cfg };
        if self.fallen_back(&live) {
            return cfg;
        }
        let key = live.key();
        match provider.endpoint_use(&live.stored.spec, key.as_ref().map(|k| k.expose())) {
            Ok(using) => using.apply(cfg),
            // Checked when the endpoint was set; a provider that changed its mind since gets none.
            Err(e) => {
                tracing::warn!(provider = %id.0, endpoint = %live.stored.spec.id, "not using the endpoint: {e}");
                cfg
            }
        }
    }

    /// A bot turn's provider config on the org's pool (docs/code/bots.md §6.3): the daemon's
    /// config and the machine's settings for the provider, with the pool as its `cliproxy`
    /// endpoint and none of the machine's own endpoints. Opens the pool's client key (sealed to
    /// this daemon for this home); the error never holds it.
    pub(crate) fn pool_use(&self, id: &ProviderId, pool: &agent_proto::BotPool) -> Res<ProviderConfig> {
        let provider = self.provider(id)?;
        if !matches!(id.as_str(), "claude" | "codex") {
            return Err(Fail::Invalid(format!("the org's pool serves Claude and Codex, not {}", provider.name())));
        }
        let spec = EndpointSpec {
            id: "roll-pool".into(),
            name: "the org's pool".into(),
            kind: agent_proto::EndpointKind::Cliproxy,
            base_url: pool.base_url.clone(),
            providers: vec![id.clone()],
            url_env: None,
            key_env: None,
            key_ref: None,
            fallback: false,
        }
        .check()
        .map_err(Fail::Invalid)?;
        let key = self.seal.open_with(&agent_proto::pool::client_context(&pool.client), &pool.sealed).map_err(|_| Fail::Invalid("the pool's client key wasn't sealed to this machine".into()))?;
        let using = provider.endpoint_use(&spec, Some(key.expose())).map_err(Fail::Invalid)?;
        Ok(using.apply(self.own_provider_config(id)))
    }

    /// A bot turn's provider config on the owner's model gateway (docs/code/bots.md §6.1): as
    /// [`Self::pool_use`], with the gateway as its `gateway` endpoint and the bot's own client key
    /// on this home (opened here, as a member's endpoint key is; the error never holds it).
    pub(crate) fn bot_gateway_use(&self, id: &ProviderId, gw: &agent_proto::BotGateway) -> Res<ProviderConfig> {
        let provider = self.provider(id)?;
        let spec = EndpointSpec {
            id: agent_proto::gateway_limits::ENDPOINT_ID.into(),
            name: "the model gateway".into(),
            kind: agent_proto::EndpointKind::Gateway,
            base_url: gw.base_url.clone(),
            providers: vec![id.clone()],
            url_env: None,
            key_env: None,
            key_ref: None,
            fallback: false,
        }
        .check()
        .map_err(Fail::Invalid)?;
        let key = self.open_bot_gateway_key(gw).map_err(Fail::Invalid)?;
        let using = provider.endpoint_use(&spec, Some(key.expose())).map_err(Fail::Invalid)?;
        Ok(using.apply(self.own_provider_config(id)))
    }

    /// The bot's key in `gw`'s box, opened; why not, when it isn't there or isn't sealed to this
    /// machine (`key_gone` at `bot.start`).
    fn open_bot_gateway_key(&self, gw: &agent_proto::BotGateway) -> Result<crate::endpoints::Secret, String> {
        let gone = || format!("the model gateway's key {} isn't kept on this machine", gw.client);
        let sealed = gw.sealed.as_ref().ok_or_else(gone)?;
        self.seal.open(agent_proto::gateway_limits::ENDPOINT_ID, sealed).map_err(|_| format!("the model gateway's key {} wasn't sealed to this machine", gw.client))
    }

    /// A bot's key on the model gateway, kept sealed in `agent.db` (`bot_gateway_keys`) when the
    /// relay sends its box, and taken from there when it names the client alone. `Ok(Err(why))`
    /// when the key is gone here: not kept, or a box this machine can't open (its seal key
    /// changed); the relay revokes it and issues another. Also the keys dropped to make room for
    /// it (the newest [`BOT_GATEWAY_KEYS`] are kept), for the relay to revoke.
    pub(crate) fn keep_bot_gateway_key(&self, mut gw: agent_proto::BotGateway) -> Res<Result<(agent_proto::BotGateway, Vec<String>), String>> {
        const SETTING: &str = "bot_gateway_keys";
        let mut kept: Vec<(String, agent_proto::SealedSecret)> = self.store.setting(SETTING)?.unwrap_or_default();
        let mut dropped = Vec::new();
        match &gw.sealed {
            Some(sealed) => {
                if let Err(why) = self.open_bot_gateway_key(&gw) {
                    return Ok(Err(why));
                }
                kept.retain(|(c, _)| c != &gw.client);
                kept.push((gw.client.clone(), sealed.clone()));
                let over = kept.len().saturating_sub(BOT_GATEWAY_KEYS);
                dropped = kept.drain(..over).map(|(c, _)| c).collect();
                self.store.put_setting(SETTING, &kept)?;
            }
            None => {
                gw.sealed = kept.iter().find(|(c, _)| c == &gw.client).map(|(_, s)| s.clone());
                if let Err(why) = self.open_bot_gateway_key(&gw) {
                    // A box it can't open is no use to keep.
                    if gw.sealed.is_some() {
                        kept.retain(|(c, _)| c != &gw.client);
                        self.store.put_setting(SETTING, &kept)?;
                    }
                    return Ok(Err(why));
                }
            }
        }
        Ok(Ok((gw, dropped)))
    }

    /// The endpoint a provider uses, for what `hello` says about it.
    pub(crate) fn endpoint_of(&self, id: &ProviderId) -> Option<EndpointInfo> {
        self.endpoints.lock().unwrap().iter().find(|l| l.stored.spec.serves(id)).map(Live::info)
    }

    pub(crate) fn endpoint_infos(&self) -> Vec<EndpointInfo> {
        self.endpoints.lock().unwrap().iter().map(Live::info).collect()
    }

    pub(crate) fn seal_key(&self) -> String {
        self.seal.public()
    }

    /// `endpoint.set`: check, open the key, store, give the providers their new config, send
    /// `hello` again, then reply. The models are listed in the background.
    pub(crate) async fn endpoint_set(&self, spec: EndpointSpec, key: KeyChange) -> Res<Reply> {
        let spec = spec.check().map_err(Fail::Invalid)?;
        for p in &spec.providers {
            let provider = self.provider(p)?;
            provider.endpoint_use(&spec, Some("k")).map_err(Fail::Invalid)?;
        }
        if spec.key_ref.is_some() && matches!(key, KeyChange::Set { .. }) {
            return Err(Fail::Invalid("an endpoint's key is sealed or a reference, not both".into()));
        }
        let opened = match &key {
            KeyChange::Set { sealed } => Some(self.seal.open(&spec.id, sealed).map_err(Fail::Invalid)?),
            _ => None,
        };
        // A `roll://` key comes from roll's relay (`endpoint.key`), never read here.
        let resolved = match &spec.key_ref {
            Some(_) if spec.roll_ref().is_some() => None,
            Some(r) => Some(endpoints::read_reference(r).await),
            None => None,
        };
        let _guard = self.configuring.lock().await;
        let mut list = self.endpoints.lock().unwrap().clone();
        let old = list.iter().position(|l| l.stored.spec.id == spec.id).map(|i| list.remove(i));
        if old.is_none() && list.len() >= endpoint_limits::ENDPOINTS {
            return Err(Fail::Invalid(format!("a machine has at most {} endpoints", endpoint_limits::ENDPOINTS)));
        }
        // A provider uses one endpoint: this one takes its providers from the others, and keeps
        // where they were (set again, it keeps what it took before and still serves).
        let mut taken: Vec<(ProviderId, String)> = old.as_ref().map(|o| o.stored.taken.iter().filter(|(p, _)| spec.serves(p)).cloned().collect()).unwrap_or_default();
        for other in &mut list {
            other.stored.spec.providers.retain(|p| {
                if !spec.serves(p) {
                    return true;
                }
                if !taken.iter().any(|(q, _)| q == p) {
                    taken.push((p.clone(), other.stored.spec.id.clone()));
                }
                false
            });
        }
        let same_server = old.as_ref().is_some_and(|o| o.stored.spec.base_url == spec.base_url && o.stored.spec.kind == spec.kind);
        let mut stored = Stored { spec: spec.clone(), key: None, models: Vec::new(), checked_at: None, error: None, taken };
        if let Some(o) = &old
            && same_server
        {
            stored.models = o.stored.models.clone();
            stored.checked_at = o.stored.checked_at;
        }
        // The same `roll://` reference set again keeps what the relay sent for it (it sends again
        // only when the key or who may read it changes); a new one waits for the relay.
        let kept = old.as_ref().filter(|o| spec.roll_ref().is_some() && o.stored.spec.key_ref == spec.key_ref).map(|o| (o.resolved.clone(), o.ref_error.clone()));
        stored.key = match (key, spec.key_ref.is_some()) {
            (_, true) | (KeyChange::Clear, _) => None,
            (KeyChange::Set { .. }, false) => opened.map(|k| zeroize::Zeroizing::new(k.expose().to_string())),
            (KeyChange::Keep, false) => old.and_then(|o| o.stored.key),
        };
        let mut live = Live::new(stored);
        match (resolved, kept) {
            (Some(Ok(k)), _) => live.resolved = Some(k),
            (Some(Err(e)), _) => live.ref_error = Some(e),
            (None, Some((k, e))) => (live.resolved, live.ref_error) = (k, e),
            (None, None) if spec.roll_ref().is_some() => live.ref_error = Some(WAITING.into()),
            (None, None) => {}
        }
        list.push(live);
        self.save_endpoints(&list)?;
        *self.endpoints.lock().unwrap() = list;
        // A gateway set again (a new key, another URL) is asked again before it's relied on.
        self.gateway_health.forget(&spec.base_url);
        self.configure_providers();
        self.probe_providers();
        self.publish_info().await;
        drop(_guard);
        self.spawn_listing(spec.id);
        Ok(Reply::Ok)
    }

    /// `endpoint.key`: an endpoint's `roll://` key from roll's relay, or why it can't be read.
    /// Kept in memory only; the providers get it (or lose it) from their next process, and `hello`
    /// says the endpoint's state (its `error` names a refusal).
    pub(crate) async fn endpoint_key(&self, id: &str, key: RefKey) -> Res<Reply> {
        let (resolved, error) = match key {
            RefKey::Set { sealed } => (Some(self.seal.open_with(&SealedSecret::ref_context(id), &sealed).map_err(Fail::Invalid)?), None),
            RefKey::Refused { reason } => (None, Some(format!("roll secrets: {}", reason.chars().take(500).collect::<String>()))),
        };
        let _guard = self.configuring.lock().await;
        {
            let mut list = self.endpoints.lock().unwrap();
            let Some(l) = list.iter_mut().find(|l| l.stored.spec.id == id && l.stored.spec.roll_ref().is_some()) else {
                return Err(Fail::NotFound(format!("endpoint {id} with a roll:// key")));
            };
            (l.resolved, l.ref_error) = (resolved, error);
        }
        self.configure_providers();
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `endpoint.remove`: forget it and its key; the providers it took from another endpoint go
    /// back to it (if it's still there and nothing else took them since), the rest to their own config.
    pub(crate) async fn endpoint_remove(&self, id: &str) -> Res<Reply> {
        let _guard = self.configuring.lock().await;
        let mut list = self.endpoints.lock().unwrap().clone();
        let Some(i) = list.iter().position(|l| l.stored.spec.id == id) else {
            return Err(Fail::NotFound(format!("endpoint {id}")));
        };
        let gone = list.remove(i);
        for (p, from) in gone.stored.taken {
            if list.iter().any(|l| l.stored.spec.serves(&p)) {
                continue;
            }
            if let Some(back) = list.iter_mut().find(|l| l.stored.spec.id == from) {
                back.stored.spec.providers.push(p);
            }
        }
        self.save_endpoints(&list)?;
        *self.endpoints.lock().unwrap() = list;
        self.configure_providers();
        self.probe_providers();
        self.publish_info().await;
        Ok(Reply::Ok)
    }

    /// `endpoint.check`: list the endpoint's models now and keep what it says.
    pub(crate) async fn endpoint_check(&self, id: &str) -> Res<Reply> {
        let found = self.endpoints.lock().unwrap().iter().find(|l| l.stored.spec.id == id).cloned();
        let Some(mut live) = found else { return Err(Fail::NotFound(format!("endpoint {id}"))) };
        if let Some(r) = live.stored.spec.key_ref.clone().filter(|_| live.stored.spec.roll_ref().is_none()) {
            match endpoints::read_reference(&r).await {
                Ok(k) => (live.resolved, live.ref_error) = (Some(k), None),
                Err(e) => (live.resolved, live.ref_error) = (None, Some(e)),
            }
        }
        let started = Instant::now();
        let listed = match &live.ref_error {
            Some(e) => Err(e.clone()),
            None => endpoints::list_models(&live.stored.spec, live.key().as_ref().map(|k| k.expose())).await,
        };
        let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let check = match &listed {
            Ok(models) => EndpointCheck { ok: true, models: models.len() as u32, ms, error: None },
            Err(e) => EndpointCheck { ok: false, models: 0, ms, error: Some(e.clone()) },
        };
        self.keep_listing(&live, listed).await?;
        Ok(Reply::EndpointChecked(check))
    }

    /// Lists an endpoint's models in the background (after it is set, and at start for those
    /// never listed) and says `hello` again with them.
    pub(crate) fn spawn_listing(&self, id: String) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(host) = me.upgrade() else { return };
            if let Err(e) = host.endpoint_check(&id).await {
                tracing::debug!(endpoint = %id, "listing the endpoint's models: {e:?}");
            }
        });
    }

    /// At start: read 1Password references (memory only), then list what was never listed.
    pub(crate) fn spawn_endpoints_start(&self) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(host) = me.upgrade() else { return };
            // 1Password's only: roll's relay sends the `roll://` ones once the link is up.
            let refs: Vec<(String, String)> = host
                .endpoints
                .lock()
                .unwrap()
                .iter_mut()
                .filter_map(|l| {
                    if l.stored.spec.roll_ref().is_some() {
                        l.ref_error = Some(WAITING.into());
                        return None;
                    }
                    Some((l.stored.spec.id.clone(), l.stored.spec.key_ref.clone()?))
                })
                .collect();
            if !refs.is_empty() {
                for (id, r) in refs {
                    let got = endpoints::read_reference(&r).await;
                    if let Some(l) = host.endpoints.lock().unwrap().iter_mut().find(|l| l.stored.spec.id == id) {
                        match got {
                            Ok(k) => (l.resolved, l.ref_error) = (Some(k), None),
                            Err(e) => (l.resolved, l.ref_error) = (None, Some(e)),
                        }
                    }
                }
                host.configure_providers();
                host.probe_providers();
                host.publish_info().await;
            }
            let unlisted: Vec<String> = host.endpoints.lock().unwrap().iter().filter(|l| l.stored.checked_at.is_none()).map(|l| l.stored.spec.id.clone()).collect();
            for id in unlisted {
                host.spawn_listing(id);
            }
        });
    }

    /// Keeps a listing's outcome on the endpoint (if it is still the same endpoint) and says
    /// `hello` again.
    async fn keep_listing(&self, was: &Live, listed: Result<Vec<EndpointModel>, String>) -> Res<()> {
        let _guard = self.configuring.lock().await;
        let mut list = self.endpoints.lock().unwrap().clone();
        let Some(l) = list.iter_mut().find(|l| l.stored.spec == was.stored.spec) else { return Ok(()) };
        l.stored.checked_at = Some(now());
        // A `roll://` key may have come from the relay while this listed: keep the newest.
        if l.stored.spec.roll_ref().is_none() {
            l.resolved = was.resolved.clone();
            l.ref_error = was.ref_error.clone();
        }
        match listed {
            Ok(models) => (l.stored.models, l.stored.error) = (models, None),
            Err(e) => l.stored.error = Some(e),
        }
        self.save_endpoints(&list)?;
        *self.endpoints.lock().unwrap() = list;
        // A reference read again may change the key the providers get.
        self.configure_providers();
        self.publish_info().await;
        Ok(())
    }
}

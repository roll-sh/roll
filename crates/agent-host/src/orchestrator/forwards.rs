//! `forward.listen` and `forward.close` (docs/code/bots.md §6.3, "the relay-forwarded port"):
//! this machine's forwarded ports, kept in `agent.db` and listened on again at start, and where a
//! stream the relay opens to this machine goes ([`Host::tunnel_port`]: the pool's front, the gateway,
//! a port of a sandbox).

use super::{Fail, Host, Res};
use agent_proto::*;
use std::collections::BTreeMap;

/// The `agent.db` setting forwards are kept under.
const SETTING: &str = "forwards";

impl Host {
    fn stored_forwards(&self) -> BTreeMap<String, ForwardInfo> {
        self.store.setting::<BTreeMap<String, ForwardInfo>>(SETTING).ok().flatten().unwrap_or_default()
    }

    /// At start: every forward listens again, on its port when it's free. On another port, the
    /// endpoint that follows it gets the new address.
    pub(crate) fn spawn_forwards_start(&self) {
        let stored = self.stored_forwards();
        if stored.is_empty() {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(host) = me.upgrade() else { return };
            let _guard = host.forwarding.lock().await;
            let mut stored = host.stored_forwards();
            let mut moved = Vec::new();
            for (id, f) in stored.iter_mut() {
                match host.forwards.listen(id, f.target, Some(f.port)).await {
                    Ok(port) if port != f.port => {
                        f.port = port;
                        moved.push(f.clone());
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("listening for the forward {id} again: {e}"),
                }
            }
            if moved.is_empty() {
                return;
            }
            if let Err(e) = host.store.put_setting(SETTING, &stored) {
                tracing::warn!("keeping the forwards' new ports: {e:#}");
            }
            for f in moved {
                if let Err(e) = host.follow_forward(&f).await {
                    tracing::warn!("pointing an endpoint at the forward {} again: {e:?}", f.forward);
                }
            }
        });
    }

    /// The endpoint `f` names gets its address.
    async fn follow_forward(&self, f: &ForwardInfo) -> Res<()> {
        let Some(endpoint) = &f.endpoint else { return Ok(()) };
        let spec = self.endpoints.lock().unwrap().iter().find(|l| &l.stored.spec.id == endpoint).map(|l| l.stored.spec.clone());
        let Some(mut spec) = spec else { return Ok(()) };
        if spec.base_url == f.url() {
            return Ok(());
        }
        spec.base_url = f.url();
        self.endpoint_set(spec, KeyChange::Keep).await.map(|_| ())
    }

    /// `forward.listen`.
    pub(crate) async fn forward_listen(&self, id: &str, target: TunnelTarget, endpoint: Option<String>) -> Res<Reply> {
        tunnel::check_forward(id).map_err(Fail::Invalid)?;
        if matches!(target, TunnelTarget::Port(_)) {
            return Err(Fail::Invalid("only roll itself opens a sandbox's port".into()));
        }
        if let Some(e) = &endpoint {
            tunnel::check_forward(e).map_err(|_| Fail::Invalid("the endpoint's id is 1 to 64 of a-z, 0-9, - and _".into()))?;
        }
        let _guard = self.forwarding.lock().await;
        let mut stored = self.stored_forwards();
        let earlier = stored.get(id).filter(|f| f.target == target).cloned();
        let port = self.forwards.listen(id, target, earlier.as_ref().map(|f| f.port)).await.map_err(|e| Fail::Internal(anyhow::anyhow!("listening on 127.0.0.1: {e}")))?;
        // Asked again without an endpoint (a bot's turn), the one it follows stays.
        let info = ForwardInfo { forward: id.to_string(), target, port, endpoint: endpoint.or_else(|| earlier.and_then(|f| f.endpoint)) };
        stored.insert(id.to_string(), info.clone());
        self.store.put_setting(SETTING, &stored)?;
        Ok(Reply::Forward(info))
    }

    /// `forward.close`: no longer listening (one that isn't is fine).
    pub(crate) async fn forward_close(&self, id: &str) -> Res<Reply> {
        let _guard = self.forwarding.lock().await;
        self.forwards.close(id);
        let mut stored = self.stored_forwards();
        if stored.remove(id).is_some() {
            self.store.put_setting(SETTING, &stored)?;
        }
        Ok(Reply::Ok)
    }

    /// Where a stream to `target` goes on this machine: the pool's front, starting the proxy if
    /// it isn't running; the hosted gateway's loopback listener while it serves; on a sandbox, a
    /// port something other than roll listens on.
    pub(crate) async fn tunnel_port(&self, target: TunnelTarget) -> Result<u16, String> {
        match target {
            TunnelTarget::Pool => self.pool_front().await.map_err(|e| match e {
                Fail::Internal(e) => format!("{e:#}"),
                Fail::Invalid(m) | Fail::NotFound(m) | Fail::Conflict(m) | Fail::Provider(m) => m,
            }),
            TunnelTarget::Gateway => self.gateway_port(),
            TunnelTarget::Port(port) => {
                let proxy = self.pool_host().ok().map(|h| h.port);
                match tokio::task::spawn_blocking(move || crate::ports::check(port, proxy)).await {
                    Ok(checked) => checked.map(|()| port),
                    Err(e) => Err(format!("looking at port {port}: {e}")),
                }
            }
            TunnelTarget::Runs if !crate::ports::sandbox() => Err("roll runs commands on its sandboxes only".into()),
            TunnelTarget::Runs => self.runs.port().await.map_err(|e| format!("listening for commands: {e}")),
        }
    }
}

//! `GET …/environments/{env}/tunnel` (a WebSocket): the bytes of one TCP connection to a web
//! service's port, so `roll apps proxy` reaches a private service from a person's own machine
//! (Fly's `fly proxy`). It wakes an instance and holds it awake (a lease, as a request does) for
//! as long as the tunnel is open; binary messages are the connection's bytes both ways, an
//! empty one the end of a direction (TCP's half-close: a request sent, its answer still to
//! come), and the tunnel closes once both have ended. Only the service's own port.

use crate::live::Lease;
use crate::{Apps, Code, Error, Result};
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Tunnels one environment may have open at once.
pub const MAX_TUNNELS: usize = 20;

/// A tunnel's place in its environment's count, given back when it ends.
pub struct TunnelSlot(Arc<AtomicUsize>);

impl Drop for TunnelSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A web instance a helper on this host can reach from inside its network (roll previews'
/// screenshots: a browser container joined to it, loading `http://127.0.0.1:<port>/`). Held
/// awake while this is kept.
pub struct Reachable {
    /// Join this container's network (`--network container:<it>`).
    pub container: String,
    /// The app's port inside it.
    pub port: u16,
    _lease: Lease,
}

impl Apps {
    /// An instance of the environment's web service, woken, and how to reach it from inside its
    /// network. None where the runtime has no container to join (Fargate).
    pub async fn reachable(self: &Arc<Self>, service: &str, env: &str) -> Result<Option<Reachable>> {
        let lease = self.tunnel_target(service, env).await?;
        let Some(container) = self.deps.runtime.network_container(&lease.inst.name).await else { return Ok(None) };
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, _) = self.service_env(&sid, &e).await?;
        let port = self.live(service, env).template().and_then(|t| t.run.port).or(svc.run.port).unwrap_or(8080);
        Ok(Some(Reachable { container, port, _lease: lease }))
    }

    /// [`Apps::reachable`] for view `name` of the environment ([`crate::views`]): its own
    /// instance, shut in as it always runs, once it's ready. roll previews' flows runs reach
    /// it this way, never the environment's live one.
    pub async fn reachable_view(self: &Arc<Self>, service: &str, env: &str, name: &str) -> Result<Option<Reachable>> {
        let (sid, e, n) = (service.to_string(), env.to_string(), name.to_string());
        let row = self.db(move |s| s.view(&sid, &e, &n)).await?.ok_or_else(|| Error::NotFound(format!("{env} has no view {name}")))?;
        let d = self.deployment(service, env, &row.deployment).await?;
        if d.status != crate::model::DeployStatus::Ready {
            return Err(Error::Conflict(format!("view {name} isn't ready (its deployment is {})", d.status.as_str())));
        }
        let tpl = self.deployment_template(service, env, &row.deployment).await?;
        let port = tpl.run.port.unwrap_or(8080);
        let live = self.load_live(service, env).await?;
        let lease = live.acquire_deployment(tpl).await.map_err(|e| Error::wake(&e, format!("view {name} didn't wake: {e}")))?;
        let Some(container) = self.deps.runtime.network_container(&lease.inst.name).await else { return Ok(None) };
        Ok(Some(Reachable { container, port, _lease: lease }))
    }

    pub fn tunnel_slot(&self, service: &str, env: &str) -> Result<TunnelSlot> {
        let count = self.tunnels.lock().entry(crate::env_key(service, env)).or_default().clone();
        let slot = TunnelSlot(count.clone());
        if count.fetch_add(1, Ordering::SeqCst) + 1 > MAX_TUNNELS {
            return Err(Error::Refused(Code::LimitReached, format!("{MAX_TUNNELS} tunnels are open to {env}: close one first")));
        }
        Ok(slot)
    }

    /// An instance of the environment's web service, woken if need be, held while the lease is.
    pub async fn tunnel_target(self: &Arc<Self>, service: &str, env: &str) -> Result<Lease> {
        let live = self.load_live(service, env).await?;
        let Some(tpl) = live.template() else { return Err(Error::Refused(Code::NotDeployed, format!("{env} has no deployment yet"))) };
        if tpl.run.kind != crate::model::RunType::Web || tpl.site.is_some() {
            return Err(Error::Conflict("only a web service that runs an instance has a port to reach".into()));
        }
        live.may_wake().map_err(|e| Error::wake(&e, format!("the service can't wake: {e}")))?;
        live.acquire_tpl(tpl).await.map_err(|e| Error::wake(&e, format!("the service didn't wake: {e}")))
    }

    /// Copy between the WebSocket and the instance's port (or, with `port`, another port of the
    /// app: a debugger's, Fly's `fly proxy`) until either side closes.
    /// `over`: when the service goes to another owner, or whoever opened it may not any more.
    pub async fn bridge_tunnel(self: Arc<Self>, socket: WebSocket, lease: Lease, slot: TunnelSlot, port: Option<u16>, over: crate::open::End) {
        let _slot = slot;
        let (mut tx, mut rx) = socket.split();
        let conn: std::result::Result<Box<dyn crate::runtime::ShellStream>, String> = match port {
            Some(p) => self.deps.runtime.dial(&lease.inst.name, p).await.map_err(|e| format!("port {p} didn't answer: {e:#}")),
            None => match tokio::net::TcpStream::connect(lease.addr).await {
                Ok(t) => {
                    let _ = t.set_nodelay(true);
                    Ok(Box::new(t))
                }
                Err(e) => Err(format!("the service's port didn't answer: {e}")),
            },
        };
        let conn = match conn {
            Ok(c) => c,
            Err(why) => {
                let _ = tx.send(Message::Close(Some(axum::extract::ws::CloseFrame { code: 1011, reason: why.into() }))).await;
                return;
            }
        };
        let (mut rd, mut wr) = tokio::io::split(conn);
        let mut buf = vec![0u8; 64 << 10];
        let (mut from_client, mut from_app) = (true, true);
        let copy = async {
            while from_client || from_app {
                tokio::select! {
                    // Watched after its half-close too: a client that goes away ends the tunnel.
                    m = rx.next() => match m {
                        // The client is done sending: the app sees its end, and may still answer.
                        Some(Ok(Message::Binary(b))) if b.is_empty() => {
                            if from_client {
                                let _ = wr.shutdown().await;
                                from_client = false;
                            }
                        }
                        Some(Ok(Message::Binary(_))) if !from_client => {}
                        Some(Ok(Message::Binary(b))) => {
                            if wr.write_all(&b).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    },
                    n = rd.read(&mut buf), if from_app => match n {
                        Ok(0) | Err(_) => {
                            if tx.send(Message::Binary(bytes::Bytes::new())).await.is_err() {
                                break;
                            }
                            from_app = false;
                        }
                        Ok(n) => {
                            if tx.send(Message::Binary(bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                                break;
                            }
                        }
                    },
                }
            }
        };
        // Beside it, not in it: whoever has stopped reading holds the copying up, not its end.
        tokio::select! {
            _ = copy => {}
            _ = over.at.cancelled() => {}
        }
        let _ = wr.shutdown().await;
        match over.why() {
            Some(why) => crate::open::say(&mut tx, None, why).await,
            None => over.last(tx.send(Message::Close(None))).await,
        }
        drop(lease);
    }
}

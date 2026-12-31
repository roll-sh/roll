//! Links that met a message they don't take. Each try would be one more delivery of it at the source, which drops or dead-letters
//! a message after some of them. So such a link stays stopped, on every node and when they start again, until somebody puts its
//! definition again, changes it or restarts it. That is written down as a [`Stop`], beside the definition.

use crate::endpoint::{HeldMessage, Session};
use crate::federation::{LinkKey, LinkKind};
use crate::shovel::backoff;
use crate::status::LinkStatus;
use mq_core::Broker;
use mq_core::broker::Event;
use mq_core::meta::{self, kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tracing::{info, warn};

/// Why a link stopped, and which definition that was. (No address: it may have a password.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    /// The version of the definition's row, and a sum of what the link made of it (a set of upstreams may change that).
    version: i64,
    def: String,
    pub reason: String,
    queue: String,
    /// The message's size and the most a link takes, if it's that.
    bytes: Option<u64>,
    limit: Option<u64>,
    pub at_ms: u64,
    node: String,
}

/// Which link.
#[derive(Clone, Debug, PartialEq)]
pub enum Of {
    Shovel { vhost: String, name: String },
    Federation(LinkKey),
}

impl Of {
    fn definition(&self) -> [&str; 3] {
        match self {
            Of::Shovel { vhost, name } => ["shovel", vhost, name],
            Of::Federation(k) => ["federation-upstream", &k.vhost, &k.upstream],
        }
    }

    /// (The vhost is first: a vhost's changes are applied in their order.)
    fn key(&self) -> String {
        let [component, vhost, name] = self.definition();
        match self {
            Of::Shovel { .. } => meta::key(&[vhost, component, name]),
            Of::Federation(k) => meta::key(&[vhost, component, name, if k.kind == LinkKind::Exchange { "x" } else { "q" }, &k.local]),
        }
    }
}

/// The definition's key for a stop's key.
fn definition_of(key: &str) -> Option<String> {
    let parts = meta::split_key(key);
    Some(meta::key(&[parts.get(1)?, parts.first()?, parts.get(2)?]))
}

fn sum(def: &Value) -> String {
    let fnv = def.to_string().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{fnv:016x}")
}

/// What a link's worker knows about its stop.
pub struct Stops {
    broker: Arc<Broker>,
    of: Of,
    def: String,
    version: AtomicI64,
    stop: watch::Sender<Option<Stop>>,
    look: Notify,
    pub status: Arc<LinkStatus>,
}

impl Stops {
    /// `last`: the stop of the run before, which may not be written down yet.
    pub fn new(broker: &Arc<Broker>, of: Of, def: &Value, last: Option<Stop>) -> Arc<Stops> {
        let status = Arc::new(LinkStatus::default());
        if let Some(s) = &last {
            status.stopped(s.reason.clone(), s.at_ms);
        }
        Arc::new(Stops { broker: broker.clone(), of, def: sum(def), version: AtomicI64::new(0), stop: watch::Sender::new(last), look: Notify::new(), status })
    }

    /// The stop that holds, if one does.
    pub fn now(&self) -> Option<Stop> {
        self.stop.borrow().clone()
    }

    /// The stop's key.
    pub fn key(&self) -> String {
        self.of.key()
    }

    /// Resolves when it's to stop.
    pub async fn wait(&self) -> Stop {
        let mut all = self.stop.subscribe();
        let stop = all.wait_for(|s| s.is_some()).await.expect("it's here").clone();
        stop.expect("some")
    }

    /// An error if it's stopped: whoever is about to consume asks.
    pub fn goes_on(&self) -> anyhow::Result<()> {
        self.now().map_or(Ok(()), |s| Err(HeldMessage::again(s.reason).into()))
    }

    /// Something was written down for this link, or it may have been: its stop, or its definition once more.
    pub fn looks(&self) {
        self.look.notify_one();
    }

    /// Run the link unless it's stopped, and see to it that its stop is written down.
    pub async fn attend(self: Arc<Self>, run: impl Future<Output = ()>) {
        if self.begins().await {
            tokio::select! {
                () = run => {}
                () = self.hears() => {}
            }
        }
        let mut failures = 0;
        while let Some(stop) = self.now() {
            match self.writes(&stop).await {
                Ok(()) => return,
                Err(e) => {
                    failures += 1;
                    warn!(link = ?self.of, error = %format!("{e:#}"), "a link's stop couldn't be written down yet: it stays stopped here");
                    tokio::time::sleep(backoff(Duration::from_secs(1), failures)).await;
                }
            }
        }
    }

    /// Whether the link may run. Nothing connects before that is known.
    async fn begins(&self) -> bool {
        let mut failures = 0;
        loop {
            match self.reads().await {
                Ok(Some(may)) => return may,
                // This node will hear of another definition.
                Ok(None) => tokio::time::sleep(Duration::from_secs(1)).await,
                Err(e) => {
                    failures += 1;
                    warn!(link = ?self.of, error = %format!("{e:#}"), "whether a link is stopped couldn't be read yet: it waits");
                    tokio::time::sleep(backoff(Duration::from_secs(1), failures)).await;
                }
            }
        }
    }

    /// The version of the definition's row, if it says what is run here.
    async fn reads_version(&self) -> anyhow::Result<Option<i64>> {
        let [component, vhost, name] = self.of.definition();
        let row = self.broker.meta.get_versioned(kind::PARAMETER, &meta::key(&[component, vhost, name])).await?;
        let is_run = |put: &Value| match self.of {
            Of::Shovel { .. } => sum(put) == self.def,
            // (A set may have changed what the link makes of it: it's what this node knows.)
            Of::Federation(_) => self.broker.parameter(component, vhost, name).as_ref() == Some(put),
        };
        Ok(row.filter(|(put, _)| is_run(put)).map(|(_, version)| version))
    }

    async fn reads(&self) -> anyhow::Result<Option<bool>> {
        let meta = &self.broker.meta;
        let Some(version) = self.reads_version().await? else { return Ok(None) };
        self.version.store(version, Ordering::Relaxed);
        if self.now().is_some_and(|s| self.is_ours(&s)) {
            return Ok(Some(false));
        }
        self.stop.send_replace(None);
        if let Some((stop, at)) = meta.get_versioned(kind::HELD_LINK, &self.of.key()).await? {
            match serde_json::from_value::<Stop>(stop) {
                Ok(s) if self.is_ours(&s) => {
                    self.status.stopped(s.reason.clone(), s.at_ms);
                    self.stop.send_replace(Some(s));
                    return Ok(Some(false));
                }
                Ok(s) if s.version > version => return Ok(None),
                _ => _ = meta.delete_at(kind::HELD_LINK, &self.of.key(), at).await?,
            }
        }
        Ok(Some(true))
    }

    fn is_ours(&self, s: &Stop) -> bool {
        s.version == self.version.load(Ordering::Relaxed) && s.def == self.def
    }

    /// Follow what others write down. Never ends.
    async fn hears(&self) {
        loop {
            self.look.notified().await;
            let read = async {
                // (Put again as it was while the link runs: a stop from now on is one of that.)
                if let Some(version) = self.reads_version().await?
                    && self.now().is_none()
                {
                    self.version.store(version, Ordering::Relaxed);
                }
                self.broker.meta.get(kind::HELD_LINK, &self.of.key()).await
            };
            match read.await {
                Ok(row) => {
                    if let Some(s) = row.and_then(|r| serde_json::from_value::<Stop>(r).ok()).filter(|s| self.is_ours(s)) {
                        self.stop.send_if_modified(|now| now.is_none() && now.replace(s).is_none());
                    }
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    self.looks();
                }
            }
        }
    }

    /// Write `stop` down, unless there's one of this definition or of a later one.
    async fn writes(&self, stop: &Stop) -> anyhow::Result<()> {
        let (meta, key, value) = (&self.broker.meta, self.of.key(), serde_json::to_value(stop)?);
        loop {
            let there = meta.get_versioned(kind::HELD_LINK, &key).await?;
            if let Some(s) = there.as_ref().and_then(|(v, _)| serde_json::from_value::<Stop>(v.clone()).ok())
                && (s.version > stop.version || s.version == stop.version && s.def == stop.def)
            {
                return Ok(());
            }
            if meta.cas(kind::HELD_LINK, &key, there.map(|(_, at)| at), &value).await?.is_some() {
                return Ok(());
            }
        }
    }

    /// A run came to its end: if that's for good it's written down, and then the source's connection is closed.
    pub async fn ends(&self, src: &mut Session, r: anyhow::Result<()>) -> anyhow::Result<()> {
        if let Err(e) = &r
            && let Some(held) = e.downcast_ref::<HeldMessage>()
        {
            if self.now().is_none() {
                let stop = Stop {
                    version: self.version.load(Ordering::Relaxed),
                    def: self.def.clone(),
                    reason: held.reason.clone(),
                    queue: held.queue.clone(),
                    bytes: held.bytes.map(|(n, _)| n),
                    limit: held.bytes.map(|(_, most)| most),
                    at_ms: mq_core::now_ms(),
                    node: self.broker.config.node_name.clone(),
                };
                self.stop.send_replace(Some(stop.clone()));
                // (Tried again in `attend`. The source doesn't wait for that.)
                let _ = tokio::time::timeout(Duration::from_secs(5), self.writes(&stop)).await;
            }
            src.finish().await;
        }
        r
    }
}

/// Start a stopped shovel again, on every node: its definition is put again as it is. If somebody changes it meanwhile, that does it.
pub async fn starts_again(broker: Arc<Broker>, vhost: String, name: String) {
    let key = meta::key(&["shovel", &vhost, &name]);
    let mut failures = 0;
    loop {
        let r = async {
            let Some((def, version)) = broker.meta.get_versioned(kind::PARAMETER, &key).await? else { return anyhow::Ok(()) };
            if broker.meta.cas(kind::PARAMETER, &key, Some(version), &def).await?.is_some() {
                broker.emit(Event::ParameterChanged { component: "shovel".into(), vhost: vhost.clone(), name: name.clone() });
            }
            Ok(())
        };
        match r.await {
            Ok(()) => return info!(%vhost, shovel = %name, "a stopped shovel starts again"),
            Err(e) if failures < 5 => {
                failures += 1;
                warn!(%vhost, shovel = %name, error = %format!("{e:#}"), "a stopped shovel couldn't be started again yet");
                tokio::time::sleep(backoff(Duration::from_secs(1), failures)).await;
            }
            Err(_) => return,
        }
    }
}

/// Forget the stop of a link that isn't wanted any more. `unwanted`: whether that's so although its definition is there.
pub async fn forgets(broker: Arc<Broker>, key: String, unwanted: impl Fn(&Broker) -> bool) {
    let r = async {
        let Some((_, at)) = broker.meta.get_versioned(kind::HELD_LINK, &key).await? else { return anyhow::Ok(()) };
        let defined = match definition_of(&key) {
            Some(d) => broker.meta.get(kind::PARAMETER, &d).await?.is_some(),
            None => false,
        };
        if !defined || unwanted(&broker) {
            broker.meta.delete_at(kind::HELD_LINK, &key, at).await?;
        }
        Ok(())
    };
    // (Left behind it does nothing: a definition put anew has another version. The next start tries again.)
    if let Err(e) = r.await {
        warn!(error = %format!("{e:#}"), "the stop of a link that is gone couldn't be deleted");
    }
}

/// Forget the stops whose definitions went while no node ran.
pub async fn forgets_all(broker: Arc<Broker>) {
    for (key, _) in broker.meta.list(kind::HELD_LINK).await.unwrap_or_default() {
        forgets(broker.clone(), key, |_| false).await;
    }
}

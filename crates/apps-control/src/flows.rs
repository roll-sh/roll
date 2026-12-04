//! Traffic between services (Railway's network flows; docs/apps/README.md, "Traffic between
//! services"): connections, bytes each way and resets between a project's services on its
//! private network, which goes container to container and never through rolld.
//!
//! Each web instance's network counts what its peers send its ports, by their address
//! ([`crate::runtime::flows`]). Every [`EVERY_S`] seconds the owner of each service reads its
//! instances' counters, takes what grew since the last read, names each address's service from
//! the runtime's own address map of the network, and adds it to the minute ([`FlowMeter`]); the
//! meters' flush writes finished minutes (`traffic_metrics`, rolled up into hours as the other
//! metrics are). An address that isn't one of the same project's services (the host, a relay, an
//! instance gone since) counts for nothing.

use crate::runtime::flows::PeerFlow;
use crate::{Apps, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;

/// How often the counters are read.
pub const EVERY_S: u64 = 15;
/// What `GET …/traffic` looks back over without `since`: the last hour.
const DEFAULT_WINDOW_MS: i64 = 3_600_000;

/// One minute of what one peer service sent a service's instances in an environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrafficRow {
    pub minute: i64,
    pub peer: String,
    pub conns: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub resets: u64,
}

/// An environment's traffic from its peers: each instance's counters as last read (to take
/// differences), and the minutes not written yet.
#[derive(Default)]
pub struct FlowMeter {
    seen: HashMap<(String, IpAddr), PeerFlow>,
    minutes: BTreeMap<(i64, String), TrafficRow>,
}

impl FlowMeter {
    /// `instance`'s counters now. `fresh`: it was made by this process, so its counters started
    /// at zero; otherwise (adopted after a restart) the first read is only where to count from.
    /// What grew goes to `minute`, under the service `peer_of` names for its address (none: not
    /// counted). A counter lower than last time (its helper started again) counts from zero.
    pub fn observe(&mut self, instance: &str, fresh: bool, flows: &[PeerFlow], minute: i64, peer_of: impl Fn(IpAddr) -> Option<String>) {
        for f in flows {
            let key = (instance.to_string(), f.peer);
            let before = match self.seen.insert(key, f.clone()) {
                Some(b) => b,
                None if fresh => PeerFlow::new(f.peer),
                None => continue,
            };
            let grew = |now: u64, then: u64| if now >= then { now - then } else { now };
            let d = [grew(f.conns, before.conns), grew(f.bytes_in, before.bytes_in), grew(f.bytes_out, before.bytes_out), grew(f.resets, before.resets)];
            if d == [0; 4] {
                continue;
            }
            let Some(peer) = peer_of(f.peer) else { continue };
            let row = self.minutes.entry((minute, peer.clone())).or_insert_with(|| TrafficRow { minute, peer, ..Default::default() });
            row.conns += d[0];
            row.bytes_in += d[1];
            row.bytes_out += d[2];
            row.resets += d[3];
        }
    }

    /// Instances that are gone: their last counters forgotten.
    pub fn keep(&mut self, instances: &HashSet<String>) {
        self.seen.retain(|(i, _), _| instances.contains(i));
    }

    /// The minutes before `now_ms`'s (all of them with `all`), taken out to be written.
    pub fn take(&mut self, now_ms: i64, all: bool) -> Vec<TrafficRow> {
        let current = now_ms / 60_000;
        let keep = self.minutes.split_off(&(if all { i64::MAX } else { current }, String::new()));
        std::mem::replace(&mut self.minutes, keep).into_values().collect()
    }
}

impl Apps {
    /// Every environment this node runs: its instances' counters read and added to its minute.
    /// Each service's peers must be its own project's: an address the map gives another
    /// project's service (which the private network can't carry) is never counted, and said.
    pub async fn sample_flows(self: &Arc<Self>) {
        if !self.deps.runtime.counts_flows() {
            return;
        }
        let lives: Vec<_> = self.lives().into_iter().filter(|l| self.owns(&l.service)).collect();
        if lives.is_empty() {
            return;
        }
        let Ok(services) = self.db(|s| s.services(None)).await else { return };
        let project_of: HashMap<String, String> = services.into_iter().map(|s| (s.id, s.project)).collect();
        let mut maps: HashMap<String, HashMap<IpAddr, (String, String)>> = HashMap::new();
        let minute = code_sql::now_ms() / 60_000;
        for l in lives {
            let (Some(tpl), Some(project)) = (l.template(), project_of.get(&l.service)) else { continue };
            let Some(network) = tpl.spec.network.clone() else { continue };
            if !maps.contains_key(&network) {
                let m = self.deps.runtime.addresses(&network).await;
                maps.insert(network.clone(), m);
            }
            let map = &maps[&network];
            let peer_of = |ip: IpAddr| -> Option<String> {
                let (svc, env) = map.get(&ip)?;
                if project_of.get(svc) != Some(project) || *env != l.env {
                    tracing::warn!(service = %l.service, env = %l.env, peer = %svc, peer_env = %env, "apps: traffic from outside the project's network isn't counted");
                    return None;
                }
                Some(svc.clone())
            };
            let insts = l.instances();
            let mut read = Vec::with_capacity(insts.len());
            for i in &insts {
                if let Some(f) = self.deps.runtime.flows(&i.name).await {
                    read.push((i.name.clone(), l.made_here(&i.name), f));
                }
            }
            let mut m = l.flows.lock();
            for (name, fresh, f) in &read {
                m.observe(name, *fresh, f, minute, peer_of);
            }
            m.keep(&insts.iter().map(|i| i.name.clone()).collect());
        }
    }

    /// `GET /v1/apps/projects/{project}/traffic?since=` (unix ms; default an hour ago): the
    /// calls between the project's services since then, an edge for each caller, callee and
    /// environment. `counted` false: this runtime doesn't count them (Fargate), so none are shown.
    pub async fn project_traffic(self: &Arc<Self>, project: &str, since: Option<i64>) -> Result<Value> {
        self.project_name(project)?;
        let now = code_sql::now_ms();
        let oldest = now - crate::store::HOURS_KEPT * 3_600_000;
        let since = since.unwrap_or(now - DEFAULT_WINDOW_MS).clamp(oldest, now);
        let counted = self.deps.runtime.counts_flows();
        let mut edges = Vec::new();
        if counted {
            let p = project.to_string();
            let ids: HashSet<String> = self.db(move |s| s.services(Some(&p))).await?.into_iter().map(|s| s.id).collect();
            for to in &ids {
                let sid = to.clone();
                for (env, from, [conns, bytes_in, bytes_out, resets]) in self.db(move |s| s.traffic_to(&sid, since / 60_000)).await? {
                    // Only the project's own services, at both ends.
                    if !ids.contains(&from) {
                        continue;
                    }
                    edges.push(json!({ "from": from, "to": to, "environment": env, "conns": conns, "bytes_in": bytes_in, "bytes_out": bytes_out, "resets": resets }));
                }
            }
        }
        Ok(json!({ "counted": counted, "since": since, "until": now, "edges": edges }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_turn_into_each_minutes_growth_by_peer() {
        let (a, b, host): (IpAddr, IpAddr, IpAddr) = ("10.0.0.2".parse().unwrap(), "10.0.0.3".parse().unwrap(), "10.0.0.1".parse().unwrap());
        let peer_of = |ip: IpAddr| (ip == a).then(|| "svc_web".to_string()).or((ip == b).then(|| "svc_worker".to_string()));
        let flow = |peer, conns, bytes_in, bytes_out, resets| PeerFlow { peer, conns, bytes_in, bytes_out, resets };
        let mut m = FlowMeter::default();
        // Made here: from zero. The host's address is no service.
        m.observe("i1", true, &[flow(a, 2, 100, 400, 0), flow(host, 9, 9, 9, 9)], 10, peer_of);
        m.observe("i1", true, &[flow(a, 3, 150, 500, 1), flow(b, 1, 10, 20, 0)], 11, peer_of);
        // Adopted: its first read is the baseline. Then its helper restarts (lower counters).
        m.observe("i2", false, &[flow(a, 50, 5000, 5000, 5)], 11, peer_of);
        m.observe("i2", false, &[flow(a, 51, 5100, 5300, 5)], 11, peer_of);
        m.observe("i2", false, &[flow(a, 1, 10, 30, 0)], 11, peer_of);
        let rows = m.take(11 * 60_000 + 5, false);
        assert_eq!(rows, vec![TrafficRow { minute: 10, peer: "svc_web".into(), conns: 2, bytes_in: 100, bytes_out: 400, resets: 0 }], "only finished minutes");
        let rows = m.take(11 * 60_000 + 5, true);
        let web = TrafficRow { minute: 11, peer: "svc_web".into(), conns: 1 + 1 + 1, bytes_in: 50 + 100 + 10, bytes_out: 100 + 300 + 30, resets: 1 };
        assert_eq!(rows, vec![web, TrafficRow { minute: 11, peer: "svc_worker".into(), conns: 1, bytes_in: 10, bytes_out: 20, resets: 0 }]);
        m.keep(&HashSet::from(["i2".to_string()]));
        assert!(m.seen.keys().all(|(i, _)| i == "i2"));
    }
}

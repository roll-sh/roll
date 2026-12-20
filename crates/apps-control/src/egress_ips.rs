//! The addresses services' outbound connections leave from (docs/apps/README.md, "Outbound
//! IPs"), for a partner's or a database's allowlist (Railway's and Render's static outbound IPs).
//!
//! The operator names them (`ROLL_APPS_EGRESS_IPS`: a node's own addresses; on the fleet, its
//! NAT gateways' Elastic IPs, read from the stack at deploy time). Unset, the answer lists none
//! and says so: roll never guesses by asking an outside "what's my IP" service, a call nobody
//! asked for and, behind NAT, wrong for some routes. A closed environment (`egress: roll`)
//! leaves through its egress proxy, which dials from the node: the same addresses.
//!
//! A change is `apps.egress_ips.changed`: at start, when the setting differs from the last one
//! stored, one event per project with services, to its notification targets (not by default).

use crate::{Apps, Result};
use serde::Serialize;
use std::net::IpAddr;
use std::sync::Arc;

/// What the answer says when the node names none.
pub const NOT_CONFIGURED: &str = "this node's outbound address isn't configured (ROLL_APPS_EGRESS_IPS)";

/// The state key holding the setting the last start saw.
const STATE: &str = "egress_ips";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EgressIp {
    pub address: String,
    pub region: String,
    /// `ipv4` or `ipv6`.
    pub family: &'static str,
}

/// `GET /v1/apps/egress-ips`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EgressIps {
    pub ips: Vec<EgressIp>,
    /// They stay until an `apps.egress_ips.changed` says otherwise: the operator named them.
    pub stable: bool,
    /// Where they come from: `node` (the node's own, as its operator names them); `nat` on the
    /// fleet later.
    pub source: &'static str,
    pub note: Option<&'static str>,
}

/// `ROLL_APPS_EGRESS_IPS`: addresses, comma separated, each once.
pub fn parse(s: &str) -> std::result::Result<Vec<IpAddr>, String> {
    let mut out: Vec<IpAddr> = Vec::new();
    for a in s.split(',').map(str::trim).filter(|a| !a.is_empty()) {
        let ip: IpAddr = a.parse().map_err(|_| format!("{a:?} isn't an IP address"))?;
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    Ok(out)
}

impl Apps {
    pub fn egress_ips(&self) -> EgressIps {
        let region = self.cfg.regions.here.clone();
        let ips = self.cfg.egress_ips.iter().map(|ip| EgressIp { address: ip.to_string(), region: region.clone(), family: if ip.is_ipv4() { "ipv4" } else { "ipv6" } }).collect::<Vec<_>>();
        EgressIps { stable: !ips.is_empty(), note: ips.is_empty().then_some(NOT_CONFIGURED), ips, source: "node" }
    }

    /// Announce a changed setting to every project with services, once across the nodes (the
    /// compare and the events are one write).
    pub(crate) async fn announce_egress_ips(self: &Arc<Self>) -> Result<()> {
        let now: Vec<String> = self.cfg.egress_ips.iter().map(IpAddr::to_string).collect();
        let n = self.db(move |s| s.egress_ips_changed(STATE, &now)).await?;
        if n > 0 {
            tracing::info!(projects = n, "apps: the outbound IPs changed since the last start; their projects are told (apps.egress_ips.changed)");
        }
        Ok(())
    }
}

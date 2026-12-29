//! Where services run (docs/apps/README.md, "Region"): one region per roll deployment today (a
//! node alone is one place, and the fleet runs one region). `run.region` on a service or an
//! environment names it, and only a region in `GET /v1/apps/regions`' `available` is taken
//! (400 `region_unavailable`), so a `roll.toml` written for another deployment fails loudly
//! instead of running somewhere it didn't ask for. Each environment says where it runs and where
//! the databases it links are, so the answer's shape stays when there's a second region.

use crate::model::{LinkKind, Run};
use crate::{Code, Error, Result};
use serde::Serialize;

/// The deployment's regions (`ROLL_APPS_REGION`, `ROLL_APPS_REGION_ANY`).
#[derive(Clone, Debug)]
pub struct Regions {
    /// This deployment's region: the default and the only one available.
    pub here: String,
    /// Development only: any well-formed id is taken, as a label (nothing moves).
    pub any: bool,
    /// Whether a service can have a volume here (not yet on the fleet, whose tasks have no disk
    /// that outlives them).
    pub disks: bool,
}

impl Default for Regions {
    fn default() -> Self {
        Regions { here: LOCAL.into(), any: false, disks: true }
    }
}

/// A node that names no region (no `ROLL_APPS_REGION`, no edge): "This server". Other products'
/// `local` (a Postgres project's) is the same place.
pub const LOCAL: &str = "local";

/// One row of `GET /v1/apps/regions`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Region {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub available: bool,
    /// A service may have a volume there.
    pub disks: bool,
}

/// Where a linked database is, as its product reports it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DataRegion {
    pub kind: LinkKind,
    pub r#ref: String,
    pub region: String,
}

/// A region's id: 1–32 of `[a-z0-9-]`, as AWS's and roll's are.
pub fn well_formed(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Regions {
    pub fn list(&self) -> Vec<Region> {
        let name = if self.here == LOCAL { "This server".to_string() } else { self.here.clone() };
        vec![Region { id: self.here.clone(), name, default: true, available: true, disks: self.disks }]
    }

    /// Whether `run` may run here: its region, when it names one, is available.
    pub fn check(&self, run: &Run) -> Result<()> {
        match run.region.as_deref() {
            Some(r) if r != self.here && !self.any => Err(Error::Refused(Code::RegionUnavailable, format!("region {r} isn't available: only {} runs services here (GET /v1/apps/regions)", self.here))),
            _ if run.volume.is_some() && !self.disks => Err(Error::BadRequest("roll doesn't have disks for apps here yet, and this app needs one. Keep its data in a roll database or bucket instead".into())),
            _ => Ok(()),
        }
    }

    /// Where an environment runs and why: its own `run.region`, its service's, or the default.
    pub fn of(&self, env_run: &serde_json::Map<String, serde_json::Value>, service: &Run) -> (String, &'static str) {
        match (env_run.get("region").and_then(serde_json::Value::as_str), service.region.as_deref()) {
            (Some(r), _) => (r.to_string(), "environment"),
            (None, Some(r)) => (r.to_string(), "service"),
            (None, None) => (self.here.clone(), "default"),
        }
    }

    /// A product's own region as this deployment names it (its `local` is here).
    pub fn named(&self, region: String) -> String {
        if region == LOCAL { self.here.clone() } else { region }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_deployments_region_runs_unless_any_is_allowed() {
        let here = Regions { here: "eu-central-1".into(), any: false, disks: true };
        let run = |r: Option<&str>| Run { region: r.map(str::to_string), ..Run::default() };
        assert!(here.check(&run(None)).is_ok() && here.check(&run(Some("eu-central-1"))).is_ok());
        assert!(matches!(here.check(&run(Some("us-east-1"))), Err(Error::Refused(Code::RegionUnavailable, _))));
        assert!(Regions { any: true, ..here.clone() }.check(&run(Some("us-east-1"))).is_ok());
        let disk = Run { volume: Some(crate::model::Volume { mount: "/data".into(), size_gb: 1, shared: false, backups: None }), ..Run::default() };
        assert!(here.check(&disk).is_ok() && matches!(Regions { disks: false, ..here.clone() }.check(&disk), Err(Error::BadRequest(m)) if m.contains("needs one")));
        assert_eq!(Regions::default().list()[0].name, "This server");
        assert_eq!(here.named("local".into()), "eu-central-1");
    }
}

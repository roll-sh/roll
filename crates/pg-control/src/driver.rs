//! What runs computes: PostgreSQL in Docker, or roll's own engine ([`crate::engine`]).

use crate::compute::{DockerDriver, PoolerClient, Ports, container_name};
use crate::control::ControlError;
use crate::engine::EngineDriver;
use std::collections::HashMap;

pub enum Driver {
    Docker(DockerDriver),
    Engine(EngineDriver),
}

impl Driver {
    pub fn engine(&self) -> Option<&EngineDriver> {
        match self {
            Driver::Docker(_) => None,
            Driver::Engine(e) => Some(e),
        }
    }

    /// PostgreSQL's, for `what` only it has.
    pub fn docker(&self, what: &str) -> Result<&DockerDriver, ControlError> {
        match self {
            Driver::Docker(d) => Ok(d),
            Driver::Engine(_) => Err(ControlError::Invalid(format!("{what} isn't available yet"))),
        }
    }

    pub fn host_cpus(&self) -> f64 {
        match self {
            Driver::Docker(d) => d.host_cpus,
            Driver::Engine(e) => e.host_cpus,
        }
    }

    /// Where an endpoint's compute answers, while it runs.
    pub async fn running(&self, endpoint_id: &str, pooling: bool) -> Running {
        match self {
            Driver::Docker(d) => match d.is_running(&container_name(endpoint_id)).await {
                true => d.ports(endpoint_id, pooling).await.map_or(Running::Unreachable, Running::At),
                false => Running::No,
            },
            Driver::Engine(e) => e.ports(endpoint_id).map_or(Running::No, Running::At),
        }
    }

    pub async fn stop(&self, endpoint_id: &str) -> anyhow::Result<()> {
        match self {
            Driver::Docker(d) => d.stop(endpoint_id).await,
            Driver::Engine(e) => e.stop(endpoint_id).await,
        }
    }

    /// Remove an endpoint's compute.
    pub async fn remove(&self, endpoint_id: &str) -> anyhow::Result<()> {
        match self {
            Driver::Docker(d) => d.remove(endpoint_id).await,
            Driver::Engine(e) => e.stop(endpoint_id).await,
        }
    }

    pub async fn drop_network(&self, project_id: &str) {
        if let Driver::Docker(d) = self {
            d.drop_network(project_id).await;
        }
    }

    /// Move a running compute's limits. An engine has its largest size's from its start: its
    /// memory can't be taken back, and nothing on a node limits one process's CPU.
    pub async fn set_size(&self, endpoint_id: &str, cu: f64, mem_mb: u64) -> anyhow::Result<()> {
        match self {
            Driver::Docker(d) => d.set_size(endpoint_id, cu, mem_mb).await,
            Driver::Engine(_) => Ok(()),
        }
    }

    pub async fn memory_in_use(&self, endpoint_id: &str) -> Option<u64> {
        match self {
            Driver::Docker(d) => d.memory_in_use(endpoint_id).await,
            Driver::Engine(e) => e.memory_in_use(endpoint_id),
        }
    }

    /// CPU use in cores of every running compute, by endpoint id.
    pub async fn cpu_usage(&self) -> anyhow::Result<HashMap<String, f64>> {
        match self {
            Driver::Docker(d) => d.cpu_usage().await,
            Driver::Engine(e) => Ok(e.cpu_usage()),
        }
    }

    /// What an endpoint's compute runs: its image's id.
    pub async fn image_id(&self, endpoint_id: &str) -> anyhow::Result<String> {
        match self {
            Driver::Docker(d) => d.image_id(&container_name(endpoint_id)).await,
            Driver::Engine(e) => Ok(e.image.clone()),
        }
    }

    // ── the pooler: PostgreSQL's image's ──

    pub async fn image_pools(&self, image: &str) -> Option<bool> {
        match self {
            Driver::Docker(d) => d.image_pools(image).await,
            Driver::Engine(_) => Some(false),
        }
    }

    pub async fn set_pool_size(&self, endpoint_id: &str, p: crate::config::PoolSettings) -> anyhow::Result<()> {
        match self {
            Driver::Docker(d) => d.set_pool_size(endpoint_id, p).await,
            Driver::Engine(_) => Ok(()),
        }
    }

    pub async fn pooler_busy(&self, endpoint_id: &str) -> bool {
        match self {
            Driver::Docker(d) => d.pooler_busy(endpoint_id).await,
            Driver::Engine(_) => false,
        }
    }

    pub async fn pooler_clients(&self, endpoint_id: &str) -> anyhow::Result<Vec<PoolerClient>> {
        match self {
            Driver::Docker(d) => d.pooler_clients(endpoint_id).await,
            Driver::Engine(_) => Ok(Vec::new()),
        }
    }

    pub async fn kill_pooler_client(&self, endpoint_id: &str, id: u64) -> anyhow::Result<()> {
        match self {
            Driver::Docker(d) => d.kill_pooler_client(endpoint_id, id).await,
            Driver::Engine(_) => Ok(()),
        }
    }
}

pub enum Running {
    No,
    At(Ports),
    /// It runs where nothing reaches it.
    Unreachable,
}

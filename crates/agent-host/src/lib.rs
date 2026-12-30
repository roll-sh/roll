//! roll code agents: the daemon behind `roll agent up` (docs/code/agents.md).
//!
//! The daemon is the authority for its machine, like a T3 Code server: it spawns the providers,
//! owns the files, keeps every record in an SQLite store stamped with a `seq`, and mirrors them
//! to the relay over one outbound WebSocket.

use agent_proto::{CodeGrant, Command, Delta, MachineInfo, Reply, Stamped, TunnelTarget};
use async_trait::async_trait;
use tokio::sync::broadcast;

pub mod config;
pub mod copied;
#[cfg(target_os = "linux")]
mod disk;
pub mod endpoints;
pub mod fs;
pub mod gateway;
pub mod github;
pub mod mcp;
pub mod git;
pub mod logo;
pub mod orchestrator;
pub mod pool;
mod ports;
pub mod provider;
pub mod registry;
pub mod relay;
pub mod runs;
pub mod seal;
pub mod store;
pub mod terminal;
pub mod tunnel;
mod usage;
pub mod user;

pub use orchestrator::Host;

/// Something the daemon has to tell the relay, as it happens.
#[derive(Clone, Debug)]
pub enum Outbound {
    Entity(Box<Stamped>),
    Delta(Delta),
    /// `MachineInfo` changed (a provider's probe answered, the settings changed): send `hello`
    /// again.
    Info(MachineInfo),
}

/// What the relay link needs from the daemon. The orchestrator implements it; the relay link
/// (`relay.rs`) only talks to this, so each side is tested on its own.
#[async_trait]
pub trait Daemon: Send + Sync + 'static {
    async fn info(&self) -> MachineInfo;

    /// Stored records with `seq > after`, oldest first, at most `limit`. Each record appears
    /// once, at its newest `seq`.
    async fn since(&self, after: u64, limit: usize) -> anyhow::Result<Vec<Stamped>>;

    /// Everything from now on. Subscribe before calling `since` so nothing falls in between;
    /// duplicates are harmless (the relay keeps the newest `seq`). A lagged receiver must
    /// resubscribe and replay from its last acknowledged `seq`.
    fn subscribe(&self) -> broadcast::Receiver<Outbound>;

    /// The newest `seq` written. Every record at or below it has already been broadcast, so a
    /// command's reply waits until the link has sent everything up to the `last_seq` read after
    /// the command finished.
    async fn last_seq(&self) -> anyhow::Result<u64>;

    /// Run a command. `id` is the client's idempotency key, per sender: a second call with the
    /// same `by` and `id` returns the first call's reply without running anything (another sender
    /// may use the same id for its own command). `by` is who sent it.
    async fn run(&self, id: String, by: String, command: Command) -> Reply;

    /// [`Daemon::run`] with the roll code access the relay granted for this command (cloning,
    /// publishing). A daemon that never touches roll code ignores it.
    async fn run_granted(&self, id: String, by: String, command: Command, grant: Option<CodeGrant>) -> Reply {
        let _ = grant;
        self.run(id, by, command).await
    }

    /// [`Daemon::run_granted`] with the relay's `ceiling` for an agent sender's command
    /// (`RelayFrame::Command`'s). A daemon that runs no agent turn ignores it.
    async fn run_framed(&self, id: String, by: String, command: Command, grant: Option<CodeGrant>, ceiling: Option<agent_proto::RuntimeMode>) -> Reply {
        let _ = ceiling;
        self.run_granted(id, by, command, grant).await
    }

    /// The forwarded ports whose connections the link carries (`tunnel.rs`). None: no forwards.
    fn forwards(&self) -> Option<std::sync::Arc<tunnel::Forwards>> {
        None
    }

    /// Where a stream the relay opens to this machine goes: a port on 127.0.0.1 (the pool's
    /// front, while this machine hosts the pool), or why there's nothing there.
    async fn tunnel_target(&self, target: TunnelTarget) -> Result<u16, String> {
        let _ = target;
        Err("this machine hosts no pool".into())
    }
}

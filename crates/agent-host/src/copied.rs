//! A sandbox made as a copy of another starts on that one's disk (docs/code/agents.md, "Copies"),
//! the daemon's own data included. Its daemon is another machine's, so before anything opens that
//! data it goes: the threads and their records (the relay has them under the machine they ran
//! on), the seal key and every key sealed to it, and the gateway's and the pool's sign-ins, which
//! live on one machine only. The projects stay, as new ones: their checkouts are on the disk.
//! What people and their agents keep in the home isn't touched.

use crate::config::Config;
use crate::store::Store;
use anyhow::Context;

/// Which machine the data was last cleared for: a copy is cleared once, and a copy of a copy
/// again.
const SETTING: &str = "copy";

pub fn settle(config: &Config, store: &Store) -> anyhow::Result<()> {
    let Some(me) = &config.copy else { return Ok(()) };
    if store.setting::<String>(SETTING)?.as_deref() == Some(me) {
        return Ok(());
    }
    // First, so a stop half-way starts over.
    for dir in ["gateway", "pool"] {
        match std::fs::remove_dir_all(config.home.join(dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("removing the copied {dir} data")),
            _ => {}
        }
    }
    let projects = store.start_as_copy(SETTING, me)?;
    tracing::info!(machine = %me, projects, "this machine started as a copy: kept its projects, dropped the other's threads, keys and sign-ins");
    Ok(())
}

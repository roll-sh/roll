//! `disk.look` and `disk.clear`: what fills the machine's disk and can be made again
//! ([`crate::disk`]). Elsewhere than on Linux the daemon doesn't name the feature and refuses both.

use super::{Fail, Host, Res};
use agent_proto::Reply;
use std::sync::Weak;

/// Keeps a sandbox's disk from filling up. Its server makes it larger as it runs low, long before
/// this; when it's as large as it may get and still about to be full, what its tools make again by
/// themselves goes, so that what runs there doesn't fail with "no space left on device".
#[cfg(target_os = "linux")]
pub(super) fn spawn_keeper(host: Weak<Host>) {
    use std::time::Duration;
    const EVERY: Duration = Duration::from_secs(60);
    /// After a look with nothing to clear.
    const AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
    if crate::user::env_var("IS_SANDBOX").as_deref() != Some("1") {
        return;
    }
    tokio::spawn(async move {
        let (mut nearly, mut wait) = (false, EVERY);
        loop {
            tokio::time::sleep(wait).await;
            wait = EVERY;
            let disk = tokio::task::spawn_blocking(crate::usage::home_disk).await.ok().flatten();
            // Twice in a row: one that can still grow has by now.
            let was = std::mem::replace(&mut nearly, disk.is_some_and(crate::disk::nearly_full));
            let Some(disk) = disk.filter(|_| was && nearly) else { continue };
            let Some(host) = host.upgrade() else { return };
            match host.make_room(disk).await {
                Ok(0) => wait = AGAIN_AFTER,
                Ok(bytes) => {
                    tracing::info!(bytes, "cleared build files and downloads: the disk was nearly full");
                    *crate::usage::CLEARED.lock().unwrap() = Some(agent_proto::DiskFreed { at: super::now(), bytes });
                }
                Err(e) => {
                    tracing::warn!("making room on the disk: {e:?}");
                    wait = AGAIN_AFTER;
                }
            }
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub(super) fn spawn_keeper(_: Weak<Host>) {}

#[cfg(target_os = "linux")]
impl Host {
    /// The home, and every folder a project or a thread works in.
    fn disk_places(&self) -> Res<crate::disk::Places> {
        use agent_proto::{Entity, EntityKind};
        let home = crate::config::user_home().ok_or_else(|| Fail::Invalid("this machine has no home folder".into()))?;
        let mut roots = vec![home.clone(), self.config.work_dir(), self.config.home.clone()];
        for entity in self.store.list(EntityKind::Project)? {
            if let Entity::Project(p) = entity {
                roots.push(p.path.into());
            }
        }
        for entity in self.store.list(EntityKind::Thread)? {
            if let Entity::Thread(t) = entity {
                roots.push(t.cwd.into());
            }
        }
        Ok(crate::disk::Places { home, roots })
    }

    pub(super) async fn disk_look(&self) -> Res<Reply> {
        let found = crate::disk::look(self.disk_places()?).await?;
        Ok(Reply::DiskFound { items: found.items, partial: found.partial })
    }

    pub(super) async fn disk_clear(&self, paths: Vec<String>) -> Res<Reply> {
        let Ok(held) = self.clearing.clone().try_lock_owned() else {
            return Err(Fail::Conflict("this machine's disk is being cleared already".into()));
        };
        let (cleared, done) = crate::disk::clear(self.disk_places()?, paths, held).await?;
        Ok(Reply::DiskCleared { freed: cleared.freed(), kept: cleared.kept(), more: !done })
    }

    /// Clears what a nearly full `disk` needs gone of what can be made again; the bytes freed.
    async fn make_room(&self, disk: agent_proto::Gauge) -> Res<u64> {
        let Ok(held) = self.clearing.clone().try_lock_owned() else { return Ok(0) };
        let places = self.disk_places()?;
        let found = crate::disk::look(places.clone()).await?;
        let paths = crate::disk::enough(found.items, disk);
        if paths.is_empty() {
            return Ok(0);
        }
        let (cleared, _) = crate::disk::clear(places, paths, held).await?;
        Ok(cleared.freed())
    }
}

#[cfg(not(target_os = "linux"))]
impl Host {
    pub(super) async fn disk_look(&self) -> Res<Reply> {
        Err(Fail::Invalid("only a machine on Linux can do this".into()))
    }

    pub(super) async fn disk_clear(&self, _: Vec<String>) -> Res<Reply> {
        self.disk_look().await
    }
}

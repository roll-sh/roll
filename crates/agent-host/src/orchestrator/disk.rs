//! `disk.look` and `disk.clear`: what fills the machine's disk and can be made again
//! ([`crate::disk`]). Elsewhere than on Linux the daemon doesn't name the feature and refuses both.

use super::{Fail, Host, Res};
use agent_proto::Reply;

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

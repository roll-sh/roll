//! Moving a materialized tree from one changeset to another by applying the diff between them,
//! instead of writing the whole tree again (the merge queue tests a new tip every batch).
//!
//! The same rules as [`Store::materialize`] hold for hostile trees: nothing is ever written
//! through a symlink, and anything on disk that doesn't look like what the old tree says is an
//! error, so the caller falls back to a fresh materialize.

use crate::ids::ChangesetId;
use crate::model::Mode;
use crate::read::FileDiff;
use crate::Store;
use std::path::{Path, PathBuf};

/// The most bytes one move writes: past it the tree is written from scratch, within a checkout's
/// limits.
const MAX_MOVE_BYTES: u64 = 1 << 30;

impl Store {
    /// Bring `dir`, which holds exactly the tree of `from` (as [`Store::materialize`] wrote it),
    /// to the tree of `to`. Returns how many files were written or removed. On error `dir` is in
    /// an unknown state: materialize it again from scratch.
    pub async fn checkout_delta(&self, repo: &str, from: &ChangesetId, to: &ChangesetId, dir: &Path) -> anyhow::Result<u64> {
        if from == to {
            return Ok(0);
        }
        let diffs = self.compare(repo, from, to)?;
        let (mut touched, mut bytes) = (0, 0);
        // Removals first: a file can become a directory and the other way round.
        for d in diffs.iter().filter(|d| d.old_mode.is_some() && kind_changed(d)) {
            let p = parent_dirs_ok(dir, d.path.as_str()).await?;
            let meta = tokio::fs::symlink_metadata(&p).await.map_err(|e| anyhow::anyhow!("{}: {e}", d.path))?;
            match d.old_mode {
                Some(Mode::Gitlink) if meta.is_dir() => tokio::fs::remove_dir(&p).await?,
                Some(Mode::Gitlink) => anyhow::bail!("{} should be a submodule directory", d.path),
                _ if meta.is_dir() => anyhow::bail!("{} is a directory on disk", d.path),
                _ => tokio::fs::remove_file(&p).await?,
            }
            touched += 1;
            prune_empty(dir, &p).await;
        }
        for d in diffs.iter().filter(|d| d.new_mode.is_some()) {
            let (Some(mode), Some(oid)) = (d.new_mode, d.new_oid) else { continue };
            let p = make_parents(dir, d.path.as_str()).await?;
            match tokio::fs::symlink_metadata(&p).await {
                Ok(m) if m.is_dir() && mode == Mode::Gitlink => continue,
                Ok(m) if m.is_dir() => anyhow::bail!("{} is a directory on disk", d.path),
                // Never write through what's there (it may be a symlink): replace it.
                Ok(_) => tokio::fs::remove_file(&p).await?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            touched += 1;
            if mode == Mode::Gitlink {
                tokio::fs::create_dir(&p).await?;
                continue;
            }
            let data = self.get_blob(repo, &oid).await?.ok_or_else(|| anyhow::anyhow!("blob {oid} missing"))?;
            bytes += data.len() as u64;
            anyhow::ensure!(bytes <= MAX_MOVE_BYTES, "more than {} GiB differ", MAX_MOVE_BYTES >> 30);
            write_file(&p, mode, &data).await?;
        }
        Ok(touched)
    }
}

/// The difference between two trees, for a copy of the first held elsewhere
/// ([`Store::tree_delta`]).
#[derive(Debug, Default)]
pub struct TreeDelta {
    /// Paths to take away before anything is put: deleted, or becoming another kind of thing.
    pub removed: Vec<String>,
    /// Paths and what they hold now (a symlink's data is its target; a submodule is an empty
    /// directory, with none).
    pub put: Vec<(String, Mode, bytes::Bytes)>,
}

/// Files read at once for a difference (each is a round trip to object storage).
const DELTA_READS: usize = 16;

impl Store {
    /// What brings a copy of `from`'s tree to `to`'s, as [`Store::checkout_delta`] would: `None`
    /// when more than `max_files` paths differ or what they hold passes `max_bytes` (the whole
    /// tree is the better way then).
    pub async fn tree_delta(&self, repo: &str, from: &ChangesetId, to: &ChangesetId, max_files: usize, max_bytes: u64) -> anyhow::Result<Option<TreeDelta>> {
        use futures::{StreamExt, TryStreamExt};
        let diffs = self.compare(repo, from, to)?;
        if diffs.len() > max_files {
            return Ok(None);
        }
        let removed = diffs.iter().filter(|d| d.old_mode.is_some() && kind_changed(d)).map(|d| d.path.as_str().to_string()).collect();
        let wanted = diffs.into_iter().filter_map(|d| {
            let (mode, oid) = (d.new_mode?, d.new_oid?);
            // A submodule that moved to another commit is the same empty directory.
            (mode != Mode::Gitlink || d.old_mode != Some(Mode::Gitlink)).then_some((d.path, mode, oid))
        });
        let mut reads = futures::stream::iter(wanted.map(|(path, mode, oid)| async move {
            let data = match mode {
                Mode::Gitlink => bytes::Bytes::new(),
                _ => self.get_blob(repo, &oid).await?.ok_or_else(|| anyhow::anyhow!("blob {oid} missing"))?,
            };
            anyhow::Ok((path.as_str().to_string(), mode, data))
        }))
        .buffered(DELTA_READS);
        let (mut put, mut bytes) = (Vec::new(), 0u64);
        while let Some(f) = reads.try_next().await? {
            bytes += f.2.len() as u64;
            if bytes > max_bytes {
                return Ok(None);
            }
            put.push(f);
        }
        drop(reads);
        Ok(Some(TreeDelta { removed, put }))
    }
}

/// Whether the old entry has to go before the new one is written: deleted, or a different kind
/// (file, symlink, submodule). Plain content and exec-bit changes are rewritten in place.
fn kind_changed(d: &FileDiff) -> bool {
    let kind = |m: Mode| match m {
        Mode::Regular | Mode::Executable => 0,
        Mode::Symlink => 1,
        Mode::Gitlink => 2,
    };
    match (d.old_mode, d.new_mode) {
        (Some(_), None) => true,
        (Some(a), Some(b)) => kind(a) != kind(b),
        _ => false,
    }
}

/// `dir/path`, after checking every directory on the way is a real directory (not a symlink).
async fn parent_dirs_ok(dir: &Path, path: &str) -> anyhow::Result<PathBuf> {
    let mut at = dir.to_path_buf();
    let parts: Vec<&str> = path.split('/').collect();
    for c in &parts[..parts.len() - 1] {
        at.push(c);
        let m = tokio::fs::symlink_metadata(&at).await.map_err(|e| anyhow::anyhow!("{}: {e}", at.display()))?;
        if !m.is_dir() {
            anyhow::bail!("{} isn't a directory on disk", at.display());
        }
    }
    at.push(parts[parts.len() - 1]);
    Ok(at)
}

/// Like [`parent_dirs_ok`], creating missing directories.
async fn make_parents(dir: &Path, path: &str) -> anyhow::Result<PathBuf> {
    let mut at = dir.to_path_buf();
    let parts: Vec<&str> = path.split('/').collect();
    for c in &parts[..parts.len() - 1] {
        at.push(c);
        match tokio::fs::symlink_metadata(&at).await {
            Ok(m) if m.is_dir() => {}
            Ok(_) => anyhow::bail!("{} isn't a directory on disk", at.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => tokio::fs::create_dir(&at).await?,
            Err(e) => return Err(e.into()),
        }
    }
    at.push(parts[parts.len() - 1]);
    Ok(at)
}

/// Remove directories left empty above `removed`, up to (not including) `dir`.
async fn prune_empty(dir: &Path, removed: &Path) {
    let mut at = removed.parent();
    while let Some(p) = at {
        if p == dir || !p.starts_with(dir) || tokio::fs::remove_dir(p).await.is_err() {
            return;
        }
        at = p.parent();
    }
}

pub(crate) async fn write_file(p: &Path, mode: Mode, data: &[u8]) -> anyhow::Result<()> {
    if mode == Mode::Symlink {
        #[cfg(unix)]
        {
            let target = String::from_utf8_lossy(data).into_owned();
            tokio::fs::symlink(target, p).await?;
            return Ok(());
        }
    }
    tokio::fs::write(p, data).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = if mode == Mode::Executable { 0o755 } else { 0o644 };
        tokio::fs::set_permissions(p, std::fs::Permissions::from_mode(perm)).await?;
    }
    Ok(())
}

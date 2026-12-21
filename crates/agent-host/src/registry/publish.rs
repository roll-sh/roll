//! A package install on a two-user daemon (docs/code/agents.md, "Two users"): `npm` or `uv` runs
//! as the agent user, in a staging folder of its own under the agent's home, never as the daemon
//! (its packages' scripts are code). The daemon then copies what came out into its own tools
//! folder, which agents can run but not change, checking every entry on the way:
//!
//! - Each entry of the staged tree is opened with the agent's file system identity and never
//!   through a link: a folder or file the agent swapped for a link to the daemon's data can't be
//!   read, as the agent can't read it.
//! - Folders, regular files and links only. A file gets 0755 when the package made it executable,
//!   else 0644: never setuid, setgid, or writable by anyone but the daemon.
//! - A link stays inside the tree: a relative one, or an absolute one into the staging folder
//!   (pointed at the same place in the copy), that the kernel resolves to something in the copy
//!   once it's all there (a dangling one is refused too). The one link out a package may have is
//!   a Python environment's to its system interpreter: a file root owns, in folders only root can
//!   change.
//! - What names the staging folder is pointed at the copy: a script's first lines (its `#!`, and
//!   uv's `exec` line for a long path) and a Python environment's `pyvenv.cfg`.
//! - At most [`MAX_ENTRIES`] entries, [`MAX_BYTES`] bytes and [`MAX_DEPTH`] folders deep.
//!
//! The manifest and the command are checked on the copy (`packages.rs`), never on the staging
//! folder the agent can still change.

use anyhow::{Context, bail};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// The most entries a published package may have.
pub(super) const MAX_ENTRIES: usize = 400_000;
/// The most bytes a published package may have.
pub(super) const MAX_BYTES: u64 = 4 << 30;
/// The deepest a published package's folders may go.
pub(super) const MAX_DEPTH: usize = 64;
/// How far into a script its opening lines may name the staging folder.
const HEADER: usize = 4096;

/// A staging folder under the agent's home for one install: made and removed as the agent.
pub(super) struct Staging {
    path: PathBuf,
}

impl Staging {
    /// A fresh folder for one install, or `None` where agents run as the daemon (one user: the
    /// install goes straight into the tools folder, as before).
    pub(super) async fn new() -> anyhow::Result<Option<Staging>> {
        let Some(agent) = crate::user::agent() else { return Ok(None) };
        let path = agent.home.join(".cache").join("roll").join("acp-staging").join(format!("{:016x}", rand::random::<u64>()));
        crate::user::create_dir_all(&path).await.with_context(|| format!("making {}", path.display()))?;
        Ok(Some(Staging { path }))
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Copies the staging folder into `dest` (made here, replacing nothing: `dest` mustn't
    /// exist), checked as the module says. A failure leaves no `dest`.
    pub(super) async fn publish(&self, dest: &Path) -> anyhow::Result<()> {
        let (from, dest) = (self.path.clone(), dest.to_path_buf());
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        tokio::task::spawn_blocking(move || copy_tree(&from, &dest)).await?
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let path = self.path.clone();
        // As the agent, whose files these are; off the runtime's threads when there is one.
        let remove = move || {
            if let Err(e) = crate::user::as_agent(|| std::fs::remove_dir_all(&path))
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("removing the staging folder {}: {e}", path.display());
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(remove)),
            Err(_) => remove(),
        }
    }
}

/// What a walk of the staged tree has used of the limits.
#[derive(Default)]
struct Used {
    entries: usize,
    bytes: u64,
}

/// [`Staging::publish`]'s copy; a failure leaves no `dest`.
fn copy_tree(from: &Path, dest: &Path) -> anyhow::Result<()> {
    let meta = crate::user::as_agent(|| std::fs::symlink_metadata(from)).with_context(|| format!("reading {}", from.display()))?;
    if !meta.is_dir() {
        bail!("the install left no folder");
    }
    std::fs::create_dir(dest).with_context(|| format!("making {}", dest.display()))?;
    let made = copy_checked(from, dest);
    if made.is_err() {
        let _ = std::fs::remove_dir_all(dest);
    }
    made
}

fn copy_checked(from: &Path, dest: &Path) -> anyhow::Result<()> {
    let mut links = Vec::new();
    copy_dir(from, dest, from, dest, 0, &mut Used::default(), &mut links)?;
    // Only now that every entry is there: where each link really goes, through the copy's own
    // links (a link `..` past a linked folder isn't where it reads).
    let inside = std::fs::canonicalize(dest)?;
    for (rel, target) in links {
        let to = std::fs::canonicalize(dest.join(&rel)).map_err(|_| anyhow::anyhow!("{} links to nothing in the package ({})", rel.display(), target.display()))?;
        if !to.starts_with(&inside) && !(target.is_absolute() && system_file(&target)) {
            bail!("{} links outside the package ({})", rel.display(), target.display());
        }
    }
    Ok(())
}

/// Every link copied, with what it points at in the copy.
type Links = Vec<(PathBuf, PathBuf)>;

fn copy_dir(root: &Path, dest_root: &Path, dir: &Path, dest: &Path, depth: usize, used: &mut Used, links: &mut Links) -> anyhow::Result<()> {
    if depth >= MAX_DEPTH {
        bail!("the package's folders go deeper than {MAX_DEPTH}");
    }
    let mut names: Vec<std::ffi::OsString> =
        crate::user::as_agent(|| std::fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name())).collect()).with_context(|| format!("listing {}", dir.display()))?;
    names.sort();
    for name in names {
        used.entries += 1;
        if used.entries > MAX_ENTRIES {
            bail!("the package has more than {MAX_ENTRIES} files");
        }
        let (src, out) = (dir.join(&name), dest.join(&name));
        let rel = src.strip_prefix(root).expect("under the root").to_path_buf();
        let meta = crate::user::as_agent(|| std::fs::symlink_metadata(&src)).with_context(|| format!("reading {}", rel.display()))?;
        let kind = meta.file_type();
        if kind.is_dir() {
            std::fs::create_dir(&out).with_context(|| format!("making {}", rel.display()))?;
            copy_dir(root, dest_root, &src, &out, depth + 1, used, links)?;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755))?;
        } else if kind.is_symlink() {
            let target = crate::user::as_agent(|| std::fs::read_link(&src)).with_context(|| format!("reading the link {}", rel.display()))?;
            let target = link_target(root, dest_root, &rel, &target)?;
            std::os::unix::fs::symlink(&target, &out).with_context(|| format!("linking {}", rel.display()))?;
            links.push((rel, target));
        } else if kind.is_file() {
            copy_file(root, dest_root, &src, &out, &rel, used)?;
        } else {
            bail!("{} is neither a file, a folder nor a link", rel.display());
        }
    }
    Ok(())
}

fn copy_file(root: &Path, dest_root: &Path, src: &Path, out: &Path, rel: &Path, used: &mut Used) -> anyhow::Result<()> {
    // Opened as the agent and never through a link: what the agent can't read stays unread.
    let mut file = crate::user::as_agent(|| std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(src))
        .with_context(|| format!("opening {}", rel.display()))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        bail!("{} isn't a regular file", rel.display());
    }
    used.bytes += meta.len();
    if used.bytes > MAX_BYTES {
        bail!("the package is bigger than {} MiB", MAX_BYTES >> 20);
    }
    let exec = meta.permissions().mode() & 0o100 != 0;
    let mut dest = std::fs::OpenOptions::new().write(true).create_new(true).mode(if exec { 0o755 } else { 0o644 }).open(out).with_context(|| format!("making {}", rel.display()))?;
    let mut head = Vec::new();
    (&mut file).take(HEADER as u64).read_to_end(&mut head)?;
    let rewrite = head.starts_with(b"#!") || rel.file_name().is_some_and(|n| n == "pyvenv.cfg");
    let head = if rewrite { relocate_head(&head, root, dest_root, rel.file_name().is_some_and(|n| n == "pyvenv.cfg")) } else { head };
    dest.write_all(&head)?;
    // At most what it said its size was (it can't grow the copy past the limit meanwhile).
    let rest = meta.len().saturating_sub(HEADER as u64);
    std::io::copy(&mut (&mut file).take(rest), &mut dest)?;
    // The mode as said, whatever the umask took away.
    dest.set_permissions(std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }))?;
    Ok(())
}

/// The staging folder named in a script's opening lines (up to its third line), or anywhere in a
/// `pyvenv.cfg`, pointed at the copy.
fn relocate_head(head: &[u8], root: &Path, dest_root: &Path, whole: bool) -> Vec<u8> {
    let (from, to) = (root.as_os_str().as_encoded_bytes(), dest_root.as_os_str().as_encoded_bytes());
    let end = if whole { head.len() } else { head.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(2).map_or(head.len(), |(i, _)| i + 1) };
    let mut out = Vec::with_capacity(head.len());
    let mut i = 0;
    while i < end {
        if head[i..end].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(head[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&head[end..]);
    out
}

/// Where a link of the staged tree at `rel` points in the copy, or why it can't be published.
fn link_target(root: &Path, dest_root: &Path, rel: &Path, target: &Path) -> anyhow::Result<PathBuf> {
    let out_of_tree = || anyhow::anyhow!("{} links outside the package ({})", rel.display(), target.display());
    if target.is_absolute() {
        if let Ok(inside) = target.strip_prefix(root) {
            // Into the staging folder: the same place in the copy.
            if lexically_inside(Path::new(""), inside).is_none() {
                return Err(out_of_tree());
            }
            return Ok(dest_root.join(inside));
        }
        if system_file(target) {
            return Ok(target.to_path_buf());
        }
        return Err(out_of_tree());
    }
    lexically_inside(rel.parent().unwrap_or(Path::new("")), target).ok_or_else(out_of_tree)?;
    Ok(target.to_path_buf())
}

/// `base` joined with a relative `path`, as long as it never climbs above the tree's root.
fn lexically_inside(base: &Path, path: &Path) -> Option<PathBuf> {
    let mut at: Vec<Component> = base.components().collect();
    for c in path.components() {
        match c {
            Component::Normal(_) => at.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                at.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(at.iter().collect())
}

/// A file only root can change: it, everything its links go through, and every folder above
/// them, root's and writable by no one else (a system Python a virtual environment links to).
fn system_file(path: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else { return false };
    let only_root = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| {
        use std::os::unix::fs::MetadataExt;
        m.uid() == 0 && m.mode() & 0o022 == 0
    });
    // Each link on the way is root's too (a link's own mode is 0777: its folder decides).
    let mut hop = path.to_path_buf();
    for _ in 0..16 {
        let Ok(meta) = std::fs::symlink_metadata(&hop) else { return false };
        if !meta.file_type().is_symlink() {
            break;
        }
        if hop.ancestors().skip(1).any(|a| !a.as_os_str().is_empty() && !only_root(a)) {
            return false;
        }
        let Ok(next) = std::fs::read_link(&hop) else { return false };
        hop = hop.parent().unwrap_or(Path::new("/")).join(next);
    }
    real.is_file() && real.ancestors().all(|a| a.as_os_str().is_empty() || only_root(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_stay_in_the_tree() {
        let (root, dest) = (Path::new("/stage/abc"), Path::new("/tools/x/npm"));
        let ok = |rel: &str, t: &str| link_target(root, dest, Path::new(rel), Path::new(t));
        assert_eq!(ok("bin/cline", "../lib/node_modules/cline/bin/cline.js").unwrap(), Path::new("../lib/node_modules/cline/bin/cline.js"));
        assert_eq!(ok("tools/a/bin/python", "/stage/abc/py/cpython/bin/python3").unwrap(), Path::new("/tools/x/npm/py/cpython/bin/python3"));
        for (rel, t) in [("bin/x", "../../etc/passwd"), ("x", ".."), ("bin/x", "/stage/abc/../other"), ("bin/x", "/home/roll/.local/share/roll/agent/agent.db"), ("bin/x", "/stage/abcd/y")] {
            assert!(ok(rel, t).is_err(), "{rel} -> {t}");
        }
    }

    #[test]
    fn the_staging_folder_is_renamed_in_a_scripts_first_lines_only() {
        let (root, dest) = (Path::new("/s/1"), Path::new("/t/py"));
        let script = b"#!/s/1/tools/a/bin/python\n# -*- coding: utf-8 -*-\nimport sys\nprint('/s/1/kept')\n";
        assert_eq!(relocate_head(script, root, dest, false), b"#!/t/py/tools/a/bin/python\n# -*- coding: utf-8 -*-\nimport sys\nprint('/s/1/kept')\n");
        let cfg = b"home = /usr/bin\nuv = 0.9\nextra = /s/1/py\n";
        assert_eq!(relocate_head(cfg, root, dest, true), b"home = /usr/bin\nuv = 0.9\nextra = /t/py/py\n");
    }

    /// A tree copied without the agent user (as the test's own user): files, links and modes as
    /// the module says, and a link out refused with nothing left behind.
    #[test]
    fn a_staged_tree_is_copied_with_its_modes_and_links_checked() {
        let base = tempfile::tempdir().unwrap();
        let stage = base.path().join("stage");
        std::fs::create_dir_all(stage.join("lib/pkg")).unwrap();
        std::fs::create_dir_all(stage.join("bin")).unwrap();
        std::fs::write(stage.join("lib/pkg/cli.js"), format!("#!{}/bin/node\nconsole.log(1)\n", stage.display())).unwrap();
        std::fs::set_permissions(stage.join("lib/pkg/cli.js"), std::fs::Permissions::from_mode(0o4777)).unwrap();
        std::fs::write(stage.join("lib/pkg/data.json"), "{}").unwrap();
        std::fs::set_permissions(stage.join("lib/pkg/data.json"), std::fs::Permissions::from_mode(0o666)).unwrap();
        std::os::unix::fs::symlink("../lib/pkg/cli.js", stage.join("bin/cli")).unwrap();
        let dest = base.path().join("npm");
        copy_tree(&stage, &dest).unwrap();
        let mode = |p: &str| std::fs::metadata(dest.join(p)).unwrap().permissions().mode() & 0o7777;
        assert_eq!((mode("lib/pkg/cli.js"), mode("lib/pkg/data.json"), mode("lib")), (0o755, 0o644, 0o755));
        assert_eq!(std::fs::read_link(dest.join("bin/cli")).unwrap(), Path::new("../lib/pkg/cli.js"));
        assert_eq!(std::fs::read_to_string(dest.join("lib/pkg/cli.js")).unwrap(), format!("#!{}/bin/node\nconsole.log(1)\n", dest.display()));

        let secret = base.path().join("agent.db");
        std::fs::write(&secret, "seal key").unwrap();
        std::os::unix::fs::symlink(&secret, stage.join("bin/db")).unwrap();
        let dest = base.path().join("npm2");
        let err = copy_tree(&stage, &dest).unwrap_err();
        assert!(err.to_string().contains("links outside the package"), "{err:#}");
        assert!(!dest.exists());
        std::fs::remove_file(stage.join("bin/db")).unwrap();

        // `..` after a linked folder goes where the folder's target is: out of the tree here,
        // though it reads as inside.
        std::fs::create_dir_all(stage.join("deep/x")).unwrap();
        std::os::unix::fs::symlink("../..", stage.join("deep/x/d")).unwrap();
        std::os::unix::fs::symlink("d/../..", stage.join("deep/x/l")).unwrap();
        let err = copy_tree(&stage, &dest).unwrap_err();
        assert!(err.to_string().contains("deep/x/l links outside the package"), "{err:#}");
        assert!(!dest.exists());
        // And a link to nothing.
        std::fs::remove_file(stage.join("deep/x/l")).unwrap();
        std::os::unix::fs::symlink("gone", stage.join("deep/x/l")).unwrap();
        let err = copy_tree(&stage, &dest).unwrap_err();
        assert!(err.to_string().contains("links to nothing"), "{err:#}");
    }
}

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
//!   a Python environment's to its system interpreter (`bin/python3 -> python -> /usr/bin/python3`):
//!   it must end at a `python…` executable in `/usr/bin` or `/usr/local/bin` that root owns, and
//!   every step outside the copy must be in folders only root can change. uv is told to use a
//!   Python of its own in the staging folder (`UV_PYTHON_PREFERENCE=only-managed`), so the usual
//!   environment has no link out at all.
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
        if !to.starts_with(&inside) && !reaches_interpreter(&dest.join(&rel), &inside) {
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
    // Counted as they're read: a folder of millions stops at the limit.
    let room = MAX_ENTRIES - used.entries;
    let names = crate::user::as_agent(|| {
        let mut names = Vec::new();
        for e in std::fs::read_dir(dir)? {
            names.push(e?.file_name());
            if names.len() > room {
                return Ok(None);
            }
        }
        Ok(Some(names))
    })
    .with_context(|| format!("listing {}", dir.display()))?;
    let Some(mut names) = names else { bail!("the package has more than {MAX_ENTRIES} files") };
    names.sort();
    used.entries += names.len();
    for name in names {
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
    // Within what it said its size was, like the rest.
    let mut head = Vec::new();
    (&mut file).take((HEADER as u64).min(meta.len())).read_to_end(&mut head)?;
    let read = head.len() as u64;
    let rewrite = head.starts_with(b"#!") || rel.file_name().is_some_and(|n| n == "pyvenv.cfg");
    let head = if rewrite { relocate_head(&head, root, dest_root, rel.file_name().is_some_and(|n| n == "pyvenv.cfg")) } else { head };
    dest.write_all(&head)?;
    // At most what it said its size was (it can't grow the copy past the limit meanwhile).
    let rest = meta.len().saturating_sub(read);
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
        // Out of the tree: only toward a system Python, which the check after the copy makes sure
        // of step by step (`reaches_interpreter`).
        if std::fs::canonicalize(target).is_ok_and(|real| interpreter_shaped(&real)) {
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

/// Root's and writable by no one else.
fn only_root(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
}

/// A folder and every folder above it only root can change.
fn root_folders(p: &Path) -> bool {
    p.ancestors().all(|a| a.as_os_str().is_empty() || only_root(a))
}

/// A Python a virtual environment may link to: `python…` right in `/usr/bin` or `/usr/local/bin`.
fn interpreter_shaped(real: &Path) -> bool {
    matches!(real.parent().and_then(Path::to_str), Some("/usr/bin" | "/usr/local/bin")) && real.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("python"))
}

/// Whether `link` (in the copy, whose real path is `inside`) gets, link by link, to a system
/// Python: each step that leaves the copy is in folders only root can change, and it ends at an
/// [`interpreter_shaped`] file root owns and no one else can write.
fn reaches_interpreter(link: &Path, inside: &Path) -> bool {
    let mut hop = link.to_path_buf();
    for _ in 0..40 {
        let Ok(meta) = std::fs::symlink_metadata(&hop) else { return false };
        if !meta.file_type().is_symlink() {
            break;
        }
        let Ok(next) = std::fs::read_link(&hop) else { return false };
        let joined = if next.is_absolute() { next } else { hop.parent().unwrap_or(Path::new("/")).join(next) };
        // The folder the next step is in, resolved: the copy's, or root's alone.
        let (Some(parent), Some(name)) = (joined.parent().and_then(|p| std::fs::canonicalize(p).ok()), joined.file_name()) else { return false };
        if !parent.starts_with(inside) && !root_folders(&parent) {
            return false;
        }
        hop = parent.join(name);
    }
    let Ok(real) = std::fs::canonicalize(link) else { return false };
    let file = std::fs::metadata(&real).is_ok_and(|m| {
        use std::os::unix::fs::MetadataExt;
        m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0 && m.mode() & 0o111 != 0
    });
    file && real.parent().is_some_and(root_folders) && interpreter_shaped(&real)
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
        for (rel, t) in [("bin/x", "../../etc/passwd"), ("x", ".."), ("bin/x", "/stage/abc/../other"), ("bin/x", "/home/roll/.local/share/roll/agent/agent.db"), ("bin/x", "/stage/abcd/y"), ("bin/x", "/usr/bin/env")] {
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

    /// A uv environment on a system Python: `python3 -> python -> /usr/bin/python3` is published,
    /// and a step through a folder someone else can change, or a link to another system program,
    /// isn't.
    #[test]
    fn a_virtual_environment_may_link_to_the_system_python_only() {
        let system = Path::new("/usr/bin/python3");
        if !std::fs::canonicalize(system).is_ok_and(|r| interpreter_shaped(&r)) {
            eprintln!("skipped: no system /usr/bin/python3 here");
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let stage = base.path().join("stage");
        let venv = stage.join("tool/bin");
        std::fs::create_dir_all(&venv).unwrap();
        std::fs::create_dir_all(stage.join("tool/lib")).unwrap();
        std::os::unix::fs::symlink("lib", stage.join("tool/lib64")).unwrap();
        std::os::unix::fs::symlink(system, venv.join("python")).unwrap();
        std::os::unix::fs::symlink("python", venv.join("python3")).unwrap();
        std::fs::write(stage.join("tool/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let dest = base.path().join("python");
        copy_tree(&stage, &dest).unwrap();
        assert_eq!(std::fs::read_link(dest.join("tool/bin/python3")).unwrap(), Path::new("python"));
        std::fs::remove_dir_all(&dest).unwrap();

        // Through a folder that isn't root's: someone could point it elsewhere later.
        std::os::unix::fs::symlink(system, base.path().join("hop")).unwrap();
        std::os::unix::fs::symlink(base.path().join("hop"), venv.join("py")).unwrap();
        let err = copy_tree(&stage, &dest).unwrap_err();
        assert!(err.to_string().contains("tool/bin/py links outside the package"), "{err:#}");
        std::fs::remove_file(venv.join("py")).unwrap();
        // Another system program.
        std::os::unix::fs::symlink("/usr/bin/env", venv.join("env")).unwrap();
        let err = copy_tree(&stage, &dest).unwrap_err();
        assert!(err.to_string().contains("tool/bin/env links outside the package"), "{err:#}");
        assert!(!dest.exists());
    }
}

//! The bundle isolated work travels in (docs/cloud/README.md, "Isolated work"): one gzipped tar
//! with the run's environment (`env`) and the tree from `Code::checkout` (`tree/…`). rolld packs it
//! and uploads it to S3 under a per-run key; the task's `fetch` container downloads it through a
//! presigned URL and unpacks it here.
//!
//! The tree is a customer's, so unpacking follows `Store::materialize`'s rules for hostile trees:
//! every path is relative with plain components, nothing that exists already is written again (a
//! repeated name fails the run), symlinks are made but never followed (no later entry may go
//! through one), only files, directories and symlinks are allowed, and sizes are bounded by the
//! bytes actually read, never by what a header claims.
//!
//! The archive is read raw: the tar crate would read a GNU long-name or PAX entry's whole body
//! into memory, sized by its header, before any limit here runs. Long names and link targets are
//! read here, at most [`MAX_NAME_BYTES`]; PAX entries are refused ([`pack`] never writes one);
//! directories and symlinks carry no body. So every byte read is a header or a counted file.
//!
//! The format is versioned by its first entry (`roll-bundle-1`): a fetcher of another version
//! refuses the bundle instead of guessing.
//!
//! A kept build (docs/previews.md, "Build once, start fast") travels the same way: the files a
//! preview's `build` left in its working directory, packed by [`pack_files`] in the build's own
//! task and unpacked by [`unpack_files`] in every start of that revision. It's as hostile as a
//! pushed tree (customer code wrote it), so the same rules read it. It carries no env (a start's
//! comes in its own bundle), and each file's time, which a tree's has none of.

use anyhow::{Context, bail, ensure};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// The first entry of every bundle.
pub const VERSION: &str = "roll-bundle-1";
/// The env file inside the bundle, and the name `fetch` writes it under.
pub const ENV: &str = "env";
const TREE: &str = "tree/";
const MAX_ENV_BYTES: u64 = 1 << 20;
/// The longest name or symlink target a bundle may carry (Linux's `PATH_MAX`).
pub const MAX_NAME_BYTES: u64 = 4096;

/// What a bundle may hold. The defaults are code-git's `Limits` (a pushed object at most
/// 100 MiB, a pack at most 2 GiB unpacked), so any tree roll stores fits.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_file_bytes: u64,
    pub max_entries: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_bytes: 2 << 30, max_file_bytes: 100 << 20, max_entries: 1_000_000 }
    }
}

/// An environment variable's name: what a POSIX shell can export.
pub fn valid_name(k: &str) -> bool {
    let mut b = k.bytes();
    matches!(b.next(), Some(c) if c == b'_' || c.is_ascii_alphabetic()) && b.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

/// The env as a file `sh` sources: `export K='v'` lines, values single-quoted.
pub fn env_file(env: &BTreeMap<String, String>) -> anyhow::Result<String> {
    let mut out = String::new();
    for (k, v) in env {
        ensure!(valid_name(k), "{k:?} isn't an environment variable name");
        ensure!(!v.contains('\0'), "{k} holds a NUL byte");
        out.push_str(&format!("export {k}='{}'\n", v.replace('\'', "'\\''")));
    }
    Ok(out)
}

fn append(b: &mut tar::Builder<impl Write>, path: &str, kind: tar::EntryType, mode: u32, data: &[u8]) -> io::Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_mode(mode);
    h.set_size(data.len() as u64);
    h.set_mtime(0);
    b.append_data(&mut h, path, data)
}

/// Pack `env` and the tree at `tree` (if any) into `out`. The tree is walked with
/// `symlink_metadata` and never followed: a symlink goes in as a symlink, whatever it points at.
pub fn pack(out: impl Write, env: &BTreeMap<String, String>, tree: Option<&Path>, limits: Limits) -> anyhow::Result<()> {
    pack_as(out, &env_file(env)?, tree, limits, false).map(drop)
}

/// Pack the files a build left at `tree`, and nothing else: no env (the entry is empty), each
/// file's time kept (a tool that compares them at the next start finds them as the build left
/// them). The bytes of the files packed.
pub fn pack_files(out: impl Write, tree: &Path, limits: Limits) -> anyhow::Result<u64> {
    pack_as(out, "", Some(tree), limits, true)
}

fn pack_as(out: impl Write, env: &str, tree: Option<&Path>, limits: Limits, times: bool) -> anyhow::Result<u64> {
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.follow_symlinks(false);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, env.as_bytes())?;
    let mut budget = Budget::new(limits);
    if let Some(root) = tree {
        pack_dir(&mut b, root, Path::new(""), &mut budget, times)?;
    }
    b.into_inner()?.finish()?.flush()?;
    Ok(budget.bytes)
}

/// A file's time as a bundle carries it: seconds since 1970, 0 for none (or one before then).
fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

fn pack_dir(b: &mut tar::Builder<impl Write>, root: &Path, rel: &Path, budget: &mut Budget, times: bool) -> anyhow::Result<()> {
    let mut names: Vec<_> = fs::read_dir(root.join(rel))?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>()?;
    names.sort();
    for name in names {
        let rel = rel.join(&name);
        let path = root.join(&rel);
        let meta = fs::symlink_metadata(&path)?;
        // `/` between names on every platform (Windows' paths use `\\`).
        let names: Vec<&str> = rel.iter().map(|n| n.to_str().with_context(|| format!("{} isn't UTF-8", rel.display()))).collect::<anyhow::Result<_>>()?;
        let tar_path = format!("{TREE}{}", names.join("/"));
        budget.entry()?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_mode(0o777);
            h.set_size(0);
            b.append_link(&mut h, &tar_path, &target)?;
        } else if meta.is_dir() {
            append(b, &tar_path, tar::EntryType::Directory, 0o755, b"")?;
            pack_dir(b, root, &rel, budget, times)?;
        } else if meta.is_file() {
            budget.bytes(meta.len())?;
            let mode = if executable(&meta) { 0o755 } else { 0o644 };
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_mode(mode);
            h.set_size(meta.len());
            h.set_mtime(if times { mtime(&meta) } else { 0 });
            // Read through what was opened: a file that grows meanwhile can't overrun its header.
            let f = fs::File::open(&path).with_context(|| format!("reading {}", rel.display()))?;
            b.append_data(&mut h, &tar_path, f.take(meta.len()))?;
        }
        // Anything else (a socket, a device) isn't part of a tree.
    }
    Ok(())
}

struct Budget {
    limits: Limits,
    bytes: u64,
    entries: u64,
}

impl Budget {
    fn new(limits: Limits) -> Budget {
        Budget { limits, bytes: 0, entries: 0 }
    }

    fn entry(&mut self) -> anyhow::Result<()> {
        self.entries += 1;
        ensure!(self.entries <= self.limits.max_entries, "the tree has more than {} entries", self.limits.max_entries);
        Ok(())
    }

    fn bytes(&mut self, n: u64) -> anyhow::Result<()> {
        ensure!(n <= self.limits.max_file_bytes, "a file is larger than {} MiB", self.limits.max_file_bytes >> 20);
        self.bytes += n;
        ensure!(self.bytes <= self.limits.max_bytes, "the files are larger than {} MiB", self.limits.max_bytes >> 20);
        Ok(())
    }
}

/// What [`unpack`] wrote.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unpacked {
    pub files: u64,
    pub bytes: u64,
}

/// Unpack a bundle: the tree into `tree` (which must exist and be empty) and the env file to
/// `env_out`. Fails on the first entry that breaks a rule, leaving what it wrote so far (the
/// task fails, and its storage goes with it).
pub fn unpack(input: impl Read, tree: &Path, env_out: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, tree, Some(env_out), limits)
}

/// Unpack a kept build's files ([`pack_files`]) into `tree` (which must exist and be empty), by
/// the same rules. A bundle that carries an env isn't one: refused, so nothing a build's bundle
/// holds ever becomes a start's environment.
pub fn unpack_files(input: impl Read, tree: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, tree, None, limits)
}

fn unpack_as(input: impl Read, tree: &Path, env_out: Option<&Path>, limits: Limits) -> anyhow::Result<Unpacked> {
    ensure!(fs::read_dir(tree).with_context(|| format!("opening {}", tree.display()))?.next().is_none(), "{} isn't empty", tree.display());
    let mut a = tar::Archive::new(flate2::read::GzDecoder::new(input));
    let mut budget = Budget::new(limits);
    let mut out = Unpacked::default();
    let mut first = true;
    let mut env_seen = false;
    // A GNU long name (`L`) or link target (`K`) for the entry that follows.
    let (mut long_name, mut long_link): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    for entry in a.entries()?.raw(true) {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let size = entry.header().entry_size()?;
        match kind {
            tar::EntryType::GNULongName | tar::EntryType::GNULongLink => {
                ensure!(size <= MAX_NAME_BYTES, "a name longer than {MAX_NAME_BYTES} bytes");
                let mut v = Vec::new();
                (&mut entry).take(MAX_NAME_BYTES).read_to_end(&mut v)?;
                while v.last() == Some(&0) {
                    v.pop();
                }
                let slot = if kind == tar::EntryType::GNULongName { &mut long_name } else { &mut long_link };
                ensure!(slot.replace(v).is_none(), "two long names for one entry");
                continue;
            }
            tar::EntryType::XHeader | tar::EntryType::XGlobalHeader => bail!("PAX entries aren't allowed in a bundle"),
            tar::EntryType::Directory | tar::EntryType::Symlink => ensure!(size == 0, "a directory or symlink with a body"),
            _ => {}
        }
        let raw = long_name.take().unwrap_or_else(|| entry.path_bytes().into_owned());
        let name = std::str::from_utf8(&raw).context("an entry's name isn't UTF-8")?.to_string();
        let link = long_link.take();
        if first {
            ensure!(name == VERSION && kind == tar::EntryType::Regular, "not a {VERSION} bundle (first entry {name:?})");
            first = false;
            continue;
        }
        if name == ENV {
            ensure!(!env_seen && kind == tar::EntryType::Regular, "a second env");
            env_seen = true;
            let mut text = Vec::new();
            (&mut entry).take(MAX_ENV_BYTES + 1).read_to_end(&mut text)?;
            ensure!(text.len() as u64 <= MAX_ENV_BYTES, "the env is larger than 1 MiB");
            match env_out {
                Some(to) => drop(write_new(to, &mut text.as_slice(), 0o644, u64::MAX, None)?),
                None => ensure!(text.is_empty(), "a build's files came with an env"),
            }
            continue;
        }
        let rel = name.strip_prefix(TREE).with_context(|| format!("{name:?} is outside the tree"))?;
        let rel = relative(rel)?;
        budget.entry()?;
        let dest = tree.join(&rel);
        parents(tree, &rel)?;
        match kind {
            tar::EntryType::Directory => fs::create_dir(&dest).with_context(|| format!("{}: already exists", rel.display()))?,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mode = if entry.header().mode()? & 0o111 != 0 { 0o755 } else { 0o644 };
                let room = limits.max_file_bytes.min(limits.max_bytes - budget.bytes);
                // A time the bundle carries (a kept build's) is the file's again.
                let at = Some(entry.header().mtime()?).filter(|s| *s > 0).and_then(|s| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(s)));
                let n = write_new(&dest, &mut entry, mode, room, at).with_context(|| rel.display().to_string())?;
                budget.bytes(n)?;
                out.files += 1;
                out.bytes += n;
            }
            tar::EntryType::Symlink => {
                let target = match link {
                    Some(l) => PathBuf::from(String::from_utf8(l).context("a symlink's target isn't UTF-8")?),
                    None => entry.link_name()?.with_context(|| format!("{}: a symlink without a target", rel.display()))?.into_owned(),
                };
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &dest).with_context(|| format!("{}: already exists", rel.display()))?;
                #[cfg(not(unix))]
                bail!("{}: a symlink ({}), which this platform's bundles don't unpack", rel.display(), target.display());
            }
            other => bail!("{}: {other:?} entries aren't allowed in a tree", rel.display()),
        }
    }
    ensure!(long_name.is_none() && long_link.is_none(), "a long name with no entry after it");
    ensure!(!first, "an empty bundle");
    ensure!(env_seen, "the bundle has no env");
    Ok(out)
}

/// A tree path made only of normal components.
fn relative(p: &str) -> anyhow::Result<PathBuf> {
    let p = p.trim_end_matches('/');
    ensure!(!p.is_empty() && !p.contains('\0'), "an empty or NUL path");
    let path = Path::new(p);
    for c in path.components() {
        ensure!(matches!(c, Component::Normal(_)), "{p:?}: only plain relative paths are allowed");
    }
    Ok(path.to_path_buf())
}

/// Every parent of `rel` under `root` is a real directory (made if missing): never a symlink, so
/// nothing is written through one, wherever it points.
fn parents(root: &Path, rel: &Path) -> anyhow::Result<()> {
    let mut at = root.to_path_buf();
    let n = rel.components().count();
    for c in rel.components().take(n.saturating_sub(1)) {
        at.push(c);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => bail!("{}: goes through something that isn't a directory", rel.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&at)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Write a new file (`O_EXCL`, so neither an existing file nor a symlink is ever opened), at most
/// `room` bytes, last changed `at` when the bundle says.
fn write_new(path: &Path, r: &mut impl Read, mode: u32, room: u64, at: Option<std::time::SystemTime>) -> anyhow::Result<u64> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode);
    let mut f = o.open(path).context("already exists")?;
    let n = io::copy(&mut r.take(room.saturating_add(1)), &mut f)?;
    ensure!(n <= room, "larger than allowed");
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    #[cfg(not(unix))]
    let _ = mode;
    if let Some(at) = at {
        f.set_modified(at)?;
    }
    Ok(n)
}

/// The most one PUT to S3 takes (5 GiB): what a build's bundle is at most, packed.
pub const MAX_PUT: u64 = 5 << 30;

/// What a build's files may hold: `max` bytes in all, in files of any size (the whole is what's
/// bounded, and what a refusal names).
pub fn files_limits(max: u64) -> Limits {
    Limits { max_bytes: max, max_file_bytes: u64::MAX, ..Limits::default() }
}

/// How rolld asks a build's task for the build's files (docs/cloud/README.md, "Isolated work"):
/// one line each way on the port nodes reach a task on, once the build's process has ended.
/// rolld sends where to put them (a presigned URL made then, so it never has to outlive a
/// build, and is never in a `RunTask` request); the task's `guard` packs the working directory,
/// uploads it in one PUT, and answers.
pub mod handoff {
    use super::{Limits, MAX_PUT, pack_files};
    use anyhow::{Context, bail};
    use std::path::Path;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    /// The longest line either side reads (a presigned URL is under 2 KiB).
    pub const MAX_LINE: u64 = 16 << 10;

    /// rolld's line: upload the files to `url`.
    pub fn ask(url: &str) -> String {
        format!("put {url}\n")
    }

    /// The URL rolld's line names.
    pub fn asked(line: &str) -> Option<&str> {
        line.strip_suffix('\n')?.trim_end_matches('\r').strip_prefix("put ").filter(|u| !u.is_empty() && !u.contains(char::is_whitespace))
    }

    /// The task's answer: the bytes of the files it kept, or why it kept none (one line).
    pub fn answer(r: &Result<u64, String>) -> String {
        match r {
            Ok(bytes) => format!("ok {bytes}\n"),
            Err(why) => format!("no {}\n", why.replace(['\r', '\n'], " ")),
        }
    }

    /// What the task answered.
    pub fn answered(line: &str) -> Result<u64, String> {
        let odd = || format!("the build's task answered {:?}", line.chars().take(200).collect::<String>());
        match line.strip_suffix('\n').map(|l| l.trim_end_matches('\r')).and_then(|l| l.split_once(' ')) {
            Some(("ok", n)) => n.parse().map_err(|_| odd()),
            Some(("no", why)) => Err(why.to_string()),
            _ => Err(odd()),
        }
    }

    /// The task's side: wait on `l` until `by` for rolld's line, pack `tree` into `stage` (at most
    /// `limits`), PUT it where the line says, and answer. The first connection that asks is the
    /// one answered; one that sends anything else is dropped. The bytes of the files kept.
    pub async fn serve(l: &tokio::net::TcpListener, tree: &Path, stage: &Path, limits: Limits, by: tokio::time::Instant) -> anyhow::Result<u64> {
        let (mut conn, url) = loop {
            let (conn, _) = match tokio::time::timeout_at(by, l.accept()).await {
                Ok(c) => c?,
                Err(_) => bail!("the build's deadline passed before its files were asked for"),
            };
            let mut conn = tokio::io::BufReader::new(conn);
            let mut line = String::new();
            let read = tokio::time::timeout(Duration::from_secs(30), (&mut conn).take(MAX_LINE).read_line(&mut line)).await;
            if let (Ok(Ok(_)), Some(url)) = (read, asked(&line)) {
                break (conn.into_inner(), url.to_string());
            }
        };
        let kept = keep(tree, stage, &url, limits).await.map_err(|e| format!("{e:#}"));
        let _ = std::fs::remove_file(stage);
        conn.write_all(answer(&kept).as_bytes()).await?;
        conn.shutdown().await?;
        kept.map_err(|why| anyhow::anyhow!("keeping the build's files: {why}"))
    }

    /// Pack `tree` into `stage` and PUT it to `url`: the bytes of the files packed.
    async fn keep(tree: &Path, stage: &Path, url: &str, limits: Limits) -> anyhow::Result<u64> {
        let (t, s) = (tree.to_path_buf(), stage.to_path_buf());
        let bytes = tokio::task::spawn_blocking(move || -> anyhow::Result<u64> {
            let out = std::io::BufWriter::new(std::fs::File::create(&s).with_context(|| format!("making {}", s.display()))?);
            pack_files(out, &t, limits)
        })
        .await??;
        let size = tokio::fs::metadata(stage).await?.len();
        if size > MAX_PUT {
            bail!("packed, the files are larger than {} GiB", MAX_PUT >> 30);
        }
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(900)).redirect(reqwest::redirect::Policy::none()).build()?;
        let mut last = None;
        for attempt in 0..5u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 << attempt)).await;
            }
            let body = reqwest::Body::from(tokio::fs::File::open(stage).await?);
            match client.put(url).header(reqwest::header::CONTENT_LENGTH, size).body(body).send().await.and_then(reqwest::Response::error_for_status) {
                Ok(_) => return Ok(bytes),
                // The URL holds a signature: never in what's printed or answered.
                Err(e) => last = Some(e.without_url()),
            }
        }
        Err(anyhow::Error::from(last.expect("tried")).context("uploading them"))
    }
}

/// Whether anyone may run the file.
#[cfg(unix)]
fn executable(meta: &fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0
}

/// Windows has no such bit.
#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn env() -> BTreeMap<String, String> {
        [("A".to_string(), "it's \"quoted\" $HOME".to_string()), ("ROLL_REPO".into(), "acme/web".into())].into()
    }

    #[test]
    fn a_tree_round_trips_with_its_env_and_symlinks() {
        let src = tempfile::tempdir().unwrap();
        fs::create_dir_all(src.path().join("a/b")).unwrap();
        fs::write(src.path().join("a/b/c.txt"), "hello").unwrap();
        fs::write(src.path().join("run.sh"), "#!/bin/sh").unwrap();
        fs::set_permissions(src.path().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", src.path().join("out")).unwrap();
        // Names and link targets past tar's 100 bytes travel as GNU long names.
        let deep = format!("{}/f", "d".repeat(150));
        fs::create_dir(src.path().join("d".repeat(150))).unwrap();
        fs::write(src.path().join(&deep), "deep").unwrap();
        let far = format!("/{}", "t".repeat(200));
        std::os::unix::fs::symlink(&far, src.path().join("far")).unwrap();
        let mut buf = Vec::new();
        pack(&mut buf, &env(), Some(src.path()), Limits::default()).unwrap();
        let dst = tempfile::tempdir().unwrap();
        let tree = dst.path().join("w");
        fs::create_dir(&tree).unwrap();
        let got = unpack(buf.as_slice(), &tree, &dst.path().join("env"), Limits::default()).unwrap();
        assert_eq!(got, Unpacked { files: 3, bytes: 18 });
        assert_eq!(fs::read_to_string(tree.join(&deep)).unwrap(), "deep");
        assert_eq!(fs::read_link(tree.join("far")).unwrap(), Path::new(&far));
        assert_eq!(fs::read_to_string(tree.join("a/b/c.txt")).unwrap(), "hello");
        assert_eq!(fs::metadata(tree.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_link(tree.join("out")).unwrap(), Path::new("/etc/passwd"));
        let e = fs::read_to_string(dst.path().join("env")).unwrap();
        assert_eq!(e, "export A='it'\\''s \"quoted\" $HOME'\nexport ROLL_REPO='acme/web'\n");
        // sh reads back exactly what went in.
        let out = std::process::Command::new("sh").arg("-c").arg(format!(". {}; printf %s \"$A\"", dst.path().join("env").display())).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "it's \"quoted\" $HOME");
        assert!(env_file(&[("1X".to_string(), String::new())].into()).is_err());
    }

    #[test]
    fn a_builds_files_keep_their_times_and_carry_no_env() {
        let src = tempfile::tempdir().unwrap();
        fs::create_dir(src.path().join("dist")).unwrap();
        fs::write(src.path().join("dist/app.js"), "built").unwrap();
        let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::File::options().write(true).open(src.path().join("dist/app.js")).unwrap().set_modified(then).unwrap();
        let mut buf = Vec::new();
        assert_eq!(pack_files(&mut buf, src.path(), Limits::default()).unwrap(), 5);
        let dst = tempfile::tempdir().unwrap();
        assert_eq!(unpack_files(buf.as_slice(), dst.path(), Limits::default()).unwrap(), Unpacked { files: 1, bytes: 5 });
        assert_eq!(fs::metadata(dst.path().join("dist/app.js")).unwrap().modified().unwrap(), then);
        // A bundle with an env is a run's, never a build's files; a build's over its size is refused.
        let mut run = Vec::new();
        pack(&mut run, &env(), Some(src.path()), Limits::default()).unwrap();
        let other = tempfile::tempdir().unwrap();
        assert!(unpack_files(run.as_slice(), other.path(), Limits::default()).unwrap_err().to_string().contains("came with an env"));
        let small = Limits { max_bytes: 4, ..Limits::default() };
        assert!(pack_files(Vec::new(), src.path(), small).unwrap_err().to_string().contains("larger than"));
        assert_eq!(handoff::asked(&handoff::ask("https://s3/x?sig=1")), Some("https://s3/x?sig=1"));
        assert_eq!(handoff::asked("put https://s3/x"), None, "a line cut short asks for nothing");
        assert_eq!(handoff::answered(&handoff::answer(&Err("too\nbig".into()))), Err("too big".into()));
        assert_eq!(handoff::answered(&handoff::answer(&Ok(5))), Ok(5));
    }
}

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
//! comes in its own bundle), and each file's time, which a tree's has none of. A start's own
//! bundle says where they are (`build`: a presigned URL and the most they may hold) in place of a
//! tree; a reader that doesn't know the entry refuses the bundle, so nothing starts in an empty
//! working directory.
//!
//! A repo's package cache (docs/previews.md, "On the fleet") travels the same way too, and is as
//! hostile: a build's bundle says where the repo's last one is (`cache`), `fetch` unpacks it
//! where the package managers look ([`cache::restore`]), and the build's guard packs what a
//! green build left there ([`cache::save`]). It's only ever a saving: a cache that can't be
//! restored is an empty one, and one that can't be saved leaves the build as it was.
//!
//! Packing reads a tree that customer code may still be writing (a preview's working
//! directory), so on Unix it never resolves a path twice: every directory and file is opened
//! from its parent's handle without following a link, and it's the handle that's checked and
//! read. Something swapped for a link meanwhile fails the pack instead of being followed.

use anyhow::{Context, bail, ensure};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// The first entry of every bundle.
pub const VERSION: &str = "roll-bundle-1";
/// The env file inside the bundle, and the name `fetch` writes it under.
pub const ENV: &str = "env";
/// Where the tree comes from when it isn't in the bundle ([`BuildFiles`]).
const BUILD: &str = "build";
/// Where the repo's package cache is, for a build to start with ([`CacheFiles`]).
const CACHE: &str = "cache";
const TREE: &str = "tree/";
/// The paths a difference takes away ([`pack_delta`]), each ended by a NUL.
const REMOVED: &str = "removed";
/// The most a `removed` entry holds.
const MAX_REMOVED_BYTES: u64 = 16 << 20;
const MAX_ENV_BYTES: u64 = 1 << 20;
/// The most a `build` or `cache` entry holds (a presigned URL is under 2 KiB).
const MAX_BUILD_BYTES: u64 = 16 << 10;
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
    pack_as(out, &env_file(env)?, None, tree, limits, false).map(drop)
}

/// [`pack`], for a build that starts with its repo's package cache: where that is travels in
/// the bundle, with the env, never in the request that starts the task.
pub fn pack_with_cache(out: impl Write, env: &BTreeMap<String, String>, tree: Option<&Path>, limits: Limits, cache: Option<&CacheFiles>) -> anyhow::Result<()> {
    pack_as(out, &env_file(env)?, cache, tree, limits, false).map(drop)
}

/// Pack the files a build left at `tree`, and nothing else: no env (the entry is empty), each
/// file's time kept (a tool that compares them at the next start finds them as the build left
/// them). The bytes of the files packed.
pub fn pack_files(out: impl Write, tree: &Path, limits: Limits) -> anyhow::Result<u64> {
    pack_as(out, "", None, Some(tree), limits, true)
}

/// A kept build's files, for a start to take its tree from: where they are (a presigned GET,
/// which opens them to whoever holds it) and the most they may hold unpacked.
#[derive(Clone, PartialEq, Eq)]
pub struct BuildFiles {
    pub url: String,
    pub max_bytes: u64,
}

impl std::fmt::Debug for BuildFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BuildFiles(…, at most {} bytes)", self.max_bytes)
    }
}

/// A repo's package cache, for a build to start with: where it is (a presigned GET, which opens
/// it to whoever holds it) and the most it may hold unpacked.
#[derive(Clone, PartialEq, Eq)]
pub struct CacheFiles {
    pub url: String,
    pub max_bytes: u64,
}

impl std::fmt::Debug for CacheFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CacheFiles(…, at most {} bytes)", self.max_bytes)
    }
}

/// A `build` or `cache` entry's text: the most the files may hold, and their URL.
fn located(max_bytes: u64, url: &str) -> anyhow::Result<String> {
    ensure!(!url.is_empty() && !url.contains(char::is_whitespace), "a kept file's URL holds no spaces");
    Ok(format!("{max_bytes}\n{url}\n"))
}

/// Read one back: `(max_bytes, url)`.
fn locate(entry: &mut impl Read, what: &str) -> anyhow::Result<(u64, String)> {
    let mut text = String::new();
    entry.take(MAX_BUILD_BYTES + 1).read_to_string(&mut text).with_context(|| format!("where {what} are"))?;
    let at = text.strip_suffix('\n').and_then(|t| t.split_once('\n')).and_then(|(max, url)| Some((max.parse().ok()?, url.to_string())));
    at.filter(|(_, url)| text.len() as u64 <= MAX_BUILD_BYTES && !url.is_empty() && !url.contains(char::is_whitespace)).with_context(|| format!("the bundle doesn't say where {what} are"))
}

/// Pack a start's bundle whose tree is a kept build's: `env`, and where the build's files are.
/// The URL travels here, with the env, never in the request that starts the task.
pub fn pack_from_build(out: impl Write, env: &BTreeMap<String, String>, from: &BuildFiles) -> anyhow::Result<()> {
    let at = located(from.max_bytes, &from.url)?;
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, env_file(env)?.as_bytes())?;
    append(&mut b, BUILD, tar::EntryType::Regular, 0o600, at.as_bytes())?;
    b.into_inner()?.finish()?.flush()?;
    Ok(())
}

fn pack_as(out: impl Write, env: &str, cache: Option<&CacheFiles>, tree: Option<&Path>, limits: Limits, times: bool) -> anyhow::Result<u64> {
    let cache = cache.map(|c| located(c.max_bytes, &c.url)).transpose()?;
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.follow_symlinks(false);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, env.as_bytes())?;
    if let Some(at) = cache {
        append(&mut b, CACHE, tar::EntryType::Regular, 0o600, at.as_bytes())?;
    }
    let mut budget = Budget::new(limits);
    if let Some(root) = tree {
        #[cfg(unix)]
        walk::tree(&mut b, root, &mut budget, times)?;
        #[cfg(not(unix))]
        pack_dir(&mut b, root, Path::new(""), &mut budget, times)?;
    }
    b.into_inner()?.finish()?.flush()?;
    Ok(budget.bytes)
}

/// A regular file's header: only the executable bit of its mode, its time when `times`.
fn file_header(meta: &fs::Metadata, times: bool) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_mode(if executable(meta) { 0o755 } else { 0o644 });
    h.set_size(meta.len());
    h.set_mtime(if times { mtime(meta) } else { 0 });
    h
}

fn link_header() -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_mode(0o777);
    h.set_size(0);
    h
}

/// The walk on Unix: handles all the way down, nothing followed.
#[cfg(unix)]
mod walk {
    use super::{Budget, TREE, append, file_header, link_header};
    use anyhow::{Context, ensure};
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub(super) fn tree(b: &mut tar::Builder<impl Write>, root: &Path, budget: &mut Budget, times: bool) -> anyhow::Result<()> {
        // The root is roll's own path (a leased work tree, a task's volume): opened as given.
        let fd = rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).with_context(|| format!("opening {}", root.display()))?;
        dir(b, fd.as_fd(), "", budget, times)
    }

    /// The bytes of the files under `root`, by the same handles and with nothing read: at most
    /// `max_entries` names looked at.
    pub(super) fn bytes(root: &Path, max_entries: u64) -> anyhow::Result<u64> {
        let fd = rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).with_context(|| format!("opening {}", root.display()))?;
        let (mut bytes, mut left) = (0u64, max_entries);
        measure(fd.as_fd(), &mut bytes, &mut left, max_entries)?;
        Ok(bytes)
    }

    fn measure(at: BorrowedFd<'_>, bytes: &mut u64, left: &mut u64, max_entries: u64) -> anyhow::Result<()> {
        for e in Dir::read_from(at).context("reading a folder")? {
            let e = e.context("reading a folder")?;
            let name = e.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            *left = left.checked_sub(1).with_context(|| format!("the tree has more than {max_entries} entries"))?;
            let st = rustix::fs::statat(at, name, AtFlags::SYMLINK_NOFOLLOW).with_context(|| format!("reading {}", name.to_string_lossy()))?;
            match FileType::from_raw_mode(st.st_mode as _) {
                FileType::Directory => {
                    let sub = rustix::fs::openat(at, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).with_context(|| format!("reading {}", name.to_string_lossy()))?;
                    measure(sub.as_fd(), bytes, left, max_entries)?;
                }
                FileType::RegularFile => *bytes = bytes.saturating_add(st.st_size.max(0) as u64),
                _ => {}
            }
        }
        Ok(())
    }

    fn dir(b: &mut tar::Builder<impl Write>, at: BorrowedFd<'_>, rel: &str, budget: &mut Budget, times: bool) -> anyhow::Result<()> {
        let here = if rel.is_empty() { "." } else { rel };
        let mut names = Vec::new();
        for e in Dir::read_from(at).with_context(|| format!("reading {here}"))? {
            let e = e.with_context(|| format!("reading {here}"))?;
            if !matches!(e.file_name().to_bytes(), b"." | b"..") {
                names.push(e.file_name().to_owned());
            }
        }
        names.sort();
        for name in names {
            let rel = match (name.to_str(), rel.is_empty()) {
                (Ok(n), true) => n.to_string(),
                (Ok(n), false) => format!("{rel}/{n}"),
                (Err(_), _) => anyhow::bail!("{here}/{} isn't UTF-8", name.to_string_lossy()),
            };
            let tar_path = format!("{TREE}{rel}");
            let st = rustix::fs::statat(at, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW).with_context(|| format!("reading {rel}"))?;
            budget.entry()?;
            match FileType::from_raw_mode(st.st_mode as _) {
                FileType::Symlink => {
                    let target = rustix::fs::readlinkat(at, name.as_c_str(), Vec::new()).with_context(|| format!("reading {rel}"))?;
                    b.append_link(&mut link_header(), &tar_path, std::ffi::OsStr::from_bytes(target.as_bytes()))?;
                }
                FileType::Directory => {
                    // One swapped for a link since it was looked at is refused, not entered.
                    let sub = rustix::fs::openat(at, name.as_c_str(), OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).with_context(|| format!("reading {rel}"))?;
                    append(b, &tar_path, tar::EntryType::Directory, 0o755, b"")?;
                    dir(b, sub.as_fd(), &rel, budget, times)?;
                }
                FileType::RegularFile => {
                    // Never through a link, never waiting on a pipe put in its place: what was
                    // opened is what's checked and read.
                    let fd = rustix::fs::openat(at, name.as_c_str(), OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()).with_context(|| format!("reading {rel}"))?;
                    let f = std::fs::File::from(fd);
                    let meta = f.metadata().with_context(|| format!("reading {rel}"))?;
                    ensure!(meta.is_file(), "{rel} changed into something that isn't a file while it was read");
                    budget.bytes(meta.len())?;
                    // A file that grows meanwhile can't overrun its header.
                    b.append_data(&mut file_header(&meta, times), &tar_path, f.take(meta.len())).with_context(|| format!("reading {rel}"))?;
                }
                // Anything else (a socket, a device) isn't part of a tree.
                _ => {}
            }
        }
        Ok(())
    }
}

/// A file's time as a bundle carries it: seconds since 1970, 0 for none (or one before then).
fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// The walk where there are no handles to walk by (Windows, where `roll` packs a person's own
/// tree): by path, links never followed.
#[cfg(not(unix))]
fn pack_dir(b: &mut tar::Builder<impl Write>, root: &Path, rel: &Path, budget: &mut Budget, times: bool) -> anyhow::Result<()> {
    let here = || if rel.as_os_str().is_empty() { ".".to_string() } else { rel.display().to_string() };
    let mut names: Vec<_> = fs::read_dir(root.join(rel)).with_context(|| format!("reading {}", here()))?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>().with_context(|| format!("reading {}", here()))?;
    names.sort();
    for name in names {
        let rel = rel.join(&name);
        let path = root.join(&rel);
        let meta = fs::symlink_metadata(&path).with_context(|| format!("reading {}", rel.display()))?;
        // `/` between names on every platform (Windows' paths use `\\`).
        let names: Vec<&str> = rel.iter().map(|n| n.to_str().with_context(|| format!("{} isn't UTF-8", rel.display()))).collect::<anyhow::Result<_>>()?;
        let tar_path = format!("{TREE}{}", names.join("/"));
        budget.entry()?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).with_context(|| format!("reading {}", rel.display()))?;
            b.append_link(&mut link_header(), &tar_path, &target)?;
        } else if meta.is_dir() {
            append(b, &tar_path, tar::EntryType::Directory, 0o755, b"")?;
            pack_dir(b, root, &rel, budget, times)?;
        } else if meta.is_file() {
            budget.bytes(meta.len())?;
            // Read through what was opened: a file that grows meanwhile can't overrun its header.
            let f = fs::File::open(&path).with_context(|| format!("reading {}", rel.display()))?;
            b.append_data(&mut file_header(&meta, times), &tar_path, f.take(meta.len())).with_context(|| format!("reading {}", rel.display()))?;
        }
        // Anything else (a socket, a device) isn't part of a tree.
    }
    Ok(())
}

/// What a [`pack_delta`] puts at a path.
pub enum Put<'a> {
    File { data: &'a [u8], executable: bool },
    Link(&'a str),
    /// An empty directory (a submodule's place).
    Dir,
}

/// Pack the difference between two trees: the paths to take away first (deleted, or becoming
/// another kind of thing), then what to put. Read by [`apply_delta`] only: any other reader
/// refuses the bundle, so half a tree never passes for one.
pub fn pack_delta<'a>(out: impl Write, removed: impl IntoIterator<Item = &'a str>, put: impl IntoIterator<Item = (&'a str, Put<'a>)>) -> anyhow::Result<()> {
    let mut gone = Vec::new();
    for p in removed {
        relative(p)?;
        gone.extend_from_slice(p.as_bytes());
        gone.push(0);
    }
    ensure!(gone.len() as u64 <= MAX_REMOVED_BYTES, "too many paths removed for one difference");
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, b"")?;
    append(&mut b, REMOVED, tar::EntryType::Regular, 0o600, &gone)?;
    for (path, put) in put {
        let at = format!("{TREE}{path}");
        match put {
            Put::File { data, executable } => append(&mut b, &at, tar::EntryType::Regular, if executable { 0o755 } else { 0o644 }, data)?,
            Put::Link(target) => b.append_link(&mut link_header(), &at, target)?,
            Put::Dir => append(&mut b, &at, tar::EntryType::Directory, 0o755, b"")?,
        }
    }
    b.into_inner()?.finish()?.flush()?;
    Ok(())
}

/// Bring `tree`, which holds exactly the tree a [`pack_delta`] was made from, to the one it was
/// made to. What's replaced is removed and made anew, never written through: a file of `tree`
/// that is a hard link of another copy's ([`link_tree`]) leaves that copy as it was. On an error
/// `tree` is in an unknown state.
pub fn apply_delta(input: impl Read, tree: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, tree, Reading { env_out: None, run: false, open: false, over: true }, limits).map(|r| r.tree)
}

/// A second copy of the tree at `from`, at `to` (made here), its files hard links of the first's:
/// no bytes copied. Neither copy may be written to in place.
pub fn link_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    fs::create_dir(to).with_context(|| format!("making {}", to.display()))?;
    for e in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let e = e?;
        let (kind, dest) = (e.file_type()?, to.join(e.file_name()));
        if kind.is_dir() {
            link_tree(&e.path(), &dest)?;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(e.path())?, &dest)?;
        } else {
            fs::hard_link(e.path(), &dest).with_context(|| format!("linking {}", dest.display()))?;
        }
    }
    Ok(())
}

/// Take `rel` away from `root` (it must be there), and every directory that leaves empty.
fn take_away(root: &Path, rel: &str) -> anyhow::Result<()> {
    let rel = relative(rel)?;
    parents(root, &rel)?;
    let at = root.join(&rel);
    let meta = fs::symlink_metadata(&at).with_context(|| format!("removing {}", rel.display()))?;
    // A directory goes only when it's empty: it was a submodule's place.
    if meta.is_dir() { fs::remove_dir(&at) } else { fs::remove_file(&at) }.with_context(|| format!("removing {}", rel.display()))?;
    let mut up = rel.parent();
    while let Some(p) = up.filter(|p| !p.as_os_str().is_empty()) {
        if fs::remove_dir(root.join(p)).is_err() {
            break;
        }
        up = p.parent();
    }
    Ok(())
}

/// The bytes of the files under `tree`, with nothing read (links never followed), looking at
/// no more than `max_entries` names: what [`pack_files`] of it would count, without packing it.
#[cfg(unix)]
pub fn tree_bytes(tree: &Path, max_entries: u64) -> anyhow::Result<u64> {
    walk::bytes(tree, max_entries)
}

/// The same where there are no handles to walk by: by path.
#[cfg(not(unix))]
pub fn tree_bytes(tree: &Path, max_entries: u64) -> anyhow::Result<u64> {
    fn measure(dir: &Path, bytes: &mut u64, left: &mut u64, max_entries: u64) -> anyhow::Result<()> {
        for e in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            *left = left.checked_sub(1).with_context(|| format!("the tree has more than {max_entries} entries"))?;
            let meta = fs::symlink_metadata(e.path())?;
            if meta.is_dir() {
                measure(&e.path(), bytes, left, max_entries)?;
            } else if meta.is_file() {
                *bytes = bytes.saturating_add(meta.len());
            }
        }
        Ok(())
    }
    let (mut bytes, mut left) = (0u64, max_entries);
    measure(tree, &mut bytes, &mut left, max_entries)?;
    Ok(bytes)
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
    unpack_as(input, tree, Reading { env_out: Some(env_out), run: false, open: false, over: false }, limits).map(|r| r.tree)
}

/// What a run's bundle held beside its env ([`unpack_run`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Run {
    /// The tree it carried, as unpacked.
    pub tree: Unpacked,
    /// A kept build's files to fill the tree from, in place of one in the bundle.
    pub build: Option<BuildFiles>,
    /// The repo's package cache, for a build to start with.
    pub cache: Option<CacheFiles>,
}

/// How a bundle is read.
#[derive(Clone, Copy)]
struct Reading<'a> {
    /// Where its env goes; none for a bundle that must carry none (a build's files, a cache).
    env_out: Option<&'a Path>,
    /// A run's own bundle, from a reader that knows `build` and `cache` entries.
    run: bool,
    /// Every user may write what's unpacked (a cache: whoever the build runs as adds to it).
    open: bool,
    /// A difference ([`pack_delta`]), over the tree it was made from.
    over: bool,
}

/// Unpack a run's bundle as [`unpack`] does, for a reader that can take its tree from a kept
/// build: where the build's files are when the bundle names them ([`pack_from_build`]; it then
/// holds no tree, and the caller fills `tree` with [`unpack_files`]), and where the repo's
/// package cache is when it names one ([`pack_with_cache`]; the caller hands it to
/// [`cache::restore`]).
pub fn unpack_run(input: impl Read, tree: &Path, env_out: &Path, limits: Limits) -> anyhow::Result<Run> {
    unpack_as(input, tree, Reading { env_out: Some(env_out), run: true, open: false, over: false }, limits)
}

/// Unpack a kept build's files ([`pack_files`]) into `tree` (which must exist and be empty), by
/// the same rules. A bundle that carries an env isn't one: refused, so nothing a build's bundle
/// holds ever becomes a start's environment.
pub fn unpack_files(input: impl Read, tree: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, tree, Reading { env_out: None, run: false, open: false, over: false }, limits).map(|r| r.tree)
}

/// Unpack a repo's package cache ([`pack_files`] of one) into `dir` (which must exist and be
/// empty), by the same rules: a cache is what earlier builds' code left, as hostile as a tree.
/// What's unpacked is every user's to write: the next build adds to it as whoever its image
/// runs as, which isn't known when it's unpacked.
pub fn unpack_cache(input: impl Read, dir: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, dir, Reading { env_out: None, run: false, open: true, over: false }, limits).map(|r| r.tree)
}

fn unpack_as(input: impl Read, tree: &Path, how: Reading<'_>, limits: Limits) -> anyhow::Result<Run> {
    let Reading { env_out, run: takes_build, open, over } = how;
    ensure!(over || fs::read_dir(tree).with_context(|| format!("opening {}", tree.display()))?.next().is_none(), "{} isn't empty", tree.display());
    let mut a = tar::Archive::new(flate2::read::GzDecoder::new(input));
    let mut budget = Budget::new(limits);
    let mut out = Unpacked::default();
    let mut first = true;
    let mut env_seen = false;
    let mut build = None;
    let mut cache = None;
    let mut removed = false;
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
        if name == BUILD && takes_build {
            ensure!(build.is_none() && kind == tar::EntryType::Regular, "a second build");
            ensure!(budget.entries == 0, "a bundle with a tree and a build's files");
            let (max_bytes, url) = locate(&mut entry, "its build's files")?;
            build = Some(BuildFiles { url, max_bytes });
            continue;
        }
        if name == CACHE && takes_build {
            ensure!(cache.is_none() && kind == tar::EntryType::Regular, "a second cache");
            let (max_bytes, url) = locate(&mut entry, "its cache's files")?;
            cache = Some(CacheFiles { url, max_bytes });
            continue;
        }
        if name == REMOVED && over {
            ensure!(!removed && budget.entries == 0 && kind == tar::EntryType::Regular, "the paths to remove come once, before the tree");
            removed = true;
            let mut text = String::new();
            (&mut entry).take(MAX_REMOVED_BYTES + 1).read_to_string(&mut text).context("the paths to remove")?;
            ensure!(text.len() as u64 <= MAX_REMOVED_BYTES, "too many paths to remove");
            for path in text.split_terminator('\0') {
                take_away(tree, path)?;
            }
            continue;
        }
        let rel = name.strip_prefix(TREE).with_context(|| format!("{name:?} is outside the tree"))?;
        let rel = relative(rel)?;
        ensure!(build.is_none(), "a bundle with a tree and a build's files");
        budget.entry()?;
        let dest = tree.join(&rel);
        parents(tree, &rel)?;
        // A file or a link that's replaced goes first; a directory in its place fails below.
        if over && fs::symlink_metadata(&dest).is_ok_and(|m| !m.is_dir()) {
            fs::remove_file(&dest).with_context(|| format!("replacing {}", rel.display()))?;
        }
        match kind {
            tar::EntryType::Directory => {
                fs::create_dir(&dest).with_context(|| format!("{}: already exists", rel.display()))?;
                if open {
                    open_to_all(&dest)?;
                }
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mode = match (entry.header().mode()? & 0o111 != 0, open) {
                    (true, false) => 0o755,
                    (false, false) => 0o644,
                    (true, true) => 0o777,
                    (false, true) => 0o666,
                };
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
    ensure!(removed == over, "not a difference between two trees");
    Ok(Run { tree: out, build, cache })
}

/// Make a directory just made here every user's to write in (a cache's: [`Reading::open`]).
fn open_to_all(dir: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o777)).with_context(|| format!("opening {} to its users", dir.display()))?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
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

/// Download `url` into `to`, at most `max` bytes, trying five times. A refusal (4xx: the object
/// went, the URL expired) isn't tried again. The URL holds a signature: never in the error.
pub async fn download(client: &reqwest::Client, url: &str, to: &Path, max: u64) -> anyhow::Result<()> {
    let mut last = None;
    for attempt in 0..5u32 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(500 << attempt)).await;
        }
        match download_once(client, url, to, max).await {
            Ok(()) => return Ok(()),
            Err(e) if e.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status).is_some_and(|s| s.is_client_error()) => return Err(e),
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("tried"))
}

async fn download_once(client: &reqwest::Client, url: &str, to: &Path, max: u64) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut r = client.get(url).send().await.and_then(reqwest::Response::error_for_status).map_err(reqwest::Error::without_url)?;
    let mut f = tokio::fs::File::create(to).await?;
    let mut n = 0u64;
    while let Some(chunk) = r.chunk().await.map_err(reqwest::Error::without_url)? {
        n += chunk.len() as u64;
        if n > max {
            bail!("it's larger than {} MiB", max >> 20);
        }
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    Ok(())
}

/// A repo's package cache in a build's task (docs/previews.md, "On the fleet"): a folder of the
/// task's own where the package managers are pointed, filled by `fetch` from the repo's last one
/// before the build ([`restore`]) and packed by the build's guard after a green one, when rolld
/// asks ([`save`], through [`handoff`]).
///
/// It's only ever a saving, so nothing here fails a build: a cache that can't be restored is an
/// empty one, and one that isn't saved leaves the repo's last where it was.
pub mod cache {
    use super::{CacheFiles, Limits, MAX_PUT, files_limits, handoff::Refusal};
    use anyhow::Context;
    use std::path::{Path, PathBuf};

    /// A cache is saved again only when it holds at least this much more than the build started
    /// with: package managers write a little at every run (a log, a lock, a time), and a build
    /// that downloaded nothing shouldn't pay to pack and upload the same packages again.
    pub const GREW: u64 = 16 << 20;

    /// The cache in a build's task, as its guard is told of it.
    #[derive(Clone, Debug)]
    pub struct Dir {
        /// Where it is.
        pub dir: PathBuf,
        /// Where it's packed before it's uploaded.
        pub stage: PathBuf,
        /// Where `fetch` noted the bytes it started with, somewhere the build can't write.
        pub mark: PathBuf,
        /// The most it may hold, unpacked: past it, it isn't saved.
        pub max_bytes: u64,
    }

    /// What became of a cache its guard was asked to save.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kept {
        /// Packed and uploaded: the bytes of its files.
        Saved(u64),
        /// Left as it was: it holds nothing, or less than [`GREW`] more than it started with.
        Same(u64),
        /// It holds more than a cache may: not saved.
        Over(u64),
    }

    /// `fetch`'s side: open `dir` to every user (the build runs as whoever its image says, as
    /// Docker's cache volume is), fill it from `from` when the bundle named one, and note in
    /// `mark` the bytes it starts with. A cache that can't be restored (it went meanwhile, it
    /// holds more than it may, an entry breaks the tree's rules) is emptied and said so: the
    /// build goes on without one. The bytes it starts with.
    pub async fn restore(client: &reqwest::Client, from: Option<&CacheFiles>, dir: &Path, staging: &Path, mark: &Path) -> anyhow::Result<u64> {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        let mut bytes = 0;
        if let Some(from) = from {
            match fill(client, from, dir, staging).await {
                Ok(n) => bytes = n,
                Err(e) => {
                    eprintln!("roll-fetch: the cache wasn't restored (the build starts without one): {e:#}");
                    empty(dir)?;
                }
            }
            let _ = std::fs::remove_file(staging);
        }
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o1777)).with_context(|| format!("opening {} to the build", dir.display()))?;
        std::fs::write(mark, bytes.to_string()).with_context(|| format!("writing {}", mark.display()))?;
        Ok(bytes)
    }

    async fn fill(client: &reqwest::Client, from: &CacheFiles, dir: &Path, staging: &Path) -> anyhow::Result<u64> {
        super::download(client, &from.url, staging, MAX_PUT).await.context("downloading it")?;
        let (file, dir, limits) = (std::fs::File::open(staging)?, dir.to_path_buf(), files_limits(from.max_bytes));
        let n = tokio::task::spawn_blocking(move || super::unpack_cache(std::io::BufReader::new(file), &dir, limits)).await??;
        Ok(n.bytes)
    }

    /// Remove what a failed restore left in `dir` (never followed: it was written by the tree's
    /// rules, and removing a link removes the link).
    fn empty(dir: &Path) -> anyhow::Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            if e.file_type()?.is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) }.with_context(|| format!("emptying {}", dir.display()))?;
        }
        Ok(())
    }

    /// The guard's side: measure the cache, and pack and PUT it to `url` when it grew ([`GREW`])
    /// and fits. Never read past its size: it's measured by its files' sizes first, and packed
    /// under the same limit (a build's processes may still be writing).
    pub async fn save(c: &Dir, url: &str) -> Result<Kept, Refusal> {
        let had: u64 = std::fs::read_to_string(&c.mark).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let limits: Limits = files_limits(c.max_bytes);
        let dir = c.dir.clone();
        let now = match tokio::task::spawn_blocking(move || super::tree_bytes(&dir, limits.max_entries)).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(Refusal::Files(format!("{e:#}"))),
            Err(e) => return Err(Refusal::Other(format!("measuring it: {e}"))),
        };
        if now > c.max_bytes {
            return Ok(Kept::Over(now));
        }
        if now == 0 || (had > 0 && now < had.saturating_add(GREW)) {
            return Ok(Kept::Same(now));
        }
        let kept = super::handoff::keep(&c.dir, &c.stage, url, limits).await;
        let _ = std::fs::remove_file(&c.stage);
        kept.map(Kept::Saved)
    }
}

/// How rolld asks a build's task for the build's files (docs/cloud/README.md, "Isolated work"):
/// one line each way on the port nodes reach a task on, once the build's process has ended.
/// rolld sends where to put them (a presigned URL made then, so it never has to outlive a
/// build, and is never in a `RunTask` request) with the task's own token; the task's `guard`
/// packs the working directory, uploads it in one PUT, and answers.
///
/// The token is the guard's alone to check: random, made for one task, given on the guard's
/// command line. The build shares the task's network, so without it the build's own code could
/// send the line over loopback and have the guard upload wherever it said.
///
/// A second line on the same connection asks for the repo's package cache ([`cache`]), with the
/// same token and a URL of its own, once the build's files are kept. Only a guard told of a
/// cache answers it; rolld sends it only for a build of the repo's own code.
pub mod handoff {
    use super::{Limits, MAX_PUT, cache, pack_files};
    use anyhow::{Context, bail};
    use std::path::Path;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    /// The longest line either side reads (a presigned URL is under 2 KiB).
    pub const MAX_LINE: u64 = 16 << 10;

    /// Why a build's files weren't kept.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Refusal {
        /// The files themselves: more of them, or more bytes, than a build may leave, a name
        /// that isn't UTF-8, one that can't be read. The same build would be refused again.
        Files(String),
        /// Anything else (the upload): another try may do.
        Other(String),
    }

    impl Refusal {
        pub fn why(&self) -> &str {
            match self {
                Refusal::Files(w) | Refusal::Other(w) => w,
            }
        }
    }

    /// rolld's line: upload the files to `url`, said with the task's `token`.
    pub fn ask(token: &str, url: &str) -> String {
        format!("put {token} {url}\n")
    }

    /// rolld's second line: save the cache to `url`, said with the task's `token`.
    pub fn ask_cache(token: &str, url: &str) -> String {
        format!("cache {token} {url}\n")
    }

    /// The URL rolld's line names, when the line carries `token` (compared in constant time).
    pub fn asked<'a>(line: &'a str, token: &str) -> Option<&'a str> {
        said(line, "put ", token)
    }

    /// The URL rolld's second line names for the cache, by the same token.
    pub fn asked_cache<'a>(line: &'a str, token: &str) -> Option<&'a str> {
        said(line, "cache ", token)
    }

    fn said<'a>(line: &'a str, word: &str, token: &str) -> Option<&'a str> {
        let (given, url) = line.strip_suffix('\n')?.trim_end_matches('\r').strip_prefix(word)?.split_once(' ')?;
        // Each side's MAC of one message, compared by roll-crypto: no byte of the token is
        // learned from how long a wrong one took.
        const MSG: &[u8] = b"roll-fetch handoff";
        let same = !token.is_empty() && roll_crypto::hmac::sha256_verify(given.as_bytes(), MSG, &roll_crypto::hmac::sha256(token.as_bytes(), MSG));
        (same && !url.is_empty() && !url.contains(char::is_whitespace)).then_some(url)
    }

    /// The task's answer: the bytes of the files it kept, or why it kept none (one line).
    pub fn answer(r: &Result<u64, Refusal>) -> String {
        let line = |word: &str, why: &str| format!("{word} {}\n", why.replace(['\r', '\n'], " "));
        match r {
            Ok(bytes) => format!("ok {bytes}\n"),
            Err(Refusal::Files(why)) => line("cant", why),
            Err(Refusal::Other(why)) => line("no", why),
        }
    }

    /// What the task answered.
    pub fn answered(line: &str) -> Result<u64, Refusal> {
        let odd = || Refusal::Other(format!("the build's task answered {:?}", line.chars().take(200).collect::<String>()));
        match line.strip_suffix('\n').map(|l| l.trim_end_matches('\r')).and_then(|l| l.split_once(' ')) {
            Some(("ok", n)) => n.parse().map_err(|_| odd()),
            Some(("cant", why)) => Err(Refusal::Files(why.to_string())),
            Some(("no", why)) => Err(Refusal::Other(why.to_string())),
            _ => Err(odd()),
        }
    }

    /// The task's answer about its cache: what became of it, or why it wasn't saved (one line).
    pub fn answer_cache(r: &Result<cache::Kept, Refusal>) -> String {
        match r {
            Ok(cache::Kept::Saved(bytes)) => format!("ok {bytes}\n"),
            Ok(cache::Kept::Same(bytes)) => format!("same {bytes}\n"),
            Ok(cache::Kept::Over(bytes)) => format!("over {bytes}\n"),
            Err(r) => answer(&Err(r.clone())),
        }
    }

    /// What the task answered about its cache.
    pub fn answered_cache(line: &str) -> Result<cache::Kept, Refusal> {
        let word = line.strip_suffix('\n').map(|l| l.trim_end_matches('\r')).and_then(|l| l.split_once(' '));
        match word.and_then(|(w, n)| Some((w, n.parse::<u64>().ok()?))) {
            Some(("same", n)) => Ok(cache::Kept::Same(n)),
            Some(("over", n)) => Ok(cache::Kept::Over(n)),
            _ => answered(line).map(cache::Kept::Saved),
        }
    }

    /// How long a guard that kept the build's files waits to be asked for the cache: rolld asks
    /// as soon as it has seen the build's object, or hangs up.
    const CACHE_ASK: Duration = Duration::from_secs(60);

    /// The task's side: wait on `l` until `by` for rolld's line, pack `tree` into `stage` (at most
    /// `limits`), PUT it where the line says, and answer. Only a line with `token` is obeyed; a
    /// connection that sends anything else is dropped, and the wait goes on. The bytes of the
    /// files kept.
    ///
    /// With `cache` (a build of the repo's own code, where caches are kept), a second line on
    /// that connection may ask for it once the build's files are kept ([`cache::save`]); what
    /// becomes of it never changes what this returns.
    pub async fn serve(l: &tokio::net::TcpListener, token: &str, tree: &Path, stage: &Path, limits: Limits, cache: Option<&cache::Dir>, by: tokio::time::Instant) -> anyhow::Result<u64> {
        let (mut conn, url) = loop {
            let (conn, _) = match tokio::time::timeout_at(by, l.accept()).await {
                Ok(c) => c?,
                Err(_) => bail!("the build's deadline passed before its files were asked for"),
            };
            let mut conn = tokio::io::BufReader::new(conn);
            let mut line = String::new();
            let read = tokio::time::timeout(Duration::from_secs(30), (&mut conn).take(MAX_LINE).read_line(&mut line)).await;
            if let (Ok(Ok(_)), Some(url)) = (read, asked(&line, token)) {
                break (conn, url.to_string());
            }
        };
        let kept = keep(tree, stage, &url, limits).await;
        let _ = std::fs::remove_file(stage);
        conn.get_mut().write_all(answer(&kept).as_bytes()).await?;
        if let (Ok(_), Some(c)) = (&kept, cache) {
            let mut line = String::new();
            let read = tokio::time::timeout(CACHE_ASK, (&mut conn).take(MAX_LINE).read_line(&mut line)).await;
            if let (Ok(Ok(_)), Some(url)) = (read, asked_cache(&line, token)) {
                let saved = cache::save(c, url).await;
                // rolld may be gone by now: the cache is where it is either way.
                let _ = conn.get_mut().write_all(answer_cache(&saved).as_bytes()).await;
            }
        }
        conn.get_mut().shutdown().await?;
        kept.map_err(|r| anyhow::anyhow!("keeping the build's files: {}", r.why()))
    }

    /// Pack `tree` into `stage` and PUT it to `url`: the bytes of the files packed.
    pub(super) async fn keep(tree: &Path, stage: &Path, url: &str, limits: Limits) -> Result<u64, Refusal> {
        let (t, s) = (tree.to_path_buf(), stage.to_path_buf());
        let packed = tokio::task::spawn_blocking(move || -> anyhow::Result<u64> {
            let out = std::io::BufWriter::new(std::fs::File::create(&s).context("making room for the bundle")?);
            pack_files(out, &t, limits)
        })
        .await;
        let bytes = match packed {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => return Err(Refusal::Files(format!("{e:#}"))),
            Err(e) => return Err(Refusal::Other(format!("packing them: {e}"))),
        };
        match tokio::fs::metadata(stage).await {
            Ok(m) if m.len() > MAX_PUT => Err(Refusal::Files(format!("packed, the files are larger than {} GiB", MAX_PUT >> 30))),
            Ok(m) => put(stage, m.len(), url).await.map(|()| bytes).map_err(|e| Refusal::Other(format!("{e:#}"))),
            Err(e) => Err(Refusal::Other(format!("reading the bundle: {e}"))),
        }
    }

    /// One PUT of `stage`, tried again when it didn't get through. The key is written once
    /// (`If-None-Match: *`): a refusal (4xx) isn't tried again, and "it's there already" on a
    /// second try means the first one's answer was lost, so it's done.
    async fn put(stage: &Path, size: u64, url: &str) -> anyhow::Result<()> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(900)).redirect(reqwest::redirect::Policy::none()).build()?;
        let mut last = None;
        for attempt in 0..5u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 << attempt)).await;
            }
            let body = reqwest::Body::from(tokio::fs::File::open(stage).await?);
            let sent = client.put(url).header(reqwest::header::CONTENT_LENGTH, size).header(reqwest::header::IF_NONE_MATCH, "*").body(body).send().await;
            // The URL holds a signature: never in what's printed or answered.
            match sent.and_then(reqwest::Response::error_for_status).map_err(reqwest::Error::without_url) {
                Ok(_) => return Ok(()),
                Err(e) if e.status() == Some(reqwest::StatusCode::PRECONDITION_FAILED) && attempt > 0 => return Ok(()),
                Err(e) if e.status().is_some_and(|s| s.is_client_error()) => return Err(anyhow::Error::from(e).context("uploading them")),
                Err(e) => last = Some(e),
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
        // A file that can't be read fails the pack by its name (where the reader isn't root).
        let locked = src.path().join("dist/locked.bin");
        fs::write(&locked, "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&locked).is_err() {
            assert!(format!("{:#}", pack_files(Vec::new(), src.path(), Limits::default()).unwrap_err()).starts_with("reading dist/locked.bin: "));
        }
        // A start's bundle names a build's files in place of a tree; only a reader that takes
        // one reads it (another refuses the bundle: nothing starts in an empty directory).
        let from = BuildFiles { url: "https://s3/b?sig=1".into(), max_bytes: 9 };
        let mut start = Vec::new();
        pack_from_build(&mut start, &env(), &from).unwrap();
        let at = tempfile::tempdir().unwrap();
        for d in ["a", "b"] {
            fs::create_dir(at.path().join(d)).unwrap();
        }
        assert_eq!(unpack_run(start.as_slice(), &at.path().join("a"), &at.path().join("env-a"), Limits::default()).unwrap().build, Some(from));
        assert!(unpack(start.as_slice(), &at.path().join("b"), &at.path().join("env-b"), Limits::default()).unwrap_err().to_string().contains("outside the tree"));
        // The handoff: only the task's own token is obeyed, and a refusal says whose it is.
        let line = handoff::ask("t0ken", "https://s3/x?sig=1");
        assert_eq!(handoff::asked(&line, "t0ken"), Some("https://s3/x?sig=1"));
        assert_eq!((handoff::asked(&line, "other"), handoff::asked(&line, "")), (None, None));
        assert_eq!(handoff::asked("put t0ken https://s3/x", "t0ken"), None, "a line cut short asks for nothing");
        assert_eq!(handoff::answered(&handoff::answer(&Err(handoff::Refusal::Files("too\nbig".into())))), Err(handoff::Refusal::Files("too big".into())));
        assert_eq!(handoff::answered(&handoff::answer(&Err(handoff::Refusal::Other("503".into())))), Err(handoff::Refusal::Other("503".into())));
        assert_eq!(handoff::answered(&handoff::answer(&Ok(5))), Ok(5));
    }

    /// One answer to whoever connects to `l`: `status` and `body`.
    async fn answer_once(l: tokio::net::TcpListener, status: &str, body: Vec<u8>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut s, _) = l.accept().await.unwrap();
        let (mut head, mut b) = (Vec::new(), [0u8; 1024]);
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut b).await.unwrap();
            head.extend_from_slice(&b[..n]);
        }
        s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
        s.write_all(&body).await.unwrap();
    }

    /// A repo's package cache: named in a build's bundle beside its tree, restored as files any
    /// user of the build's may add to, an empty one when it can't be restored, and saved again
    /// only when it grew and fits, to whoever says the task's token.
    #[tokio::test]
    async fn a_cache_is_restored_open_to_the_build_and_saved_only_when_it_grew() {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("index.html"), "source").unwrap();
        // A build's bundle names the cache beside its tree; a reader that doesn't know the entry
        // refuses the bundle rather than build without saying.
        let from = CacheFiles { url: "https://s3/c?sig=1".into(), max_bytes: 64 };
        let mut bundle = Vec::new();
        pack_with_cache(&mut bundle, &env(), Some(src.path()), Limits::default(), Some(&from)).unwrap();
        let at = tempfile::tempdir().unwrap();
        for d in ["a", "b"] {
            fs::create_dir(at.path().join(d)).unwrap();
        }
        let run = unpack_run(bundle.as_slice(), &at.path().join("a"), &at.path().join("env-a"), Limits::default()).unwrap();
        assert_eq!((run.cache, run.build, run.tree.files), (Some(from), None, 1));
        assert!(unpack(bundle.as_slice(), &at.path().join("b"), &at.path().join("env-b"), Limits::default()).unwrap_err().to_string().contains("outside the tree"));

        // What a build left in its cache, as whoever it ran as: a private file, a tool.
        let left = tempfile::tempdir().unwrap();
        fs::create_dir_all(left.path().join("npm/_cacache")).unwrap();
        fs::write(left.path().join("npm/_cacache/pkg.tgz"), "packages").unwrap();
        fs::set_permissions(left.path().join("npm/_cacache/pkg.tgz"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(left.path().join("tool"), "#!/bin/sh").unwrap();
        fs::set_permissions(left.path().join("tool"), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(tree_bytes(left.path(), 10).unwrap(), 17);
        assert!(tree_bytes(left.path(), 3).unwrap_err().to_string().contains("more than 3 entries"));
        let mut packed = Vec::new();
        pack_files(&mut packed, left.path(), Limits::default()).unwrap();

        // Restored: the next build's user, whoever that is, reads and adds to all of it.
        let task = tempfile::tempdir().unwrap();
        let (dir, staging, mark) = (task.path().join("cache"), task.path().join("env.bundle"), task.path().join("cache.restored"));
        let client = reqwest::Client::new();
        let serve = async |status: &'static str, body: Vec<u8>| {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/cache.tgz?sig=s3cr3t", l.local_addr().unwrap());
            tokio::spawn(answer_once(l, status, body));
            CacheFiles { url, max_bytes: 1 << 20 }
        };
        let from = serve("200 OK", packed.clone()).await;
        assert_eq!(cache::restore(&client, Some(&from), &dir, &staging, &mark).await.unwrap(), 17);
        let mode = |p: &str| fs::symlink_metadata(dir.join(p)).unwrap().permissions().mode() & 0o7777;
        assert_eq!((mode(""), mode("npm"), mode("npm/_cacache/pkg.tgz"), mode("tool")), (0o1777, 0o777, 0o666, 0o777));
        assert_eq!((fs::read_to_string(dir.join("npm/_cacache/pkg.tgz")).unwrap().as_str(), fs::read_to_string(&mark).unwrap().as_str()), ("packages", "17"));
        assert!(!staging.exists());

        // One that went meanwhile, one past its size, one that isn't a cache's files (it carries
        // an env; a link then written through would be refused the same way): an empty cache,
        // and the build goes on.
        let mut hostile = Vec::new();
        pack(&mut hostile, &env(), Some(left.path()), Limits::default()).unwrap();
        for (status, body, max) in [("404 Not Found", Vec::new(), 1 << 20), ("200 OK", packed.clone(), 16), ("200 OK", hostile, 1 << 20)] {
            fs::remove_dir_all(&dir).unwrap();
            let from = CacheFiles { max_bytes: max, ..serve(status, body).await };
            assert_eq!(cache::restore(&client, Some(&from), &dir, &staging, &mark).await.unwrap(), 0, "{status} {max}");
            assert_eq!((fs::read_dir(&dir).unwrap().count(), mode(""), fs::read_to_string(&mark).unwrap().as_str()), (0, 0o1777, "0"), "{status} {max}");
        }
        // No cache yet: an empty folder the build may write.
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(cache::restore(&client, None, &dir, &staging, &mark).await.unwrap(), 0);
        assert_eq!(mode(""), 0o1777);

        // Saving: nothing is packed or sent for a cache that's empty, that holds no more than
        // it started with, or that's past its size (the URL here answers nobody).
        let c = cache::Dir { dir: left.path().to_path_buf(), stage: task.path().join("cache.tgz"), mark: mark.clone(), max_bytes: 1 << 30 };
        let nowhere = "http://127.0.0.1:1/never";
        fs::write(&mark, "17").unwrap();
        assert_eq!(cache::save(&c, nowhere).await, Ok(cache::Kept::Same(17)), "what it started with");
        fs::write(&mark, "1").unwrap();
        assert_eq!(cache::save(&c, nowhere).await, Ok(cache::Kept::Same(17)), "less than GREW more");
        assert_eq!(cache::save(&cache::Dir { max_bytes: 16, ..c.clone() }, nowhere).await, Ok(cache::Kept::Over(17)));
        assert_eq!(cache::save(&cache::Dir { dir: task.path().join("cache"), ..c.clone() }, nowhere).await, Ok(cache::Kept::Same(0)), "an empty one");
        // One that grew from nothing is packed and PUT, once (`If-None-Match: *`).
        fs::write(&mark, "0").unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/new.tgz", l.local_addr().unwrap());
        tokio::spawn(answer_once(l, "200 OK", Vec::new()));
        assert_eq!(cache::save(&c, &url).await, Ok(cache::Kept::Saved(17)));
        assert!(!c.stage.exists());

        // The handoff's second line: the task's token again, and a word of its own.
        let line = handoff::ask_cache("t0ken", "https://s3/c?sig=1");
        assert_eq!((handoff::asked_cache(&line, "t0ken"), handoff::asked_cache(&line, "other"), handoff::asked(&line, "t0ken")), (Some("https://s3/c?sig=1"), None, None));
        assert_eq!(handoff::asked_cache(&handoff::ask("t0ken", "https://s3/x"), "t0ken"), None, "the build's line asks for no cache");
        for kept in [Ok(cache::Kept::Saved(9)), Ok(cache::Kept::Same(8)), Ok(cache::Kept::Over(7)), Err(handoff::Refusal::Files("npm/x isn't UTF-8".into())), Err(handoff::Refusal::Other("503".into()))] {
            assert_eq!(handoff::answered_cache(&handoff::answer_cache(&kept)), kept);
        }
    }
}

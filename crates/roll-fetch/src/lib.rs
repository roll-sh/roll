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
const TREE: &str = "tree/";
const MAX_ENV_BYTES: u64 = 1 << 20;
/// The most a `build` entry holds (a presigned URL is under 2 KiB).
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
    pack_as(out, &env_file(env)?, tree, limits, false).map(drop)
}

/// Pack the files a build left at `tree`, and nothing else: no env (the entry is empty), each
/// file's time kept (a tool that compares them at the next start finds them as the build left
/// them). The bytes of the files packed.
pub fn pack_files(out: impl Write, tree: &Path, limits: Limits) -> anyhow::Result<u64> {
    pack_as(out, "", Some(tree), limits, true)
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

/// Pack a start's bundle whose tree is a kept build's: `env`, and where the build's files are.
/// The URL travels here, with the env, never in the request that starts the task.
pub fn pack_from_build(out: impl Write, env: &BTreeMap<String, String>, from: &BuildFiles) -> anyhow::Result<()> {
    ensure!(!from.url.is_empty() && !from.url.contains(char::is_whitespace), "a build's URL holds no spaces");
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, env_file(env)?.as_bytes())?;
    append(&mut b, BUILD, tar::EntryType::Regular, 0o600, format!("{}\n{}\n", from.max_bytes, from.url).as_bytes())?;
    b.into_inner()?.finish()?.flush()?;
    Ok(())
}

fn pack_as(out: impl Write, env: &str, tree: Option<&Path>, limits: Limits, times: bool) -> anyhow::Result<u64> {
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.follow_symlinks(false);
    append(&mut b, VERSION, tar::EntryType::Regular, 0o644, b"")?;
    append(&mut b, ENV, tar::EntryType::Regular, 0o600, env.as_bytes())?;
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
    unpack_as(input, tree, Some(env_out), false, limits).map(|(n, _)| n)
}

/// Unpack a run's bundle as [`unpack`] does, for a reader that can take its tree from a kept
/// build: where the build's files are when the bundle names them ([`pack_from_build`]; it then
/// holds no tree, and the caller fills `tree` with [`unpack_files`]).
pub fn unpack_run(input: impl Read, tree: &Path, env_out: &Path, limits: Limits) -> anyhow::Result<(Unpacked, Option<BuildFiles>)> {
    unpack_as(input, tree, Some(env_out), true, limits)
}

/// Unpack a kept build's files ([`pack_files`]) into `tree` (which must exist and be empty), by
/// the same rules. A bundle that carries an env isn't one: refused, so nothing a build's bundle
/// holds ever becomes a start's environment.
pub fn unpack_files(input: impl Read, tree: &Path, limits: Limits) -> anyhow::Result<Unpacked> {
    unpack_as(input, tree, None, false, limits).map(|(n, _)| n)
}

fn unpack_as(input: impl Read, tree: &Path, env_out: Option<&Path>, takes_build: bool, limits: Limits) -> anyhow::Result<(Unpacked, Option<BuildFiles>)> {
    ensure!(fs::read_dir(tree).with_context(|| format!("opening {}", tree.display()))?.next().is_none(), "{} isn't empty", tree.display());
    let mut a = tar::Archive::new(flate2::read::GzDecoder::new(input));
    let mut budget = Budget::new(limits);
    let mut out = Unpacked::default();
    let mut first = true;
    let mut env_seen = false;
    let mut build = None;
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
            let mut text = String::new();
            (&mut entry).take(MAX_BUILD_BYTES + 1).read_to_string(&mut text).context("where the build's files are")?;
            let from = text.strip_suffix('\n').and_then(|t| t.split_once('\n')).and_then(|(max, url)| Some(BuildFiles { max_bytes: max.parse().ok()?, url: url.to_string() }));
            build = Some(from.filter(|f| text.len() as u64 <= MAX_BUILD_BYTES && !f.url.is_empty() && !f.url.contains(char::is_whitespace)).context("the bundle doesn't say where its build's files are")?);
            continue;
        }
        let rel = name.strip_prefix(TREE).with_context(|| format!("{name:?} is outside the tree"))?;
        let rel = relative(rel)?;
        ensure!(build.is_none(), "a bundle with a tree and a build's files");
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
    Ok((out, build))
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
/// build, and is never in a `RunTask` request) with the task's own token; the task's `guard`
/// packs the working directory, uploads it in one PUT, and answers.
///
/// The token is the guard's alone to check: random, made for one task, given on the guard's
/// command line. The build shares the task's network, so without it the build's own code could
/// send the line over loopback and have the guard upload wherever it said.
pub mod handoff {
    use super::{Limits, MAX_PUT, pack_files};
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

    /// The URL rolld's line names, when the line carries `token` (compared in constant time).
    pub fn asked<'a>(line: &'a str, token: &str) -> Option<&'a str> {
        let (given, url) = line.strip_suffix('\n')?.trim_end_matches('\r').strip_prefix("put ")?.split_once(' ')?;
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

    /// The task's side: wait on `l` until `by` for rolld's line, pack `tree` into `stage` (at most
    /// `limits`), PUT it where the line says, and answer. Only a line with `token` is obeyed; a
    /// connection that sends anything else is dropped, and the wait goes on. The bytes of the
    /// files kept.
    pub async fn serve(l: &tokio::net::TcpListener, token: &str, tree: &Path, stage: &Path, limits: Limits, by: tokio::time::Instant) -> anyhow::Result<u64> {
        let (mut conn, url) = loop {
            let (conn, _) = match tokio::time::timeout_at(by, l.accept()).await {
                Ok(c) => c?,
                Err(_) => bail!("the build's deadline passed before its files were asked for"),
            };
            let mut conn = tokio::io::BufReader::new(conn);
            let mut line = String::new();
            let read = tokio::time::timeout(Duration::from_secs(30), (&mut conn).take(MAX_LINE).read_line(&mut line)).await;
            if let (Ok(Ok(_)), Some(url)) = (read, asked(&line, token)) {
                break (conn.into_inner(), url.to_string());
            }
        };
        let kept = keep(tree, stage, &url, limits).await;
        let _ = std::fs::remove_file(stage);
        conn.write_all(answer(&kept).as_bytes()).await?;
        conn.shutdown().await?;
        kept.map_err(|r| anyhow::anyhow!("keeping the build's files: {}", r.why()))
    }

    /// Pack `tree` into `stage` and PUT it to `url`: the bytes of the files packed.
    async fn keep(tree: &Path, stage: &Path, url: &str, limits: Limits) -> Result<u64, Refusal> {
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
        assert_eq!(unpack_run(start.as_slice(), &at.path().join("a"), &at.path().join("env-a"), Limits::default()).unwrap().1, Some(from));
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
}

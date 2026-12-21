//! Files for the canvas: list a directory, read a file, write one (agent-proto `fs.list`,
//! `fs.read`, `fs.write`).
//!
//! A path inside a project is resolved against the project's directory and refused when it
//! leaves it, by `..` or through a symlink. Reads stop at 1 MiB; binary files and bigger ones
//! answer with `text: None` and their size. A write (T3's `projects.writeFile`, for "Save to
//! workspace") makes the folders it needs inside the root and replaces a regular file, never
//! a symlink or a folder.
//!
//! The checks find the path; the open itself is [`open_beneath`]: with the agent user's file
//! system identity (`crate::user`, on roll's sandboxes), and on Linux through `openat2` from the
//! root's directory with `RESOLVE_BENEATH`, so a symlink swapped in after the checks can't lead
//! it out of the root, and nothing reaches what the agent user can't (the daemon's data).
//! Listings are made as the agent user too.

use agent_proto::{FileContent, FsEntry};
use std::path::{Component, Path, PathBuf};

/// Files bigger than this come back without text.
pub const READ_CAP: u64 = 1 << 20;
/// A listing stops after this many entries.
pub const LIST_CAP: usize = 5000;

#[derive(Debug, PartialEq, Eq)]
pub enum FsError {
    /// The path leaves the project.
    Escapes,
    NotFound,
    Other(String),
}

impl From<std::io::Error> for FsError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound { FsError::NotFound } else { FsError::Other(e.to_string()) }
    }
}

/// `rel` as a path relative to its root: `.` dropped, `..` resolved, refused when it climbs out.
fn lexical(rel: &str) -> Result<PathBuf, FsError> {
    let mut lexical = PathBuf::new();
    for component in Path::new(rel.trim_start_matches('/')).components() {
        match component {
            Component::Normal(part) => lexical.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !lexical.pop() {
                    return Err(FsError::Escapes);
                }
            }
            Component::RootDir | Component::Prefix(_) => return Err(FsError::Escapes),
        }
    }
    Ok(lexical)
}

/// `rel` inside `root` (a leading `/` is the project's top). The answer is the real path, with
/// symlinks followed, and is always inside `root`'s real path.
pub async fn resolve(root: &Path, rel: &str) -> Result<PathBuf, FsError> {
    let lexical = lexical(rel)?;
    let root = tokio::fs::canonicalize(root).await?;
    let real = tokio::fs::canonicalize(root.join(&lexical)).await?;
    if !real.starts_with(&root) {
        return Err(FsError::Escapes);
    }
    Ok(real)
}

/// The entries of `dir` (a path [`resolve`] answered inside `root`, or `root` itself):
/// directories first, then by name; at most [`LIST_CAP`]. Read as the agent user from the
/// directory's own descriptor (`fdopendir`, `fstatat`), opened beneath `root`.
pub async fn list(root: &Path, dir: &Path) -> Result<Vec<FsEntry>, FsError> {
    let root = tokio::fs::canonicalize(root).await?;
    let rel = dir.strip_prefix(&root).map_err(|_| FsError::Escapes)?.to_path_buf();
    let mut entries = tokio::task::spawn_blocking(move || crate::user::as_agent(|| entries(&root, &rel)))
        .await
        .map_err(|e| FsError::Other(e.to_string()))??;
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

#[cfg(target_os = "linux")]
fn entries(root: &Path, rel: &Path) -> std::io::Result<Vec<FsEntry>> {
    use std::os::fd::IntoRawFd;
    let dir = open_beneath(root, rel, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK, 0)?;
    let fd = dir.into_raw_fd();
    // SAFETY: a directory descriptor we own; fdopendir takes it over (closedir closes it).
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let e = std::io::Error::last_os_error();
        // SAFETY: still ours: fdopendir failed.
        unsafe { libc::close(fd) };
        return Err(e);
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: the stream fdopendir made, until closedir below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() || out.len() >= LIST_CAP {
            break;
        }
        // SAFETY: readdir's entry holds a NUL-terminated name.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        // Follow a symlink for the kind and size; a dangling one is listed as a file.
        // SAFETY: a zeroed stat is a valid out-parameter; the stream's descriptor and the name.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::fstatat(libc::dirfd(stream), name.as_ptr(), &mut st, 0) } == 0
            || unsafe { libc::fstatat(libc::dirfd(stream), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0;
        let dir = found && st.st_mode & libc::S_IFMT == libc::S_IFDIR;
        out.push(FsEntry { name: name.to_string_lossy().into_owned(), dir, size: if dir || !found { 0 } else { st.st_size as u64 } });
    }
    // SAFETY: the stream we opened.
    unsafe { libc::closedir(stream) };
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn entries(root: &Path, rel: &Path) -> std::io::Result<Vec<FsEntry>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root.join(rel))? {
        let entry = entry?;
        if out.len() >= LIST_CAP {
            break;
        }
        let meta = std::fs::metadata(entry.path()).ok().or_else(|| entry.metadata().ok());
        let dir = meta.as_ref().is_some_and(|m| m.is_dir());
        out.push(FsEntry { name: entry.file_name().to_string_lossy().into_owned(), dir, size: if dir { 0 } else { meta.map_or(0, |m| m.len()) } });
    }
    Ok(out)
}

/// The text of `file` (a path [`resolve`] answered inside `root`): UTF-8, at most [`READ_CAP`],
/// or just its size. Opened beneath `root` as the agent user ([`open_beneath`]).
pub async fn read(root: &Path, file: &Path, shown_as: String) -> Result<FileContent, FsError> {
    let root = tokio::fs::canonicalize(root).await?;
    let rel = file.strip_prefix(&root).map_err(|_| FsError::Escapes)?.to_path_buf();
    let (text, size) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        // Not waiting on a FIFO: only a regular file is read.
        let file = open_beneath(&root, &rel, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(std::io::Error::other("that's a directory"));
        }
        if !meta.is_file() {
            return Err(std::io::Error::other("that's not a regular file"));
        }
        let size = meta.len();
        let mut text = None;
        if size <= READ_CAP {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(file, READ_CAP + 1), &mut buf)?;
            if buf.len() as u64 <= READ_CAP && !buf.contains(&0) {
                text = String::from_utf8(buf).ok();
            }
        }
        Ok((text, size))
    })
    .await
    .map_err(|e| FsError::Other(e.to_string()))??;
    Ok(FileContent { path: shown_as, text, size })
}

/// Opens `rel` (relative) beneath the directory `root` with `flags` (`O_*`) and `mode`, as the
/// agent user on roll's sandboxes. On Linux it's descriptor-relative: `openat2` from `root`'s
/// descriptor with `RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS`, so the kernel refuses any step out of
/// `root` (`..`, an absolute or escaping symlink) at the moment of the open; a kernel without
/// `openat2` (older than 5.6, or a sandbox runtime that lacks it) walks `rel` a component at a
/// time with `openat(…, O_NOFOLLOW)`, following no symlink at all. Elsewhere (a person's own
/// computer, one user) it opens `root/rel`. Blocking: call it off the async runtime.
pub fn open_beneath(root: &Path, rel: &Path, flags: libc::c_int, mode: u32) -> std::io::Result<std::fs::File> {
    if rel.is_absolute() {
        return Err(std::io::Error::other("not a relative path"));
    }
    crate::user::as_agent(|| {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let dir = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).open(root)?;
            beneath::open_at(&dir, rel, flags, mode)
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut o = std::fs::OpenOptions::new();
            o.custom_flags(flags & !(libc::O_ACCMODE | libc::O_CREAT | libc::O_TRUNC)).mode(mode);
            match flags & libc::O_ACCMODE {
                libc::O_WRONLY => o.write(true),
                libc::O_RDWR => o.read(true).write(true),
                _ => o.read(true),
            };
            o.create(flags & libc::O_CREAT != 0).truncate(flags & libc::O_TRUNC != 0);
            o.open(root.join(rel))
        }
    })
}

/// Makes the folders of `rel` (relative) beneath `root` that are missing, as the agent user:
/// each found or made from its parent's descriptor, opened beneath `root` ([`open_beneath`]).
pub fn mkdir_beneath(root: &Path, rel: &Path) -> std::io::Result<()> {
    let parts: Vec<_> = rel.components().filter(|c| !matches!(c, Component::CurDir)).collect();
    for n in 1..=parts.len() {
        let here: PathBuf = parts[..n].iter().collect();
        match open_beneath(root, &here, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK, 0) {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let parent: PathBuf = parts[..n - 1].iter().collect();
        let parent = open_beneath(root, &parent, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK, 0)?;
        let Component::Normal(name) = parts[n - 1] else { return Err(std::io::Error::other("not a plain folder name")) };
        crate::user::as_agent(|| {
            use std::os::fd::AsRawFd;
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::CString::new(name.as_bytes())?;
            // SAFETY: a directory descriptor we hold and a NUL-terminated name.
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod beneath {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};

    /// libc's open_how is non-exhaustive: the kernel's three u64s, in order.
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    fn cstr(p: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
        Ok(std::ffi::CString::new(p.as_bytes())?)
    }

    /// `rel` beneath the directory `dir`, descriptor-relative ([`super::open_beneath`]).
    pub(super) fn open_at(dir: &std::fs::File, rel: &Path, flags: libc::c_int, mode: u32) -> std::io::Result<std::fs::File> {
        let name = cstr(if rel.as_os_str().is_empty() { std::ffi::OsStr::new(".") } else { rel.as_os_str() })?;
        // openat2 refuses a mode without O_CREAT.
        let how = OpenHow {
            flags: (flags | libc::O_CLOEXEC) as u64,
            mode: if flags & libc::O_CREAT != 0 { u64::from(mode) } else { 0 },
            resolve: libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS,
        };
        // SAFETY: a directory descriptor we hold, a NUL-terminated path, and an open_how of its size.
        let fd = unsafe { libc::syscall(libc::SYS_openat2, dir.as_raw_fd(), name.as_ptr(), &how, std::mem::size_of::<OpenHow>()) };
        if fd >= 0 {
            // SAFETY: openat2 just made it.
            return Ok(unsafe { std::fs::File::from_raw_fd(fd as i32) });
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ENOSYS) {
            return Err(e);
        }
        walk(dir, rel, flags, mode)
    }

    /// Without openat2: a component at a time from `dir`'s descriptor, never following a symlink
    /// and never `..`.
    pub(super) fn walk(dir: &std::fs::File, rel: &Path, flags: libc::c_int, mode: u32) -> std::io::Result<std::fs::File> {
        let parts: Vec<&std::ffi::OsStr> = rel
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| match c {
                Component::Normal(p) => Ok(p),
                _ => Err(std::io::Error::other("the path leaves the folder")),
            })
            .collect::<Result<_, _>>()?;
        let at = |from: &std::fs::File, name: &std::ffi::OsStr, flags: libc::c_int| -> std::io::Result<std::fs::File> {
            let name = cstr(name)?;
            // SAFETY: a directory descriptor we hold and a NUL-terminated name.
            let fd = unsafe { libc::openat(from.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW, mode as libc::c_uint) };
            if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { std::fs::File::from_raw_fd(fd) }) }
        };
        let Some((last, folders)) = parts.split_last() else {
            return at(dir, std::ffi::OsStr::new("."), flags & !libc::O_NOFOLLOW);
        };
        let mut here = dir.try_clone()?;
        for folder in folders {
            here = at(&here, folder, libc::O_PATH | libc::O_DIRECTORY)?;
        }
        at(&here, last, flags)
    }
}

/// Writes `text` to `rel` inside `root` and answers the path written, relative to `root`. The
/// folders on the way are made when missing; the nearest one that exists must really be inside
/// `root`, and so must the folder once made (a symlinked folder can't lead out). The file itself
/// is opened without following a symlink.
pub async fn write(root: &Path, rel: &str, text: &str) -> Result<String, FsError> {
    let lexical = lexical(rel)?;
    let (Some(parent), Some(name)) = (lexical.parent(), lexical.file_name()) else {
        return Err(FsError::Other("name a file to write".into()));
    };
    let root = tokio::fs::canonicalize(root).await?;
    let mut existing = root.join(parent);
    loop {
        match tokio::fs::canonicalize(&existing).await {
            Ok(real) if real.starts_with(&root) => break,
            Ok(_) => return Err(FsError::Escapes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A dangling symlink exists: refuse it rather than make what it points at.
                if tokio::fs::symlink_metadata(&existing).await.is_ok() {
                    return Err(FsError::Escapes);
                }
                existing = existing.parent().map(Path::to_path_buf).ok_or(FsError::Escapes)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let (r, p) = (root.clone(), parent.to_path_buf());
    tokio::task::spawn_blocking(move || mkdir_beneath(&r, &p)).await.map_err(|e| FsError::Other(e.to_string()))??;
    let dir = tokio::fs::canonicalize(root.join(parent)).await?;
    if !dir.starts_with(&root) {
        return Err(FsError::Escapes);
    }
    let rel = dir.strip_prefix(&root).map_err(|_| FsError::Escapes)?.join(name);
    let path = dir.join(name);
    match tokio::fs::symlink_metadata(&path).await {
        Ok(meta) if meta.is_file() => {}
        Ok(meta) if meta.is_dir() => return Err(FsError::Other("that's a directory".into())),
        Ok(_) => return Err(FsError::Other("that's a link or a special file, not a file roll replaces".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let text = text.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        // Not waiting on a FIFO, and only into a regular file (no truncation of anything else).
        let mut file = open_beneath(&root, &rel, libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK, 0o644)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("that's not a regular file"));
        }
        file.set_len(0)?;
        file.write_all(text.as_bytes())?;
        file.flush()
    })
    .await
    .map_err(|e| FsError::Other(e.to_string()))??;
    Ok(lexical.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without openat2 the walk follows no symlink and never climbs out.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_walk_without_openat2_follows_no_link() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/f.txt"), "x").unwrap();
        std::os::unix::fs::symlink(tmp.path(), root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("inside")).unwrap();
        let dir = std::fs::File::open(&root).unwrap();
        assert!(beneath::walk(&dir, Path::new("a/b/f.txt"), libc::O_RDONLY, 0).is_ok());
        for refused in ["out/ws/a/b/f.txt", "inside/b/f.txt", "../ws/a/b/f.txt", "a/../a/b/f.txt"] {
            assert!(beneath::walk(&dir, Path::new(refused), libc::O_RDONLY, 0).is_err(), "{refused}");
        }
    }

    #[tokio::test]
    async fn writes_stay_inside_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        std::fs::create_dir(&root).unwrap();
        assert_eq!(write(&root, "docs/plans/fix.md", "# Fix\n").await.unwrap(), "docs/plans/fix.md");
        assert_eq!(std::fs::read_to_string(root.join("docs/plans/fix.md")).unwrap(), "# Fix\n");
        // Replacing a file is fine; `./` and a leading `/` are the root.
        assert_eq!(write(&root, "/./docs/plans/fix.md", "again\n").await.unwrap(), "docs/plans/fix.md");
        assert_eq!(std::fs::read_to_string(root.join("docs/plans/fix.md")).unwrap(), "again\n");

        assert_eq!(write(&root, "../out.md", "x").await, Err(FsError::Escapes));
        assert_eq!(write(&root, "docs/../../out.md", "x").await, Err(FsError::Escapes));
        assert!(write(&root, "", "x").await.is_err());
        assert!(write(&root, "docs", "x").await.is_err(), "a folder isn't replaced");

        // A symlinked folder that leads out, a dangling link, and a link as the file itself.
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        assert_eq!(write(&root, "out/plan.md", "x").await, Err(FsError::Escapes));
        assert_eq!(write(&root, "out/new/plan.md", "x").await, Err(FsError::Escapes));
        std::os::unix::fs::symlink(tmp.path().join("missing"), root.join("dangling")).unwrap();
        assert_eq!(write(&root, "dangling/plan.md", "x").await, Err(FsError::Escapes));
        std::os::unix::fs::symlink(outside.join("target.md"), root.join("link.md")).unwrap();
        assert!(write(&root, "link.md", "x").await.is_err());
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "nothing was written outside");
    }
}

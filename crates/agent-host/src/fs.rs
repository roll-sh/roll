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

/// A directory's entries: directories first, then by name; at most [`LIST_CAP`]. Read as the
/// agent user.
pub async fn list(dir: &Path) -> Result<Vec<FsEntry>, FsError> {
    let dir = dir.to_path_buf();
    let mut entries = crate::user::as_agent_blocking(move || {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entries.len() >= LIST_CAP {
                break;
            }
            // Follow symlinks for the kind and size; a dangling one is listed as a file.
            let meta = std::fs::metadata(entry.path()).ok().or_else(|| entry.metadata().ok());
            let dir = meta.as_ref().is_some_and(|m| m.is_dir());
            entries.push(FsEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                dir,
                size: if dir { 0 } else { meta.map_or(0, |m| m.len()) },
            });
        }
        Ok(entries)
    })
    .await?;
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

/// The text of `file` (a path [`resolve`] answered inside `root`): UTF-8, at most [`READ_CAP`],
/// or just its size. Opened beneath `root` as the agent user ([`open_beneath`]).
pub async fn read(root: &Path, file: &Path, shown_as: String) -> Result<FileContent, FsError> {
    let root = tokio::fs::canonicalize(root).await?;
    let rel = file.strip_prefix(&root).map_err(|_| FsError::Escapes)?.to_path_buf();
    let (text, size) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        let file = open_beneath(&root, &rel, libc::O_RDONLY, 0)?;
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(std::io::Error::other("that's a directory"));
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
/// agent user on roll's sandboxes. On Linux it's `openat2` from `root`'s descriptor with
/// `RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS`: the kernel refuses any step out of `root` (`..`, an
/// absolute or escaping symlink) at the moment of the open. A kernel without `openat2` (older
/// than 5.6, or a sandbox runtime that lacks it) opens `root/rel` after the callers' checks, still
/// as the agent user. Blocking: call it off the async runtime.
pub fn open_beneath(root: &Path, rel: &Path, flags: libc::c_int, mode: u32) -> std::io::Result<std::fs::File> {
    if rel.is_absolute() {
        return Err(std::io::Error::other("not a relative path"));
    }
    crate::user::as_agent(|| {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::{AsRawFd, FromRawFd};
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::OpenOptionsExt;
            let dir = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).open(root)?;
            let name = std::ffi::CString::new(if rel.as_os_str().is_empty() { b".".as_slice() } else { rel.as_os_str().as_bytes() })?;
            // libc's open_how is non-exhaustive: the kernel's three u64s, in order.
            #[repr(C)]
            struct OpenHow {
                flags: u64,
                mode: u64,
                resolve: u64,
            }
            // openat2 refuses a mode without O_CREAT.
            let mode = if flags & libc::O_CREAT != 0 { u64::from(mode) } else { 0 };
            let how = OpenHow { flags: (flags | libc::O_CLOEXEC) as u64, mode, resolve: libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS };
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
        }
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
    })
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
    let dir = root.join(parent);
    crate::user::create_dir_all(&dir).await?;
    let dir = tokio::fs::canonicalize(&dir).await?;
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
        let mut file = open_beneath(&root, &rel, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW, 0o644)?;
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

//! Changes to the files a crash must neither lose nor tear (WAL, SSTs, manifests, the
//! registry, database directories) go through here. They are plain `std::fs` calls; with the
//! `powerloss` feature and `ROLL_POWERLOSS` set, each is also recorded with what its fsyncs
//! made durable, so a test can cut the power (`powerloss::power_cut`) and keep only that.
//! Release builds have no such feature: these compile to the calls themselves, unless the durable
//! state is kept in object storage (`remote`), which then hears of each and does the fsyncs' part.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

#[cfg(feature = "powerloss")]
use super::powerloss as pl;
use super::remote;

/// A file written through here.
pub struct DFile {
    file: File,
    remote: Option<remote::Kept>,
    #[cfg(test)]
    pub(super) fail_next_sync_data: std::sync::atomic::AtomicBool,
    #[cfg(feature = "powerloss")]
    id: Option<u64>,
}

impl DFile {
    /// Create (or empty) a file to write.
    pub fn create(path: &Path) -> io::Result<DFile> {
        DFile::open(path, true)
    }

    /// Open a file to write, creating it if it is missing; what it holds stays.
    pub fn open_write(path: &Path) -> io::Result<DFile> {
        DFile::open(path, false)
    }

    fn open(path: &Path, truncate: bool) -> io::Result<DFile> {
        let open = || OpenOptions::new().write(true).create(true).truncate(truncate).open(path);
        #[cfg(feature = "powerloss")]
        let (file, id) = pl::open(path, truncate, open)?;
        #[cfg(not(feature = "powerloss"))]
        let file = open()?;
        Ok(DFile {
            file,
            remote: remote::opened(path, truncate)?,
            #[cfg(feature = "powerloss")]
            id,
            #[cfg(test)]
            fail_next_sync_data: Default::default(),
        })
    }

    /// Enable sector writes on a fresh WAL only when the file reports that
    /// alignment. All other files and unsupported platforms stay buffered.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub(super) fn try_direct(&self) -> bool {
        use std::os::fd::AsRawFd;
        // (Written past the page cache, what the other side reads back would come from the disk.)
        if remote::on() {
            return false;
        }
        let fd = self.file.as_raw_fd();
        // SAFETY: the kernel fills the statx of this live descriptor. AT_EMPTY_PATH
        // selects the descriptor itself. No writes have started yet.
        unsafe {
            let mut s: libc::statx = std::mem::zeroed();
            libc::statx(fd, c"".as_ptr(), libc::AT_EMPTY_PATH, libc::STATX_DIOALIGN, &mut s) == 0
                && s.stx_mask & libc::STATX_DIOALIGN != 0
                && s.stx_dio_offset_align == 512
                && s.stx_dio_mem_align == 512
                && self.set_direct(true).is_ok()
        }
    }

    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    pub(super) fn try_direct(&self) -> bool {
        false
    }

    pub(super) fn set_direct(&self, on: bool) -> io::Result<()> {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            use std::os::fd::AsRawFd;
            let fd = self.file.as_raw_fd();
            // SAFETY: fcntl takes a live fd and the integer flags for F_SETFL.
            // The caller has excluded every other write and sync on the file.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags == -1 || libc::fcntl(fd, libc::F_SETFL, if on {
                    flags | libc::O_DIRECT
                } else {
                    flags & !libc::O_DIRECT
                }) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        let _ = on;
        Ok(())
    }

    pub fn write_all_at(&self, buf: &[u8], off: u64) -> io::Result<()> {
        // (A test's full disk: the part of the write it lets in, and ENOSPC.)
        #[cfg(feature = "powerloss")]
        if let Some(n) = pl::room(self.id, off, buf.len(), || Ok(self.file.metadata()?.len()))? {
            self.file.write_all_at(&buf[..n], off)?;
            pl::wrote(self.id, off, &buf[..n]);
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        self.file.write_all_at(buf, off)?;
        #[cfg(feature = "powerloss")]
        pl::wrote(self.id, off, buf);
        if let Some(r) = &self.remote {
            r.wrote(off, buf.len());
        }
        Ok(())
    }

    pub fn sync_all(&self) -> io::Result<()> {
        self.sync(|| self.file.sync_all())
    }

    /// fdatasync: the data, and the metadata needed to read it back (the length).
    pub fn sync_data(&self) -> io::Result<()> {
        #[cfg(test)]
        if self.fail_next_sync_data.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        self.sync(|| self.file.sync_data())
    }

    fn sync(&self, f: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        if let Some(r) = &self.remote {
            return r.sync();
        }
        #[cfg(feature = "powerloss")]
        return pl::synced(self.id, f);
        #[cfg(not(feature = "powerloss"))]
        f()
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }
}

impl Write for DFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(feature = "powerloss")]
        let off = io::Seek::stream_position(&mut self.file)?;
        #[cfg(not(feature = "powerloss"))]
        let off = if self.remote.is_some() { io::Seek::stream_position(&mut self.file)? } else { 0 };
        #[cfg(feature = "powerloss")]
        if let Some(n) = pl::room(self.id, off, buf.len(), || Ok(self.file.metadata()?.len()))? {
            self.file.write_all(&buf[..n])?;
            pl::wrote(self.id, off, &buf[..n]);
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        let n = self.file.write(buf)?;
        #[cfg(feature = "powerloss")]
        pl::wrote(self.id, off, &buf[..n]);
        if let Some(r) = &self.remote {
            r.wrote(off, n);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Wrap a namespace change for the record (`powerloss`), or just make it.
fn change<T>(what: Change<'_>, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    if remote::on() {
        let done = f()?;
        remote::changed(&what)?;
        return Ok(done);
    }
    #[cfg(feature = "powerloss")]
    return pl::change(what, f);
    #[cfg(not(feature = "powerloss"))]
    f()
}

/// A change to a directory's entries.
pub(super) enum Change<'a> {
    Rename(&'a Path, &'a Path),
    Remove(&'a Path),
    MakeDirs(&'a Path),
}

/// fsync a file by its path.
pub fn sync_path(path: &Path) -> io::Result<()> {
    if let Some(r) = remote::sync_path(path) {
        return r;
    }
    let f = || File::open(path)?.sync_all();
    #[cfg(feature = "powerloss")]
    return pl::synced(pl::id_of(path), f);
    #[cfg(not(feature = "powerloss"))]
    f()
}

/// fsync a directory: its entries (files created, renamed or removed in it) are durable.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    if let Some(r) = remote::sync_dir(dir) {
        return r;
    }
    let f = || File::open(dir)?.sync_all();
    #[cfg(feature = "powerloss")]
    return pl::dir_synced(dir, f);
    #[cfg(not(feature = "powerloss"))]
    f()
}

pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    change(Change::Rename(from, to), || std::fs::rename(from, to))
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    change(Change::Remove(path), || std::fs::remove_file(path))
}

pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    change(Change::Remove(path), || std::fs::remove_dir_all(path))
}

pub fn create_dir_all(path: &Path) -> io::Result<()> {
    change(Change::MakeDirs(path), || std::fs::create_dir_all(path))
}

/// `create_dir_all`, durably: each directory it makes is fsynced into its parent.
pub fn create_dir_all_synced(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        create_dir_all_synced(parent)?;
    }
    create_dir_all(path)?;
    path.parent().map_or(Ok(()), sync_dir)
}

/// Replace `path` with `data` durably: written to `<path>.tmp`, fsynced, renamed over it,
/// and the directory fsynced. (Without `sync`, the same steps less the fsyncs.)
pub fn replace(path: &Path, data: &[u8], sync: bool) -> io::Result<()> {
    replace_with(path, data, |f| if sync { f.sync_all() } else { Ok(()) }, sync)
}

/// Replace `path` with `data` atomically but not yet durably: `<path>.tmp` is fsynced before it
/// is renamed over `path`, the directory isn't. A power cut leaves the old file or the new
/// one, whole. (A rename over a file whose bytes no fsync covered can reach the disk before
/// them once anything else fsyncs the directory, and leave an empty file: the case this is for.)
pub fn replace_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_with(path, data, DFile::sync_all, false)
}

/// Let the manifest writer distinguish a sync failure from a failed create or write.
pub(super) fn replace_with(
    path: &Path, data: &[u8], sync_file: impl FnOnce(&DFile) -> io::Result<()>, sync_parent: bool,
) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = Path::new(&tmp);
    let write = || {
        let mut f = DFile::create(tmp)?;
        f.write_all(data)?;
        sync_file(&f)
    };
    // (What a write that failed got in, a full disk's, goes again: it stayed until the file
    // was next replaced.)
    if let Err(e) = write().and_then(|_| rename(tmp, path)) {
        let _ = remove_file(tmp);
        return Err(e);
    }
    match path.parent() {
        Some(dir) if sync_parent => sync_dir(dir),
        _ => Ok(()),
    }
}

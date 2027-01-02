//! What a request uploads, read while it arrives and never held whole.
//!
//! What it needs of the memory meanwhile is counted for whoever owns its project and for the node ([`Room`]). One that finds no room is asked
//! to come again, and nothing of it is kept.

use axum::body::{Body, HttpBody as _};
use budget::{Budget, Hold, Share, Who};
use bytes::Bytes;
use futures::StreamExt;
use http_body::SizeHint;
use http_body_util::BodyExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempPath;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tokio_util::io::StreamReader;

/// When one that found no room may come again, in seconds.
pub const AGAIN: u64 = 5;
/// So long an upload waits for room.
const WAITS: Duration = Duration::from_secs(20);
/// It has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time, one that only
/// drips doesn't keep its place.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: u64 = 32 << 10;
/// And it never stops for so long.
const QUIET: Duration = Duration::from_secs(20);
/// What one has in memory at first while it's stored: a part under way to object storage (`pg_storage::Objects::upload_within`) and
/// what it's read with. One that arrives faster than it's stored asks for more ([`another`]).
const UNDER_WAY: u64 = 12 << 20;
/// What uploads leave of the disk they're written to, at most: of a small one a twentieth.
const DISK_LEFT: u64 = 2 << 30;
const FULL_DISK: Error = Error::Full("this node's disk has no room for it now");
/// So often it's looked at while one is written: what all that arrive at once write in between is much less than what's left.
const LOOKS_AGAIN: u64 = 16 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("an upload here is at most {} MiB", .0 >> 20)]
    TooLarge(u64),
    /// It didn't arrive as it should.
    #[error("the upload {0}")]
    Broken(&'static str),
    /// It may come again in [`AGAIN`] seconds.
    #[error("{0}: try again in a moment")]
    Full(&'static str),
    #[error("storing the upload: {0:#}")]
    Failed(anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// What [`Sent::arriving`] ended with, or that it couldn't be stored.
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Error {
        e.downcast::<std::io::Error>().map_or_else(Error::Failed, Error::from)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        e.downcast::<Error>().unwrap_or_else(|e| Error::Failed(e.into()))
    }
}

/// What uploads take of a node's memory at once.
#[derive(Clone)]
pub struct Room(Arc<Budget>);

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Room({} of {})", self.0.held(), self.0.share().node)
    }
}

impl Room {
    /// `node` bytes for all of them, and half of that for one owner's projects.
    pub fn new(node: usize) -> Room {
        Room(Budget::of_parts(Share { node, owner: node / 2, database: node / 2 }, UNDER_WAY as usize))
    }

    /// The place of an upload to `project`, `most` bytes at most. It counts for whoever owns that (nobody: for the project alone).
    pub async fn place(&self, owner: Option<&str>, project: &str, size: SizeHint, most: u64) -> Result<Hold> {
        if size.lower() > most {
            return Err(Error::TooLarge(most));
        }
        // (One that doesn't say how large it is may be as large as any.)
        let takes = size.upper().unwrap_or(most).min(most).min(UNDER_WAY) as usize;
        self.0.wait(&Who::new(owner.unwrap_or(project), project), takes, Instant::now() + WAITS).await.map_err(|_| Error::Full("too much is being uploaded at once"))
    }
}

/// `n` more for the upload that has `place`, if nobody of the same owner waits for a place of their own.
pub fn another(place: &mut Hold, n: usize) -> bool {
    !place.goes_past(place.size() + n) && place.grow(n).is_ok()
}

/// The body of an upload. Whoever is refused may still be sending: what's left of it is read off, so that they get their answer.
pub struct Sent(Body);

impl Sent {
    pub fn new(body: Body) -> Self {
        Sent(body)
    }

    /// What it says it has.
    pub fn size(&self) -> SizeHint {
        self.0.size_hint()
    }

    /// Its bytes as they come: `most` of them, and not too slowly.
    pub fn arriving(&mut self, most: u64) -> impl AsyncRead + Unpin + Send + '_ {
        let began = Instant::now();
        let bytes = futures::stream::try_unfold((self, 0u64), move |(sent, had)| async move {
            loop {
                let until = began + ARRIVES + Duration::from_secs(had / SLOWLY);
                let frame = tokio::time::timeout_at(until.min(Instant::now() + QUIET), sent.0.frame()).await.map_err(|_| Error::Broken("took too long to arrive"))?;
                let Some(frame) = frame else {
                    // Nothing is left to read off.
                    sent.0 = Body::empty();
                    return Ok(None);
                };
                let Ok(data) = frame.map_err(|_| Error::Broken("didn't arrive whole"))?.into_data() else { continue };
                let had = had + data.len() as u64;
                if had > most {
                    return Err(Error::TooLarge(most));
                }
                return Ok(Some((data, (sent, had))));
            }
        });
        StreamReader::new(Box::pin(bytes.map(|r: Result<Bytes>| r.map_err(std::io::Error::other))))
    }

    /// Its bytes in the new file `path`, which goes with what is returned.
    pub async fn into_file(mut self, path: &Path, most: u64) -> Result<TempPath> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        tokio::fs::create_dir_all(dir).await?;
        let needs = self.size().upper().unwrap_or(most).min(most);
        if disk_room(dir).is_some_and(|room| room < needs) {
            return Err(FULL_DISK);
        }
        let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(path).await?;
        let written = TempPath::try_from_path(path)?;
        let mut bytes = self.arriving(most);
        // Others write to the same disk meanwhile.
        while tokio::io::copy(&mut (&mut bytes).take(LOOKS_AGAIN), &mut file).await? == LOOKS_AGAIN {
            if disk_room(dir) == Some(0) {
                return Err(FULL_DISK);
            }
        }
        file.flush().await?;
        Ok(written)
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        roll_cluster::read_off(std::mem::take(&mut self.0));
    }
}

/// How much more uploads may write to the disk `path` is on ([`DISK_LEFT`]). None if it can't be told.
pub fn disk_room(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a NUL-terminated path, and a struct that's read only once the call filled it.
    let s = unsafe {
        if libc::statvfs(path.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    // The fields' types differ by platform.
    #[allow(clippy::unnecessary_cast)]
    let (block, blocks, free) = (s.f_frsize as u64, s.f_blocks as u64, s.f_bavail as u64);
    // (Some say nothing of their size.)
    (blocks > 0).then(|| free.saturating_mul(block).saturating_sub(DISK_LEFT.min(blocks.saturating_mul(block) / 20)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` bytes every `pause`, `times` over.
    fn line(n: usize, pause: Duration, times: usize) -> Sent {
        let bytes = futures::stream::unfold(0, move |i| async move {
            if i == times {
                return None;
            }
            tokio::time::sleep(pause).await;
            Some((Ok::<_, std::io::Error>(Bytes::from(vec![7; n])), i + 1))
        });
        Sent::new(Body::from_stream(bytes))
    }

    async fn read(mut sent: Sent, most: u64) -> Result<usize> {
        let mut got = Vec::new();
        sent.arriving(most).read_to_end(&mut got).await?;
        Ok(got.len())
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_line_takes_its_time_and_one_that_drips_ends() {
        // 40 KiB a second for ten minutes, and a KiB a second.
        assert_eq!(read(line(40 << 10, Duration::from_secs(1), 600), 90 << 20).await.unwrap(), 600 * (40 << 10));
        let began = Instant::now();
        assert!(matches!(read(line(1 << 10, Duration::from_secs(1), 600), 90 << 20).await, Err(Error::Broken(_))));
        assert!(began.elapsed() < Duration::from_secs(70));
        // One that stops altogether is waited for less.
        let began = Instant::now();
        assert!(matches!(read(line(1 << 20, Duration::from_secs(3600), 2), 90 << 20).await, Err(Error::Broken(_))));
        assert!(began.elapsed() < Duration::from_secs(21));
        assert!(matches!(read(line(1 << 20, Duration::ZERO, 3), 2 << 20).await, Err(Error::TooLarge(_))));
    }

    #[tokio::test]
    async fn a_file_is_there_while_it_is_wanted_and_a_broken_one_never() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("files/one");
        let file = line(1000, Duration::ZERO, 3).into_file(&path, 1 << 20).await.unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 3000);
        drop(file);
        assert!(!path.exists());
        assert!(line(1000, Duration::ZERO, 3).into_file(&path, 2000).await.is_err());
        assert!(!path.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn one_owner_leaves_room_for_the_others() {
        let room = Room::new(4 * UNDER_WAY as usize);
        let most = 100 << 20;
        let size = || SizeHint::with_exact(90 << 20);
        let held = [room.place(Some("a"), "x", size(), most).await.unwrap(), room.place(Some("a"), "y", size(), most).await.unwrap()];
        assert!(matches!(room.place(Some("a"), "z", size(), most).await, Err(Error::Full(_))));
        let _other = room.place(None, "b", size(), most).await.unwrap();
        drop(held);
        // One that arrives faster than it's stored has more, unless that is what another of the owner's waits for.
        let mut fast = room.place(Some("a"), "z", size(), most).await.unwrap();
        assert!(another(&mut fast, 4 << 20));
        let (waits, asks) = tokio::join!(room.place(Some("a"), "x", size(), most), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            another(&mut fast, 4 << 20)
        });
        assert!(waits.is_err() && !asks);
    }
}

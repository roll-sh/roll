//! What a request uploads: a tree or an image to deploy, files for an instance.
//!
//! None of it is held whole: an archive to deploy goes to where builds read it (object storage, or this node's disk where there
//! is none) while it arrives, and files for an instance to this node's disk, as an instance gets all of them or nothing. What
//! an upload needs of the memory meanwhile is counted for its project and for the node. One that finds no room is asked to come
//! again, and nothing of it is kept.

use crate::{Apps, Error, Result};
use axum::body::{Body, HttpBody as _};
use budget::{Budget, Hold, Share, Who};
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::BodyExt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::time::Instant;
use tokio_util::io::{StreamReader, SyncIoBridge};

/// So long an upload waits for room.
const WAITS: Duration = Duration::from_secs(20);
/// When one that found none may come again, in seconds.
const AGAIN: u64 = 5;
/// It has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time, one that only
/// drips doesn't keep its place.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: u64 = 32 << 10;
/// And it never stops for so long.
const QUIET: Duration = Duration::from_secs(20);
/// The most of one that is in memory while it's stored: the parts under way to object storage ([`pg_storage::Objects::upload`]).
const UNDER_WAY: usize = 48 << 20;
/// What uploads leave of the disk they're written to.
const DISK_LEFT: u64 = 2 << 30;

pub(crate) fn budget(room: Share) -> Arc<Budget> {
    Budget::of_parts(room, UNDER_WAY)
}

/// The body of an upload that nothing was read of yet. Whoever is refused first may still be sending: they get their answer.
pub(crate) struct Sent(Body);

impl Sent {
    pub(crate) fn new(body: Body) -> Self {
        Sent(body)
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        roll_cluster::read_off(std::mem::take(&mut self.0));
    }
}

/// An archive that is stored. Unless a deployment takes it, it goes again.
pub struct Stored {
    apps: Arc<Apps>,
    key: Option<String>,
}

impl Stored {
    pub(crate) fn key(&self) -> &str {
        self.key.as_deref().unwrap_or_default()
    }

    /// Its key, for the deployment that has it from now on.
    pub(crate) fn take(mut self) -> String {
        self.key.take().unwrap_or_default()
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let (Some(key), Ok(runtime)) = (self.key.take(), tokio::runtime::Handle::try_current()) else { return };
        let apps = self.apps.clone();
        runtime.spawn(async move { apps.delete_upload(&key).await });
    }
}

fn full(why: &str) -> Error {
    Error::Full(AGAIN, format!("{why}: try again in a moment"))
}

/// The bytes of a body as they come: `most` of them, and not too slowly. What's wrong with it is an [`Error`] in the reader's.
fn arriving(sent: &mut Sent, most: u64) -> impl AsyncRead + Unpin + '_ {
    let began = Instant::now();
    let bytes = futures::stream::try_unfold((sent, 0u64), move |(sent, had)| async move {
        loop {
            let until = began + ARRIVES + Duration::from_secs(had / SLOWLY);
            let frame = tokio::time::timeout_at(until.min(Instant::now() + QUIET), sent.0.frame()).await.map_err(|_| Error::BadRequest("the upload took too long to arrive".into()))?;
            let Some(frame) = frame else { return Ok(None) };
            let Ok(data) = frame.map_err(|_| Error::BadRequest("the upload didn't arrive whole".into()))?.into_data() else { continue };
            let had = had + data.len() as u64;
            if had > most {
                return Err(too_large(most));
            }
            return Ok(Some((data, (sent, had))));
        }
    });
    StreamReader::new(Box::pin(bytes.map(|r: Result<Bytes>| r.map_err(std::io::Error::other))))
}

fn too_large(most: u64) -> Error {
    Error::TooLarge(format!("an upload here is at most {} MiB", most >> 20))
}

/// The [`Error`] that [`arriving`] ended with, or that it couldn't be stored.
fn why(e: anyhow::Error) -> Error {
    match e.downcast::<std::io::Error>() {
        Ok(io) => match io.downcast::<Error>() {
            Ok(e) => e,
            Err(io) => Error::Internal(format!("storing the upload: {io}")),
        },
        Err(e) => Error::Internal(format!("storing the upload: {e:#}")),
    }
}

/// How much more can be written to the disk `path` is on.
fn disk_free(path: &Path) -> Option<u64> {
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
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

impl Apps {
    /// What an upload to `service` that `says` it has so much (it may say nothing), `most` bytes at most, takes of this node while
    /// it arrives.
    async fn upload_place(self: &Arc<Self>, service: &str, says: http_body::SizeHint, most: u64) -> Result<Hold> {
        if says.lower() > most {
            return Err(too_large(most));
        }
        let sid = service.to_string();
        let project = self.db(move |s| s.service(&sid)).await?.project;
        let takes = says.upper().unwrap_or(most).min(most).min(UNDER_WAY as u64) as usize;
        let owner = self.project_owner(&project).await;
        self.uploads.wait(&Who::new(owner.as_deref().unwrap_or(&project), &project), takes, Instant::now() + WAITS).await.map_err(|_| full("too much is being uploaded at once"))
    }

    /// The body written to the new file `path`.
    async fn upload_to_disk(&self, sent: &mut Sent, path: &Path, most: u64) -> Result<()> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        tokio::fs::create_dir_all(dir).await.map_err(anyhow::Error::from)?;
        let needs = sent.0.size_hint().upper().unwrap_or(most).min(most);
        if disk_free(dir).is_some_and(|free| free < needs.saturating_add(DISK_LEFT)) {
            return Err(full("this node's disk has no room for it now"));
        }
        let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(path).await.map_err(anyhow::Error::from)?;
        tokio::io::copy(&mut arriving(sent, most), &mut file).await.map_err(|e| why(e.into()))?;
        tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| why(e.into()))
    }

    /// Store the archive somebody deploys to `service` (`docker save`'s if it's an `image`, else a packed tree). Whoever calls
    /// this has asked before whether they may.
    pub(crate) async fn store_upload(self: &Arc<Self>, service: &str, mut sent: Sent, image: bool) -> Result<Stored> {
        let most = self.cfg.upload_max as u64;
        let _place = self.upload_place(service, sent.0.size_hint(), most).await?;
        let key = format!("apps/uploads/{}.{}", crate::model::random(16), if image { "image.tar" } else { "tgz" });
        // (From here it goes if this fails or nobody waits for it any more.)
        let stored = Stored { apps: self.clone(), key: Some(key) };
        match &self.deps.objects {
            Some(o) => {
                o.upload(stored.key(), arriving(&mut sent, most)).await.map_err(why)?;
            }
            None => self.upload_to_disk(&mut sent, &self.cfg.home.join(stored.key()), most).await?,
        }
        Ok(stored)
    }

    /// The files somebody sends to an instance of `service`, in a file that goes with what is returned.
    pub(crate) async fn upload_file(self: &Arc<Self>, service: &str, mut sent: Sent, most: usize) -> Result<tempfile::TempPath> {
        let _place = self.upload_place(service, sent.0.size_hint(), most as u64).await?;
        let path: PathBuf = self.cfg.home.join("apps/files").join(crate::model::random(16));
        let gone = tempfile::TempPath::from_path(&path);
        self.upload_to_disk(&mut sent, &path, most as u64).await?;
        Ok(gone)
    }

    /// A stored archive to read (where blocking is fine) and its size. `None` if it's gone.
    pub(crate) async fn read_upload(&self, key: &str) -> anyhow::Result<Option<(Box<dyn Read + Send>, u64)>> {
        Ok(match &self.deps.objects {
            Some(o) => o.get_stream(key, None).await?.map(|(bytes, size)| {
                let bytes = StreamReader::new(bytes.map(|r| r.map_err(std::io::Error::other)));
                (Box::new(SyncIoBridge::new(bytes)) as Box<dyn Read + Send>, size)
            }),
            None => match std::fs::File::open(self.cfg.home.join(key)) {
                Ok(f) => {
                    let size = f.metadata()?.len();
                    Some((Box::new(f), size))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
        })
    }
}

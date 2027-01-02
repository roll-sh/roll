//! What a request uploads: a tree or an image to deploy, files for an instance.
//!
//! None of it is held whole (`roll_uploads`): an archive to deploy goes to where builds read it (object storage, or this node's
//! disk where there is none) while it arrives, and files for an instance to this node's disk, as an instance gets all of them or
//! nothing.

use crate::{Apps, Error, Result};
use budget::Hold;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use roll_uploads::Sent;
use std::io::{Read, Seek};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio_util::io::{StreamReader, SyncIoBridge};

impl From<roll_uploads::Error> for Error {
    fn from(e: roll_uploads::Error) -> Error {
        let said = e.to_string();
        match e {
            roll_uploads::Error::TooLarge(_) => Error::TooLarge(said),
            roll_uploads::Error::Broken(_) => Error::BadRequest(said),
            roll_uploads::Error::Full(_) => Error::Full(roll_uploads::AGAIN, said),
            roll_uploads::Error::Failed(_) => Error::Internal(said),
        }
    }
}

/// So long nothing may come of an upload that's fetched from storage. (However long all of it takes.)
const STOPS: Duration = Duration::from_secs(60);

fn stopped() -> anyhow::Error {
    anyhow::anyhow!("nothing came of the upload from storage for {} s: deploy it again", STOPS.as_secs())
}

/// All of `bytes`, written to `to`.
pub(crate) async fn arrives(mut bytes: impl Stream<Item = anyhow::Result<Bytes>> + Unpin, to: &mut (impl AsyncWrite + Unpin)) -> anyhow::Result<()> {
    while let Some(some) = tokio::time::timeout(STOPS, bytes.next()).await.map_err(|_| stopped())? {
        to.write_all(&some?).await?;
    }
    Ok(to.flush().await?)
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

impl Apps {
    async fn upload_place(self: &Arc<Self>, service: &str, size: http_body::SizeHint, most: u64) -> Result<Hold> {
        let sid = service.to_string();
        let project = self.db(move |s| s.service(&sid)).await?.project;
        let owner = self.project_owner(&project).await;
        Ok(self.cfg.uploads.place(owner.as_deref(), &project, size, most).await?)
    }

    /// Store the archive somebody deploys to `service` (`docker save`'s if it's an `image`, else a packed tree). Whoever calls
    /// this has asked before whether they may.
    pub(crate) async fn store_upload(self: &Arc<Self>, service: &str, mut sent: Sent, image: bool) -> Result<Stored> {
        let most = self.cfg.upload_max as u64;
        let mut place = self.upload_place(service, sent.size(), most).await?;
        let key = format!("apps/uploads/{}.{}", crate::model::random(16), if image { "image.tar" } else { "tgz" });
        // (From here it goes if this fails or nobody waits for it any more.)
        let stored = Stored { apps: self.clone(), key: Some(key) };
        match &self.deps.objects {
            Some(o) => {
                let another = || roll_uploads::another(&mut place, pg_storage::objects::PART_SIZE);
                o.upload_within(stored.key(), sent.arriving(most), another).await.map_err(roll_uploads::Error::from)?;
            }
            None => {
                let file = sent.into_file(&self.arriving_file(), most).await?;
                tokio::fs::create_dir_all(self.cfg.home.join("apps/uploads")).await.map_err(anyhow::Error::from)?;
                file.persist(self.cfg.home.join(stored.key())).map_err(|e| Error::Internal(e.to_string()))?;
            }
        }
        Ok(stored)
    }

    /// The files somebody sends to an instance of `service`, in a file that goes with what is returned.
    pub(crate) async fn upload_file(self: &Arc<Self>, service: &str, sent: Sent, most: usize) -> Result<tempfile::TempPath> {
        let _place = self.upload_place(service, sent.size(), most as u64).await?;
        Ok(sent.into_file(&self.arriving_file(), most as u64).await?)
    }

    /// Where a file is until all of it is there. What a process left goes when the next starts ([`Apps::start`]).
    pub(crate) fn arriving_file(&self) -> PathBuf {
        self.cfg.home.join("apps/files").join(crate::model::random(16))
    }

    /// A stored archive in a file of its own, which goes with it, and its size. `None` if it's gone. For whoever takes their time
    /// to read it (a build that unpacks it): storage doesn't wait for them.
    pub(crate) async fn fetch_upload(&self, key: &str) -> anyhow::Result<Option<(std::fs::File, u64)>> {
        let Some(o) = &self.deps.objects else { return self.stored_file(key) };
        let stream = tokio::time::timeout(STOPS, o.get_stream(key, None)).await.map_err(|_| stopped())??;
        let Some((bytes, size)) = stream else { return Ok(None) };
        let dir = self.cfg.home.join("apps/files");
        tokio::fs::create_dir_all(&dir).await?;
        let mut file = tokio::fs::File::from_std(tempfile::tempfile_in(&dir)?);
        arrives(bytes, &mut file).await?;
        let mut file = file.into_std().await;
        file.rewind()?;
        Ok(Some((file, size)))
    }

    fn stored_file(&self, key: &str) -> anyhow::Result<Option<(std::fs::File, u64)>> {
        match std::fs::File::open(self.cfg.home.join(key)) {
            Ok(f) => {
                let size = f.metadata()?.len();
                Ok(Some((f, size)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// A small one, read as it comes from storage (where blocking is fine), and its size, which is known before anything is read.
    pub(crate) async fn read_upload(&self, key: &str) -> anyhow::Result<Option<(Box<dyn Read + Send>, u64)>> {
        Ok(match &self.deps.objects {
            Some(o) => o.get_stream(key, None).await?.map(|(bytes, size)| {
                let bytes = StreamReader::new(bytes.map(|r| r.map_err(std::io::Error::other)));
                (Box::new(SyncIoBridge::new(bytes)) as Box<dyn Read + Send>, size)
            }),
            None => self.stored_file(key)?.map(|(f, size)| (Box::new(f) as Box<dyn Read + Send>, size)),
        })
    }
}

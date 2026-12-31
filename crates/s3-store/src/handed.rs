//! A commit that one owner of the metadata hands to the next.
//!
//! An upload's bytes need only object storage, so the metadata may move while they arrive. When they are there and this node's
//! store takes no write any more, what's left is the commit: it goes to the next owner ([`Handed`]), which decides it as its own
//! ([`Store::commit_handed`]). The answer is kept in the write that commits, so asking again gives the same one.
//!
//! The answers are rows of `state` and not a table: nodes from before them apply the log as it is.

use crate::backend::UploadedPart;
use crate::error::{Result, StoreError};
use crate::events::Origin;
use crate::meter::Usage;
use crate::model::*;
use crate::rows::{self, Row};
use crate::sse::Encryption;
use crate::store::{Store, find_bucket};
use crate::{ids, objects};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

const KEPT: &str = "handed:";
/// How long an answer is kept. Nobody asks again after [`MAX_WAIT_MS`].
const KEEP_MS: i64 = 86_400_000;
/// How far ahead [`Handed::by`] may be, clocks that differ included.
pub const MAX_WAIT_MS: i64 = 120_000;

/// A commit for the next owner.
#[derive(Debug, Serialize, Deserialize)]
pub struct Handed {
    /// Its own: the blob's, or one made for a part.
    pub id: String,
    pub bucket: String,
    pub bucket_id: String,
    pub key: String,
    /// It's taken until then (Unix ms).
    pub by: i64,
    /// What the node that hands it over knew last in its place ([`Store::last_seen`]): it's taken only if that's still so.
    pub seen: Option<String>,
    /// The bytes that were sent, to bill.
    pub bytes: u64,
    pub origin: Asker,
    pub what: What,
}

/// Who asked, for the events.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Asker {
    principal: Option<String>,
    source_ip: Option<String>,
    request_id: Option<String>,
    post: bool,
}

impl Asker {
    /// The request that runs. `None`: it writes a replica, which isn't handed over.
    pub fn of_request() -> Option<Self> {
        let o = crate::events::origin();
        (o.replica.is_none() && !o.replica_sync).then(|| Self { principal: o.principal, source_ip: o.source_ip, request_id: o.request_id, post: o.create == Some("Post") })
    }

    fn origin(&self) -> Origin {
        Origin { principal: self.principal.clone(), source_ip: self.source_ip.clone(), request_id: self.request_id.clone(), create: self.post.then_some("Post"), ..Default::default() }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum What {
    Put { obj: Box<NewObject>, cond: WriteCondition, lock: ObjectLock, enc: Option<Encryption> },
    Part { upload: String, part: u32, data: UploadedPart, etag: String, checksum: Option<String> },
    /// No commit: what the last owner still sent after its store had closed.
    Usage(Usage),
}

/// What became of it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Answer {
    Put(Box<ObjectMeta>),
    Part(Part),
    Counted,
    No(No),
}

/// Why it wasn't taken, for good: what a commit here would have been refused with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum No {
    NoSuchBucket(String),
    NoSuchKey(String),
    NoSuchUpload(String),
    PreconditionFailed,
    ObjectLocked(String),
    InvalidBucketState(String),
    InvalidRequest(String),
    InvalidArgument(String),
    /// Something else is in its place by now, or it came too late: whoever sent the upload has to send it again.
    Late(String),
}

impl No {
    /// `None`: `e` says nothing about the commit itself.
    fn of(e: &StoreError) -> Option<Self> {
        Some(match e {
            StoreError::NoSuchBucket(b) => Self::NoSuchBucket(b.clone()),
            StoreError::NoSuchKey(k) => Self::NoSuchKey(k.clone()),
            StoreError::NoSuchUpload(u) => Self::NoSuchUpload(u.clone()),
            StoreError::PreconditionFailed => Self::PreconditionFailed,
            StoreError::ObjectLocked(w) => Self::ObjectLocked(w.clone()),
            StoreError::InvalidBucketState(w) => Self::InvalidBucketState(w.clone()),
            StoreError::InvalidRequest(w) => Self::InvalidRequest(w.clone()),
            StoreError::InvalidArgument(w) => Self::InvalidArgument(w.clone()),
            _ => return None,
        })
    }

    pub fn error(self) -> StoreError {
        match self {
            Self::NoSuchBucket(b) => StoreError::NoSuchBucket(b),
            Self::NoSuchKey(k) => StoreError::NoSuchKey(k),
            Self::NoSuchUpload(u) => StoreError::NoSuchUpload(u),
            Self::PreconditionFailed => StoreError::PreconditionFailed,
            Self::ObjectLocked(w) => StoreError::ObjectLocked(w),
            Self::InvalidBucketState(w) => StoreError::InvalidBucketState(w),
            Self::InvalidRequest(w) => StoreError::InvalidRequest(w),
            Self::InvalidArgument(w) => StoreError::InvalidArgument(w),
            Self::Late(w) => StoreError::Unavailable(w),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Kept {
    at: i64,
    answer: Answer,
}

/// What is in the commit's place: the key's current version, or the part of that number.
fn place(c: &Connection, bucket_id: &str, key: &str, part: Option<(&str, u32)>) -> Result<Option<String>> {
    if let Some((upload, n)) = part {
        let there: Option<(String, i64)> =
            c.prepare_cached("SELECT etag, created_at FROM parts WHERE upload_id = ?1 AND part_number = ?2")?.query_row(params![upload, n as i64], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        return Ok(there.map(|(etag, at)| format!("{etag} {at}")));
    }
    let current = rows::resolve_current(c, &rows::chain(c, bucket_id)?, key)?;
    Ok(current.map(|(r, _)| format!("{} {} {}", r.version_id(), r.blob_id.as_deref().unwrap_or("-"), r.modified_at)))
}

impl Store {
    /// What was counted here after the store had closed, to hand over. `None`: nothing.
    pub fn left_over(&self) -> Option<Handed> {
        let usage = self.meter.left()?;
        let mut id = ids::blob_id();
        id.insert_str(0, "usage-");
        Some(Handed { id, bucket: String::new(), bucket_id: String::new(), key: String::new(), by: self.now() + MAX_WAIT_MS / 4, seen: None, bytes: 0, origin: Asker::default(), what: What::Usage(usage) })
    }

    /// What this store, which is closed, knew last in a commit's place (`part`: the upload and the number).
    pub fn last_seen(&self, bucket_id: &str, key: &str, part: Option<(&str, u32)>) -> Result<Option<String>> {
        self.log.db.read(|c| place(c, bucket_id, key, part))
    }

    /// Commit what another node handed over, once: asked again, the answer is the first one's. An error says nothing about it, and
    /// it may be asked again.
    pub async fn commit_handed(&self, h: &Handed) -> Result<Answer> {
        let now = self.now();
        if h.by > now + MAX_WAIT_MS {
            return Ok(Answer::No(No::InvalidRequest("a commit that waits too long".into())));
        }
        let blob = match &h.what {
            What::Put { obj, .. } if obj.blob_id != h.id => return Ok(Answer::No(No::InvalidRequest("a commit under another blob's id".into()))),
            What::Put { obj, .. } => Some(obj),
            What::Part { .. } | What::Usage(_) => None,
        };
        let _inflight = blob.map(|o| self.inflight_guard(&o.blob_id));
        if let Some(o) = blob {
            // (A listing, as a blob with its customer's key tells its size to nobody else.)
            let key = ids::blob_key(&o.blob_id);
            let there = self.backend.list_page(&key, None, 1).await?.0;
            if !there.first().is_some_and(|l| l.key == key && l.size == o.size) && !self.kept(&h.id)? {
                return Ok(Answer::No(No::Late("the upload's bytes aren't there".into())));
            }
        }
        let run = self.write(|c| {
            let row = format!("{KEPT}{}", h.id);
            let kept: Option<String> = c.prepare_cached("SELECT v FROM state WHERE k = ?1")?.query_row([&row], |r| r.get(0)).optional()?;
            if let Some(k) = kept {
                let k: Kept = serde_json::from_str(&k).map_err(StoreError::internal)?;
                return Ok((k.answer, false));
            }
            if self.now() > h.by {
                return Ok((Answer::No(No::Late("the commit came too late".into())), false));
            }
            c.execute_batch("SAVEPOINT handed")?;
            let answer = match if matches!(h.what, What::Usage(_)) { Ok(Answer::Counted) } else { self.take_handed(c, h, now) } {
                Ok(a) => a,
                Err(e) => match No::of(&e) {
                    Some(no) => {
                        c.execute_batch("ROLLBACK TO handed")?;
                        Answer::No(no)
                    }
                    None => return Err(e),
                },
            };
            c.execute_batch("RELEASE handed")?;
            c.execute("INSERT INTO state (k, v) VALUES (?1, ?2)", params![row, rows::json(&Kept { at: now, answer: answer.clone() })?])?;
            Ok((answer, true))
        });
        let (mut answer, first) = crate::events::with_origin(h.origin.origin(), crate::named::with_bucket(&h.bucket, &h.bucket_id, run)).await?;
        match (&mut answer, blob) {
            (Answer::Put(m), Some(o)) => m.blob_id = o.blob_id.clone(),
            (Answer::No(_), Some(o)) if first => self.discard_blob(&o.blob_id).await,
            _ => {}
        }
        match &h.what {
            What::Usage(u) if first => self.meter.put_back(u.clone()),
            _ if first && !matches!(answer, Answer::No(_)) => self.meter.bytes_in(&h.bucket_id, h.bytes),
            _ => {}
        }
        Ok(answer)
    }

    fn kept(&self, id: &str) -> Result<bool> {
        self.read(|c| Ok(c.query_row("SELECT 1 FROM state WHERE k = ?1", [format!("{KEPT}{id}")], |_| Ok(())).optional()?.is_some()))
    }

    fn take_handed(&self, c: &Connection, h: &Handed, now: i64) -> Result<Answer> {
        let b = find_bucket(c, &h.bucket)?;
        let part = match &h.what {
            What::Part { upload, part, .. } => {
                let up = objects::find_upload_row(c, upload)?;
                if up.bucket_id != b.id || up.key != h.key {
                    return Err(StoreError::NoSuchUpload(upload.clone()));
                }
                Some((upload.as_str(), *part))
            }
            What::Put { .. } | What::Usage(_) => None,
        };
        // Refused by its own condition, it's refused for good.
        if let What::Put { cond, .. } = &h.what {
            let current = rows::resolve(c, &rows::chain(c, &b.id)?, &h.key)?.map(|(r, _)| r);
            objects::check_condition(current.as_ref(), cond, &h.key)?;
        }
        if place(c, &b.id, &h.key, part)? != h.seen {
            return Ok(Answer::No(No::Late("something else was written there meanwhile".into())));
        }
        match &h.what {
            What::Put { obj, cond, lock, enc } => {
                if c.query_row("SELECT 1 FROM blobs WHERE id = ?1", [&obj.blob_id], |_| Ok(())).optional()?.is_some() {
                    return Err(StoreError::InvalidRequest("the commit's blob is another object's".into()));
                }
                let row = Row::of_put(&h.key, obj, lock, now);
                let (stored, _) = objects::put_row(c, &h.bucket, &row, obj.crc32c, cond, enc.as_ref(), None, now)?;
                Ok(Answer::Put(Box::new(stored.meta()?)))
            }
            What::Part { upload, part, data, etag, checksum } => Ok(Answer::Part(objects::part_row_put(c, upload, *part, data, etag, checksum.clone(), now)?)),
            What::Usage(_) => Ok(Answer::Counted),
        }
    }

    /// Forget the answers that nobody asks for again.
    pub(crate) async fn forget_handed(&self) -> Result<()> {
        let before = self.now() - KEEP_MS;
        self.write(|c| Ok(c.execute("DELETE FROM state WHERE k >= 'handed:' AND k < 'handed;' AND json_extract(v, '$.at') < ?1", [before]).map(drop)?)).await
    }
}

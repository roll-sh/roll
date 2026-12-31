//! Blob uploads (README, "Blobs and uploads"): a chunk streams into a part object of its own
//! while it's hashed and counted, then one write moves the upload's offset (compare-and-set);
//! finishing turns one part into the blob as it is, or streams several into one new object.
//! Nothing is sized from `Content-Length` or `Content-Range`: they're compared with what came.

use crate::store;
use crate::{Packages, new_blob_key};
use bytes::Bytes;
use code_sql::{OptionalExtension, params};
use futures::{Stream, StreamExt};
use oci_proto::{Code, Digest, Hasher, OciError};
use std::sync::Arc;

/// Bytes kept in memory before an object becomes a multipart upload (one part).
const SMALL: usize = 8 << 20;

/// What a body became.
pub(crate) struct Stored {
    pub key: String,
    pub size: u64,
    pub digest: Digest,
}

#[derive(Debug)]
pub(crate) enum StoreError {
    /// Past the limit: nothing kept.
    TooBig,
    Failed(anyhow::Error),
}

impl From<StoreError> for OciError {
    fn from(e: StoreError) -> OciError {
        match e {
            StoreError::TooBig => OciError::msg(Code::SizeInvalid, "the blob is bigger than roll's limit").with_status(413),
            StoreError::Failed(e) => {
                tracing::warn!(error = %e, "packages: storing a body failed");
                OciError::msg(Code::BlobUploadInvalid, "the upload didn't arrive whole; send it again")
            }
        }
    }
}

/// Stream `body` into a new object under `packages/b/`, hashing it and stopping past `limit`
/// bytes. A failure keeps nothing (a multipart upload is aborted).
pub(crate) async fn store<E: std::fmt::Display + Send + 'static>(pk: &Packages, body: impl Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static, limit: u64) -> Result<Stored, StoreError> {
    let key = new_blob_key(pk.now());
    let state = Arc::new(parking_lot::Mutex::new(Hasher::new()));
    let hashing = {
        let state = state.clone();
        body.map(move |chunk| {
            let chunk = chunk.map_err(|e| std::io::Error::other(e.to_string()))?;
            let mut h = state.lock();
            if h.len() + chunk.len() as u64 > limit {
                return Err(std::io::Error::other(TOO_BIG));
            }
            h.update(&chunk);
            Ok::<_, std::io::Error>(chunk)
        })
    };
    let mut hashing = Box::pin(hashing);
    // Small bodies (manifests, configs, most chunks) are one PUT; the rest stream as multipart.
    let mut head: Vec<u8> = Vec::new();
    let mut rest = None;
    while let Some(chunk) = hashing.next().await {
        let chunk = chunk.map_err(io_err)?;
        head.extend_from_slice(&chunk);
        if head.len() >= SMALL {
            rest = Some(());
            break;
        }
    }
    if rest.is_none() {
        pk.objects.put(&key, Bytes::from(head)).await.map_err(StoreError::Failed)?;
    } else {
        let all = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(head))]).chain(hashing);
        let reader = tokio_util::io::StreamReader::new(all);
        if let Err(e) = pk.objects.upload(&key, reader).await {
            return Err(if e.to_string().contains(TOO_BIG) { StoreError::TooBig } else { StoreError::Failed(e) });
        }
    }
    let h = std::mem::take(&mut *state.lock());
    Ok(Stored { key, size: h.len(), digest: h.finish() })
}

const TOO_BIG: &str = "over roll packages' blob limit";

fn io_err(e: std::io::Error) -> StoreError {
    if e.to_string().contains(TOO_BIG) { StoreError::TooBig } else { StoreError::Failed(e.into()) }
}

/// An upload session's row.
#[derive(Clone, Debug)]
pub(crate) struct UploadRow {
    pub id: String,
    pub package_id: String,
    pub principal: String,
    pub capability_hash: Option<String>,
    pub offset: i64,
}

pub(crate) fn upload(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<UploadRow>> {
    db.read(|c| {
        c.query_row("SELECT id, package_id, principal, capability_hash, \"offset\" FROM uploads WHERE id = ?", [id], |r| {
            Ok(UploadRow { id: r.get(0)?, package_id: r.get(1)?, principal: r.get(2)?, capability_hash: r.get(3)?, offset: r.get(4)? })
        })
        .optional()
    })
}

/// Open a session: its id, and the capability for the data host's `Location` when there is one.
pub(crate) fn open(pk: &Packages, package_id: &str, principal: &str) -> code_sql::Result<(String, Option<String>)> {
    let id = crate::new_id("upl_", 26);
    let cap = pk.config.data_url.as_ref().map(|_| roll_auth::credentials::new_secret(crate::TOKEN_PREFIX));
    let hash = cap.as_deref().map(Packages::hash);
    let now = pk.now();
    pk.db.write(|c| c.execute("INSERT INTO uploads (id, package_id, principal, capability_hash, \"offset\", parts, started_at, updated_at) VALUES (?, ?, ?, ?, 0, 0, ?, ?)", params![id, package_id, principal, hash, now, now]))?;
    Ok((id, cap))
}

/// Why a chunk wasn't taken.
pub(crate) enum ChunkError {
    /// Its start isn't the offset (or another chunk won the race): 416 with the offset.
    OutOfOrder(i64),
    Gone,
    Oci(OciError),
}

/// Store one chunk (`start` when the client said where it goes) and move the offset. `length`:
/// the client's `Content-Length`, compared with what arrived.
pub(crate) async fn chunk<E: std::fmt::Display + Send + 'static>(pk: &Packages, u: &UploadRow, start: Option<u64>, length: Option<u64>, body: impl Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static) -> Result<i64, ChunkError> {
    if let Some(s) = start
        && s as i64 != u.offset
    {
        return Err(ChunkError::OutOfOrder(u.offset));
    }
    let left = pk.config.max_blob_bytes.saturating_sub(u.offset as u64);
    let stored = store(pk, body, left).await.map_err(|e| ChunkError::Oci(e.into()))?;
    if length.is_some_and(|l| l != stored.size) {
        let _ = pk.objects.delete(&stored.key).await;
        return Err(ChunkError::Oci(OciError::msg(Code::SizeInvalid, "Content-Length isn't the body's length")));
    }
    if stored.size == 0 {
        let _ = pk.objects.delete(&stored.key).await;
        return Ok(u.offset);
    }
    let now = pk.now();
    let (id, at, size) = (u.id.clone(), u.offset, stored.size as i64);
    let moved = pk.db.write(|c| {
        let row: Option<(i64, i64)> = c.query_row("SELECT \"offset\", parts FROM uploads WHERE id = ?", [&id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((offset, parts)) = row else { return Ok(Err(ChunkError::Gone)) };
        if offset != at {
            return Ok(Err(ChunkError::OutOfOrder(offset)));
        }
        if parts >= crate::MAX_PARTS {
            return Ok(Err(ChunkError::Oci(OciError::msg(Code::BlobUploadInvalid, "an upload has at most 10,000 chunks"))));
        }
        c.execute("INSERT INTO upload_parts (upload_id, seq, object_key, start, size, sha256) VALUES (?, ?, ?, ?, ?, ?)", params![id, parts, stored.key, offset, size, stored.digest.as_str()])?;
        c.execute("UPDATE uploads SET \"offset\" = ?, parts = ?, updated_at = ? WHERE id = ? AND \"offset\" = ?", params![offset + size, parts + 1, now, id, offset])?;
        Ok::<_, code_sql::Error>(Ok(offset + size))
    });
    match moved {
        Ok(Ok(n)) => Ok(n),
        Ok(Err(e)) => {
            let _ = pk.objects.delete(&stored.key).await;
            Err(e)
        }
        Err(e) => {
            let _ = pk.objects.delete(&stored.key).await;
            Err(ChunkError::Oci(db_err(e)))
        }
    }
}

pub(crate) fn db_err(e: code_sql::Error) -> OciError {
    if let Some(why) = e.callers_mistake() {
        return OciError::msg(Code::Unsupported, why).with_status(400);
    }
    tracing::warn!(error = %e, "packages: database");
    OciError::msg(Code::BlobUploadInvalid, "the registry's database didn't answer; try again").with_status(503)
}

/// Finish an upload as blob `digest`: its parts become one object, which must hash to it.
pub(crate) async fn finish(pk: &Packages, u: &UploadRow, digest: &Digest) -> Result<(), OciError> {
    let parts: Vec<(String, i64, String)> = pk.db.read(|c| c.query("SELECT object_key, size, sha256 FROM upload_parts WHERE upload_id = ? ORDER BY seq", [&u.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))).map_err(db_err)?;
    // One part that already hashes to the digest is the blob as it is: no copy.
    let (key, size, made) = if parts.len() == 1 && parts[0].2 == digest.as_str() {
        (parts[0].0.clone(), parts[0].1, false)
    } else {
        let objects = pk.objects.clone();
        let keys: Vec<String> = parts.iter().map(|p| p.0.clone()).collect();
        // The parts in order, one after another (owned state only: a closure over references
        // here makes the handler's future not provably `Send`).
        type Part = futures::stream::BoxStream<'static, anyhow::Result<Bytes>>;
        let stream = futures::stream::unfold((objects, keys.into_iter(), None::<Part>), |(objects, mut keys, mut cur)| async move {
            loop {
                // An exhausted part falls through: the next one replaces it below.
                if let Some(s) = cur.as_mut()
                    && let Some(item) = s.next().await
                {
                    return Some((item.map_err(|e| e.to_string()), (objects, keys, cur)));
                }
                let k = keys.next()?;
                let failed = match objects.get_stream(&k, None).await {
                    Ok(Some((s, _))) => {
                        cur = Some(s);
                        continue;
                    }
                    Ok(None) => "a part of the upload is missing".to_string(),
                    Err(e) => e.to_string(),
                };
                return Some((Err(failed), (objects, Vec::new().into_iter(), None)));
            }
        });
        let stored = store(pk, Box::pin(stream), pk.config.max_blob_bytes).await?;
        if &stored.digest != digest {
            let _ = pk.objects.delete(&stored.key).await;
            drop_upload(pk, &u.id).await;
            return Err(OciError::msg(Code::DigestInvalid, "the upload's bytes don't hash to that digest"));
        }
        (stored.key, stored.size as i64, true)
    };
    let now = pk.now();
    let (id, pkg, d) = (u.id.clone(), u.package_id.clone(), digest.as_str().to_string());
    let committed = pk.db.write(|c| {
        if c.query_row("SELECT 1 FROM uploads WHERE id = ?", [&id], |_| Ok(())).optional()?.is_none() {
            return Ok(Err(OciError::new(Code::BlobUploadUnknown)));
        }
        let existing: Option<String> = c.query_row("SELECT object_key FROM blobs WHERE digest = ?", [&d], |r| r.get(0)).optional()?;
        let dup = existing.is_some_and(|k| k != key);
        if !dup {
            c.execute("INSERT INTO blobs (digest, object_key, size, created_at, unreferenced_at) VALUES (?, ?, ?, ?, NULL) ON CONFLICT (digest) DO NOTHING", params![d, key, size, now])?;
        }
        if !store::link(c, &pkg, &d, now)? {
            return Ok(Err(OciError::msg(Code::BlobUploadInvalid, "the blob went away while it was linked; upload it again")));
        }
        c.execute("DELETE FROM upload_parts WHERE upload_id = ?", [&id])?;
        c.execute("DELETE FROM uploads WHERE id = ?", [&id])?;
        Ok::<_, code_sql::Error>(Ok(dup))
    });
    // After the write: the parts copied into a new object, and that object when the digest had one.
    let cleanup: Vec<String> = match &committed {
        Ok(Ok(dup)) => {
            let mut k: Vec<String> = if made { parts.iter().map(|p| p.0.clone()).collect() } else { Vec::new() };
            if *dup {
                k.push(key.clone());
            }
            k
        }
        _ if made => vec![key.clone()],
        _ => Vec::new(),
    };
    for k in cleanup {
        let _ = pk.objects.delete(&k).await;
    }
    match committed {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(db_err(e)),
    }
}

/// Drop an upload: rows first, then its parts' objects.
pub(crate) async fn drop_upload(pk: &Packages, id: &str) -> bool {
    let keys = pk.db.write(|c| {
        let keys: Vec<String> = c.query("SELECT object_key FROM upload_parts WHERE upload_id = ?", [id], |r| r.get(0))?;
        c.execute("DELETE FROM upload_parts WHERE upload_id = ?", [id])?;
        let n = c.execute("DELETE FROM uploads WHERE id = ?", [id])?;
        Ok::<_, code_sql::Error>((n > 0).then_some(keys))
    });
    match keys {
        Ok(Some(keys)) => {
            for k in keys {
                let _ = pk.objects.delete(&k).await;
            }
            true
        }
        _ => false,
    }
}

/// A whole blob in one request (`POST …?digest=`): stored, checked and linked to `package_id`.
pub(crate) async fn monolithic<E: std::fmt::Display + Send + 'static>(pk: &Packages, package_id: &str, digest: &Digest, length: Option<u64>, body: impl Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static) -> Result<(), OciError> {
    let stored = store(pk, body, pk.config.max_blob_bytes).await?;
    if length.is_some_and(|l| l != stored.size) {
        let _ = pk.objects.delete(&stored.key).await;
        return Err(OciError::msg(Code::SizeInvalid, "Content-Length isn't the body's length"));
    }
    if &stored.digest != digest {
        let _ = pk.objects.delete(&stored.key).await;
        return Err(OciError::msg(Code::DigestInvalid, "the bytes don't hash to that digest"));
    }
    commit_blob(pk, package_id, &stored).await
}

/// A stored object as blob `stored.digest` of a package (the existing blob kept when there is one).
pub(crate) async fn commit_blob(pk: &Packages, package_id: &str, stored: &Stored) -> Result<(), OciError> {
    let now = pk.now();
    let d = stored.digest.as_str().to_string();
    let r = pk.db.write(|c| {
        let existing: Option<String> = c.query_row("SELECT object_key FROM blobs WHERE digest = ?", [&d], |r| r.get(0)).optional()?;
        if existing.is_none() {
            c.execute("INSERT INTO blobs (digest, object_key, size, created_at, unreferenced_at) VALUES (?, ?, ?, ?, NULL)", params![d, stored.key, stored.size as i64, now])?;
        }
        if !store::link(c, package_id, &d, now)? {
            return Ok(Err(OciError::msg(Code::BlobUploadInvalid, "the blob went away while it was linked; upload it again")));
        }
        Ok::<_, code_sql::Error>(Ok(existing.is_some()))
    });
    match r {
        Ok(Ok(dup)) => {
            if dup {
                let _ = pk.objects.delete(&stored.key).await;
            }
            Ok(())
        }
        Ok(Err(e)) => {
            let _ = pk.objects.delete(&stored.key).await;
            Err(e)
        }
        Err(e) => {
            let _ = pk.objects.delete(&stored.key).await;
            Err(db_err(e))
        }
    }
}

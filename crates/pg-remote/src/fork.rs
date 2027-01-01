//! A directory's state under a prefix of its own: a branch, or the directory as it was earlier.

use crate::image::{At, Op, Src};
use crate::record::{self, FORMAT, Header};
use crate::restore::{Ahead, fetch, log_upto, numbered};
use crate::{Loaded, insist, log_key, now_ms};
use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use pg_storage::Objects;
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

/// Objects copied at a time.
const COPIES: usize = 32;

/// The checkpoint a fork starts from: the record after it, its first, says that it counts.
const FIRST: u64 = 1;

const GIVE_UP: Duration = Duration::from_secs(30);

/// Put the directory under `from`, as of `until` (unix ms) or now, under `to`, which holds
/// nothing yet. Its owner, if it has one, goes on; the two share nothing afterwards. What fails
/// half way leaves objects under `to` that say nothing: delete them.
pub async fn fork(objects: &Objects, from: &str, to: &str, until: Option<i64>) -> anyhow::Result<()> {
    ensure!(from != to && objects.list(to).await?.is_empty(), "{to} holds something already");
    let l = Loaded::read(objects, from, until).await?;
    start_from(objects, &l, to, FIRST, Vec::new()).await
}

/// Make the directory under `prefix` what it was as of `until` (unix ms). Whoever has it is
/// refused from here on. What came between stays in its history: it can go there again. On
/// failure it's as it was.
pub async fn rewind(objects: &Objects, prefix: &str, until: i64) -> anyhow::Result<()> {
    let owner = uuid::Uuid::new_v4().simple().to_string();
    let now = Loaded::claim(objects, prefix, &owner, GIVE_UP).await?;
    let then = Loaded::read(objects, prefix, Some(until)).await?;
    start_from(objects, &then, prefix, now.next - 1, now.claims).await
}

/// `l` as the directory under `to` from record `seq` on: a checkpoint of it there, and the record
/// after it that makes it count. Its objects are copied: clearing old ones looks at when they
/// were made ([`crate::gc`]).
async fn start_from(objects: &Objects, l: &Loaded, to: &str, seq: u64, claims: Vec<(u64, i64)>) -> anyhow::Result<()> {
    let named: BTreeSet<String> = l
        .image
        .files
        .values()
        .flat_map(|f| f.pieces.values())
        .filter_map(|(_, src)| match src {
            Src::Object { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect();
    let copied: HashMap<String, String> = futures::stream::iter(named)
        .map(|key| async move {
            let new = format!("{to}/data/{:013}-{}", now_ms(), uuid::Uuid::new_v4().simple());
            insist("copying a file", GIVE_UP, || objects.copy(&key, &new)).await.with_context(|| key.clone())?;
            anyhow::Ok((key, new))
        })
        .buffer_unordered(COPIES)
        .try_collect()
        .await?;

    let mut ops: Vec<Op> = l.image.names.dirs.iter().map(|d| Op::Dir { path: d.clone() }).collect();
    let mut body = Vec::new();
    for (path, id) in &l.image.names.paths {
        ops.push(Op::Create { id: *id, path: path.clone() });
        let Some(f) = l.image.files.get(id) else { continue };
        for (off, (len, src)) in &f.pieces {
            let at = match src {
                Src::Zero => At::Zero,
                Src::Record { .. } => {
                    let pos = body.len() as u64;
                    body.extend_from_slice(l.body(src, *len).with_context(|| format!("{path}: a record isn't at hand"))?);
                    At::Here { pos }
                }
                Src::Object { key, pos } => match copied.get(key.as_str()) {
                    Some(new) => At::Object { key: new.clone(), pos: *pos },
                    None => bail!("{path}: {key} wasn't copied"),
                },
            };
            ops.push(Op::Data { id: *id, off: *off, len: *len, at });
        }
    }
    let (at, owner) = (now_ms(), uuid::Uuid::new_v4().simple().to_string());
    let checkpoint = Header { format: FORMAT, owner: owner.clone(), at, claims, ops, ..Default::default() };
    let (key, data) = (format!("{to}/ckpt/{seq:016x}-{at:013}"), Bytes::from(record::encode(&checkpoint, &body)?));
    insist("writing a checkpoint", GIVE_UP, || objects.put(&key, data.clone())).await?;
    let counts = Header { format: FORMAT, owner, at: now_ms(), checkpoint: Some(seq), ..Default::default() };
    let (key, data) = (log_key(to, seq + 1), Bytes::from(record::encode(&counts, &[])?));
    let made = insist("writing a log record", GIVE_UP, || objects.put_new(&key, data.clone())).await?;
    ensure!(made.is_some(), "another server has the database");
    Ok(())
}

/// The earliest time (unix ms) the directory under `prefix` can be read as of. `None`: nothing
/// is there.
pub async fn history(objects: &Objects, prefix: &str) -> anyhow::Result<Option<i64>> {
    let checkpoints = numbered(objects, prefix, "ckpt").await?;
    // (Only up to the oldest checkpoint: a day of the log is a page of names for every thousand
    // records.)
    let oldest = checkpoints.first().map(|(n, _)| *n);
    let log = log_upto(objects, prefix, oldest.unwrap_or(u64::MAX)).await?;
    // The log is whole from its start (a claim's record alone stays longer than those around it).
    if let Some(first) = log.first()
        && oldest.or(log.last().copied()) == Some(log.len() as u64)
    {
        return Ok(Some(fetch(objects, &log_key(prefix, *first)).await?.header.at));
    }
    // From the record that makes the oldest checkpoint count.
    let mut log = Ahead::new(objects, prefix);
    for (base, _) in checkpoints {
        let mut n = base + 1;
        while let Some(r) = log.at(n, u64::MAX).await? {
            match r.header.checkpoint {
                Some(c) if c == base => return Ok(Some(r.header.at)),
                Some(_) => break,
                None => n += 1,
            }
        }
    }
    Ok(None)
}

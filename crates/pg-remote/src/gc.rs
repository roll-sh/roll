//! Clearing what no restore within the history needs.

use crate::image::{At, Op};
use crate::restore::{fetch, numbered};
use futures::TryStreamExt;
use pg_storage::Objects;
use std::collections::HashSet;
use std::time::Duration;

/// How long a claim's number stays taken after it. A server that lost the directory and was
/// frozen meanwhile finds it there; one frozen for longer has long lost its lease and its
/// connections.
pub const CLAIMS: Duration = Duration::from_secs(7 * 86_400);

/// How long before the checkpoint that names it an object may have been uploaded.
const UPLOAD: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub records: usize,
    pub checkpoints: usize,
    pub objects: usize,
}

/// Delete what only states older than `history` need: those before the newest checkpoint that is
/// at least that old.
pub async fn collect(objects: &Objects, prefix: &str, history: Duration, now: i64) -> anyhow::Result<Cleared> {
    let cutoff = now - history.as_millis() as i64;
    let checkpoints = numbered(objects, prefix, "ckpt").await?;
    let log = numbered(objects, prefix, "log").await?;
    let mut base = None;
    'found: for (seq, key) in checkpoints.iter().rev() {
        if !made(key).is_some_and(|at| at <= cutoff) {
            continue;
        }
        // Whether it counts: the record that says so comes soon after it.
        let until = checkpoints.iter().map(|(n, _)| *n).find(|n| n > seq).unwrap_or(u64::MAX);
        for (n, record) in log.iter().filter(|(n, _)| n > seq) {
            let r = fetch(objects, record).await?;
            if r.header.checkpoint == Some(*seq) && r.header.at <= cutoff {
                base = Some((*seq, key));
                break 'found;
            }
            if *n > until && r.header.checkpoint.is_some() {
                break;
            }
        }
    }
    let Some((base, key)) = base else { return Ok(Cleared::default()) };
    let kept = fetch(objects, key).await?.header;
    let named: HashSet<&str> = kept
        .ops
        .iter()
        .filter_map(|o| match o {
            Op::Data { at: At::Object { key, .. }, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let claims: HashSet<u64> = kept.claims.iter().map(|(n, _)| *n).collect();

    let old_records: Vec<String> = log.into_iter().filter(|(n, _)| *n <= base && !claims.contains(n)).map(|(_, k)| k).collect();
    let old_checkpoints: Vec<String> = checkpoints.iter().filter(|(n, _)| *n < base).map(|(_, k)| k.clone()).collect();
    // An object newer than the checkpoint may be named after it; one older that it doesn't name
    // never will be again.
    let old_objects: Vec<String> = objects
        .list(&format!("{prefix}/data"))
        .await?
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| !named.contains(k.as_str()) && uploaded(k).is_some_and(|at| at < kept.at - UPLOAD))
        .collect();
    let cleared = Cleared { records: old_records.len(), checkpoints: old_checkpoints.len(), objects: old_objects.len() };
    // The checkpoints first: one whose records are gone is no start.
    for keys in [old_checkpoints, old_records, old_objects] {
        futures::stream::iter(keys.into_iter().map(anyhow::Ok)).try_for_each_concurrent(16, |k| async move { objects.delete(&k).await }).await?;
    }
    Ok(cleared)
}

/// When a checkpoint was made, by its name.
pub(crate) fn made(checkpoint: &str) -> Option<i64> {
    checkpoint.rsplit_once('-')?.1.parse().ok()
}

fn uploaded(object: &str) -> Option<i64> {
    object.rsplit('/').next()?.split_once('-')?.0.parse().ok()
}

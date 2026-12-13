use super::{Generation, MAX_IDS, RECORD, prefix};
use crate::Code;
use anyhow::{Context, ensure};
use bytes::Bytes;
use code_git::{FetchRequest, Lease, ObjectId, budget::Charge};
use futures::{StreamExt, stream::BoxStream};
use std::{collections::HashSet, ops::Range, sync::Arc};

impl Code {
    pub(crate) async fn pack_entries(
        &self,
        repo: &str,
        req: &FetchRequest,
        objects: &mut Vec<ObjectId>,
        lease: &Arc<Lease>,
    ) -> anyhow::Result<Option<BoxStream<'static, anyhow::Result<Bytes>>>> {
        let root = prefix(repo);
        let Some(data) = self.objects.get(&format!("{root}/current")).await? else { return Ok(None) };
        let g: Generation = serde_json::from_slice(&data)?;
        // A lazy checkout usually wants just the tip's blobs.
        let (name, pack) = if req.depth == Some(1) || req.wants.len() == objects.len() {
            ("snapshot", g.snapshot)
        } else if let Some(main) = g.default
            && req.wants.iter().all(|id| Some(id) == req.wants.first())
            && g.tips.first().is_some_and(|head| objects.contains(&ObjectId(head.0)))
        {
            ("default", main)
        } else {
            ("full", g.full)
        };
        // Metadata-only plans occupy a small contiguous prefix even when
        // almost all of the pack is blobs.
        let metadata = matches!(req.filter, Some(code_git::Filter::BlobNone | code_git::Filter::TreeNone));
        if pack.count > MAX_IDS || (!metadata && objects.len() < pack.count / 8) {
            return Ok(None);
        }
        let key = format!("{root}/{}/{name}", g.id);
        let _index = Charge::new(lease, (pack.count * (RECORD + 1) + objects.len() * 64) as u64).await?;
        let Some(index) = self.objects.get(&format!("{key}.ids")).await? else { return Ok(None) };
        ensure!(index.len() == pack.count * RECORD, "invalid clone index");
        let held = Charge::new(lease, (1 << 20) + pack.count as u64 * 16).await?;
        let mut wanted = objects.iter().copied().collect::<HashSet<_>>();
        let mut included = vec![false];
        let mut runs: Vec<Range<u64>> = Vec::with_capacity(pack.count.div_ceil(2));
        let mut start = 12;
        for row in index.as_chunks::<RECORD>().0 {
            let id = ObjectId::from_bytes(&row[..20]).unwrap();
            let end = u64::from_be_bytes(row[20..28].try_into().unwrap());
            let base = u32::from_be_bytes(row[28..].try_into().unwrap()) as usize;
            ensure!(end > start && end <= pack.bytes && base < included.len(), "invalid clone entry");
            // Only backward REF_DELTA links. Inductively the entire chain is in
            // this response, even if a ref was removed or history was rewritten.
            let take = (base == 0 || included[base]) && wanted.remove(&id);
            included.push(take);
            if take {
                if let Some(last) = runs.last_mut()
                    && last.end == start
                {
                    last.end = end;
                } else {
                    runs.push(start..end);
                }
            }
            start = end;
        }
        ensure!(start + 20 == pack.bytes, "invalid clone pack length");
        let Some(last) = runs.last() else { return Ok(None) };
        let range = runs[0].start..last.end;
        let key = format!("{key}.pack");
        let Some(stream) = self.pack_range(key, range.clone(), pack.bytes, lease).await? else {
            return Ok(None);
        };
        objects.retain(|id| wanted.contains(id));
        // Never pass bytes between runs to the pack writer. Keep the
        // stream's memory reservation until EOF.
        let state = (held, runs.into_iter().peekable(), stream, Bytes::new(), range.start);
        Ok(Some(
            futures::stream::try_unfold(state, |(held, mut runs, mut stream, mut chunk, mut pos)| async move {
                while let Some(run) = runs.peek() {
                    if chunk.is_empty() {
                        chunk = stream.next().await.context("short clone pack")??;
                        if chunk.is_empty() {
                            continue;
                        }
                    }
                    if pos < run.start {
                        let n = (run.start - pos).min(chunk.len() as u64);
                        chunk = chunk.slice(n as usize..);
                        pos += n;
                        continue;
                    }
                    let n = (run.end - pos).min(chunk.len() as u64);
                    pos += n;
                    if pos == run.end {
                        runs.next();
                    }
                    return Ok(Some((chunk.split_to(n as usize), (held, runs, stream, chunk, pos))));
                }
                Ok(None)
            })
            .boxed(),
        ))
    }

    /// A slow downstream can outlive the S3 client's whole-request timeout.
    /// Finish each GET independently of the reader, with just one window ahead.
    pub(super) async fn pack_range(
        &self,
        key: String,
        range: Range<u64>,
        bytes: u64,
        lease: &Arc<Lease>,
    ) -> anyhow::Result<Option<BoxStream<'static, anyhow::Result<Bytes>>>> {
        const WINDOW: u64 = 8 << 20;
        // The current window, the next one and scratch while collecting it.
        // On a tight budget keep streaming a single GET without read-ahead.
        let ahead = (range.end - range.start > WINDOW).then(|| Charge::spare(lease, 3 * WINDOW, 0)).flatten();
        let Some(ahead) = ahead else {
            let Some((stream, len)) = self.objects.get_stream(&key, Some(range)).await? else { return Ok(None) };
            ensure!(len == bytes, "incomplete clone pack");
            return Ok(Some(stream));
        };
        let objects = self.objects.clone();
        let ahead = Arc::new(ahead);
        let reservation = ahead.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tokio::spawn(async move {
            let _reservation = reservation;
            let mut start = range.start;
            while start < range.end {
                let Ok(slot) = tx.reserve().await else { break };
                let end = start.saturating_add(WINDOW).min(range.end);
                let result = tokio::select! {
                    _ = tx.closed() => break,
                    result = objects.get_range_sized(&key, start..end) => result.and_then(|part| {
                        let (data, len) = part.context("missing clone pack")?;
                        ensure!(len == bytes && data.len() as u64 == end - start, "incomplete clone pack");
                        Ok(data)
                    }),
                };
                let failed = result.is_err();
                slot.send(result);
                if failed { break; }
                start = end;
            }
        });
        // Do not change the live plan until the first read has succeeded.
        let first = rx.recv().await.context("clone reader stopped")??;
        let rest = futures::stream::unfold((rx, ahead), |(mut rx, ahead)| async move {
            rx.recv().await.map(|item| (item, (rx, ahead)))
        });
        Ok(Some(futures::stream::once(async move { Ok(first) }).chain(rest).boxed()))
    }
}

impl Code {
    /// One proof for clone URLs and prepared roots. Only the exact default
    /// history is eligible, even if a multi-tip pack happens to contain it.
    pub(crate) async fn indexed_default(&self, repo: &crate::model::RepoRow, live: &code_store::ChangesetId)
        -> anyhow::Result<Option<(String, String, code_store::Oid, u64, super::Download)>> {
        let root = prefix(&repo.id);
        let Some(data) = self.objects.get(&format!("{root}/current")).await? else {
            return Ok(None);
        };
        let g: Generation = serde_json::from_slice(&data)?;
        let (name, pack) = match g.default {
            Some(pack) => ("default", pack),
            None if g.tips.len() == 1 => ("full", g.full),
            None => { return Ok(None) }
        };
        let (Some(download), Some(head)) = (pack.download, g.tips.first()) else {
            return Ok(None);
        };
        if g.branch.as_ref() != Some(&repo.default_branch) {
            return Ok(None);
        }
        let Some(old) = self.store.changeset_of_git(&repo.id, head)? else { return Ok(None) };
        if !self.store.is_fp_ancestor(&repo.id, &old, live)? {
            return Ok(None);
        }
        let key = format!("{root}/{}/{name}", g.id);
        Ok(Some((key, g.id, *head, pack.bytes, download)))
    }

    /// Never sign a pack after a rewrite that may have removed history.
    pub(crate) async fn clone_snapshot(self: &Arc<Self>, repo: &crate::model::RepoRow) -> anyhow::Result<Option<serde_json::Value>> {
        let Some(live) = self.head(repo)? else { return Ok(None) };
        let Some((key, generation, head, bytes, download)) = self.indexed_default(repo, &live).await? else {
            self.schedule_pack(&repo.id);
            return Ok(None);
        };
        let ttl = std::time::Duration::from_secs(300);
        let Some(pack_url) = self.objects.signed_get(&format!("{key}.pack"), ttl).await? else { return Ok(None) };
        let Some(idx) = self.objects.signed_get(&format!("{key}.idx"), ttl).await? else { return Ok(None) };
        Ok(Some(serde_json::json!({
            "generation": generation, "head": head, "default_branch": repo.default_branch,
            "hash": download.hash,
            "pack": { "url": pack_url, "bytes": bytes, "sha256": download.sha256 },
            "idx": { "url": idx, "bytes": download.idx_bytes, "sha256": download.idx_sha256 },
        })))
    }
}

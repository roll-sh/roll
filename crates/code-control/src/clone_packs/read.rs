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
        let (name, pack) =
            if req.depth == Some(1) || req.wants.len() == objects.len() { ("snapshot", g.snapshot) } else { ("full", g.full) };
        if pack.count > MAX_IDS || objects.len() < pack.count / 8 {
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
        let Some((stream, len)) = self.objects.get_stream(&format!("{key}.pack"), Some(range.clone())).await? else {
            return Ok(None);
        };
        ensure!(len == pack.bytes, "incomplete clone pack");
        objects.retain(|id| wanted.contains(id));
        // A single ranged GET, even with holes. Never pass bytes between runs
        // to the pack writer. Keep the stream's memory reservation until EOF.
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
}

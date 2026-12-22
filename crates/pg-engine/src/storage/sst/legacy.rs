//! Compatibility for files from before user-key ordering. An old flush
//! could place a key behind all its extensions. An old sorted ingest
//! could put them in the right order but in one byte-searched block.
//! Inspect these files once. Only overlapping or prefix-bearing blocks
//! need an in-memory replacement. The original SST and its dead-entry
//! bitmap keep their numbering on disk until normal compaction.

use super::*;

pub(super) enum Source {
    Disk(usize),
    Sorted(CachedBlock),
}

struct Span {
    start: usize,
    lo: Vec<u8>,
    hi: Vec<u8>,
    repair: bool,
}

impl SstReader {
    /// Every extension follows the shortest prefix consecutively in
    /// the sorted view. The extensions can continue into disk blocks.
    pub(in crate::storage) fn affected_keys(
        &self,
        out: &mut std::collections::BTreeSet<Vec<u8>>,
    ) -> Result<()> {
        let mut last = Vec::new();
        let mut prefix = Vec::new();
        let mut pos = BlockPos::default();
        for (i, source) in self.legacy.iter().enumerate() {
            if matches!(source, Source::Disk(_)) && prefix.is_empty() {
                last.clear();
                last.extend_from_slice(user_key(self.index.key(i)));
                continue;
            }
            let b = self.block_with(i, false)?;
            b.at(0, &mut pos);
            while pos.index() < b.len() {
                let k = user_key(pos.key());
                if !k.starts_with(&prefix) {
                    prefix.clear();
                }
                if prefix.is_empty()
                    && !last.is_empty()
                    && last.len() < k.len()
                    && k.starts_with(&last)
                {
                    prefix.clone_from(&last);
                    out.insert(last.clone());
                }
                if !prefix.is_empty() {
                    out.insert(k.to_vec());
                }
                last.clear();
                last.extend_from_slice(k);
                b.step_key(&mut pos);
            }
        }
        Ok(())
    }

    pub(super) fn check_order(&mut self) -> Result<()> {
        let mut spans: Vec<Span> = Vec::new();
        let mut pos = BlockPos::default();
        for i in 0..self.block_count() {
            let b = self.raw_block(i)?;
            if b.is_empty() {
                continue;
            }
            b.at(0, &mut pos);
            let mut s = Span {
                start: i,
                lo: pos.key().to_vec(),
                hi: pos.key().to_vec(),
                repair: false,
            };
            b.step_key(&mut pos);
            while pos.index() < b.len() {
                let k = pos.key();
                if order::cmp(k, &s.hi).is_lt() {
                    s.repair = true;
                    if order::cmp(k, &s.lo).is_lt() {
                        s.lo.clear();
                        s.lo.extend_from_slice(k);
                    }
                } else {
                    s.repair |= k.len() > s.hi.len() && user_key(k).starts_with(user_key(&s.hi));
                    s.hi.clear();
                    s.hi.extend_from_slice(k);
                }
                b.step_key(&mut pos);
            }
            while let Some(prev) = spans.last() {
                if order::cmp(&prev.hi, &s.lo).is_lt() {
                    if s.lo.len() > prev.hi.len() && user_key(&s.lo).starts_with(user_key(&prev.hi))
                    {
                        s.repair = true;
                    }
                    break;
                }
                let prev = spans.pop().unwrap();
                s.start = prev.start;
                if order::cmp(&prev.lo, &s.lo).is_lt() {
                    s.lo = prev.lo;
                }
                if order::cmp(&prev.hi, &s.hi).is_gt() {
                    s.hi = prev.hi;
                }
                s.repair = true;
            }
            spans.push(s);
        }
        if !spans.iter().any(|s| s.repair) {
            self.meta.prefixes = Some(false);
            return Ok(());
        }
        let mut index = BlockIndex::default();
        let mut sources = Vec::new();
        for (i, s) in spans.iter().enumerate() {
            let mut append = |source, last: &[u8], at| {
                index.keys.extend_from_slice(last);
                index.ends.push(index.keys.len() as u32);
                index.at.push(at);
                sources.push(source);
            };
            if !s.repair {
                append(
                    Source::Disk(s.start),
                    self.index.key(s.start),
                    self.index.at[s.start],
                );
                continue;
            }
            let end = spans.get(i + 1).map_or(self.block_count(), |s| s.start);
            let mut entries = Vec::new();
            for j in s.start..end {
                let b = self.block_with(j, false)?;
                b.at(0, &mut pos);
                while pos.index() < b.len() {
                    entries.push((pos.key().to_vec(), b.value(&pos)));
                    b.step(&mut pos);
                }
            }
            entries.sort_unstable_by(|a, b| order::cmp(&a.0, &b.0));
            let mut raw = Vec::new();
            let mut first = 0;
            for (j, (k, v)) in entries.iter().enumerate() {
                put_varint(&mut raw, 0);
                put_varint(&mut raw, k.len() as u64);
                put_varint(&mut raw, v.as_ref().map_or(0, |v| v.len() as u64 + 1));
                raw.extend_from_slice(k);
                raw.extend_from_slice(v.as_deref().unwrap_or_default());
                if raw.len() >= 32768
                    || entries.get(j + 1).is_none_or(|(next, _)| {
                        next.len() > k.len() && user_key(next).starts_with(user_key(k))
                    })
                {
                    let b = Block::decode_with(&raw, None, RLOG)?;
                    let (off, len, _) = self.index.at[s.start];
                    append(
                        Source::Sorted(Arc::new(b)),
                        k,
                        (off, len, (j + 1 - first) as u32),
                    );
                    first = j + 1;
                    raw.clear();
                }
            }
        }
        self.meta.first_key.clone_from(&spans[0].lo);
        self.meta.last_key.clone_from(&spans.last().unwrap().hi);
        let bytes = sources
            .iter()
            .map(|s| match s {
                Source::Sorted(b) => b.mem_bytes(),
                Source::Disk(_) => 0,
            })
            .sum::<usize>()
            + std::mem::size_of_val(&sources[..]);
        tracing::warn!(
            file = self.meta.id,
            bytes,
            "restored legacy key order. Check deletes against a backup or transaction log. Lost deletion records cannot be recovered from this store"
        );
        self.index = index;
        self.legacy = sources.into_boxed_slice();
        Ok(())
    }
}

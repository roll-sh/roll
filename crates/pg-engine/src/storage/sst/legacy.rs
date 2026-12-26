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
        let repairs: Vec<_> = spans
            .iter()
            .enumerate()
            .filter(|(_, s)| s.repair)
            .map(|(i, s)| {
                let end = spans.get(i + 1).map_or(self.block_count(), |s| s.start);
                (s.start as u32, end as u32)
            })
            .collect();
        if !repairs.is_empty() {
            self.meta.first_key.clone_from(&spans[0].lo);
            self.meta.last_key.clone_from(&spans.last().unwrap().hi);
        }
        self.meta.prefixes = Some(!repairs.is_empty());
        self.meta.legacy_spans = Some(repairs.into_boxed_slice());
        Ok(())
    }

    pub(super) fn restore_order(&mut self) -> Result<()> {
        let mut index = BlockIndex::default();
        let mut sources = Vec::new();
        let mut pos = BlockPos::default();
        let mut at = 0;
        let mut append = |source, last: &[u8], loc| {
            index.keys.extend_from_slice(last);
            index.ends.push(index.keys.len() as u32);
            index.at.push(loc);
            sources.push(source);
        };
        let Some(spans) = self.meta.legacy_spans.as_deref() else {
            return Ok(());
        };
        for &(start, end) in spans {
            let (start, end) = (start as usize, end as usize);
            if start < at || start >= end || end > self.block_count() {
                return Err(internal(format!(
                    "sst {}: invalid legacy block range",
                    self.meta.id
                )));
            }
            for j in at..start {
                append(Source::Disk(j), self.index.key(j), self.index.at[j]);
            }
            at = end;
            let mut entries = Vec::new();
            for j in start..end {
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
                    let (off, len, _) = self.index.at[start];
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
        for j in at..self.block_count() {
            append(Source::Disk(j), self.index.key(j), self.index.at[j]);
        }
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
            "restored legacy key order. Older compactions could revert updates or undo deletes. Check against a backup or transaction log. Missing versions cannot be recovered from this store"
        );
        self.index = index;
        self.legacy = sources.into_boxed_slice();
        Ok(())
    }
}

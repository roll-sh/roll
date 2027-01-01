//! The rows of a modelled heap whose heap order isn't their keys' (an update moved some, an
//! insert filled free space), given in heap order from where they were read: the batches are
//! kept as the store filled them, the values by reference, and only the rows' positions are
//! put in order. The TIDs are dense, so that is a count of the rows of each page and one
//! pass, no sort.
use crate::catalog::heapsim::Tid;
use crate::error::Result;
use crate::storage::batch::{FillRows, RowBatch};
use std::ops::Range;
use std::sync::Arc;

/// Rows a batch holds (`Rows::at` finds a position's batch by it).
const BATCH: usize = 1024;

/// Rows as they were read.
pub(super) struct Rows {
    /// Each of `BATCH` rows but the last.
    batches: Vec<RowBatch>,
    len: usize,
}

impl Rows {
    /// Every row `fill` gives, asked for up to so many more in the batch until it adds none.
    pub fn read(mut fill: impl FnMut(&mut RowBatch, usize) -> Result<()>) -> Result<Rows> {
        let mut rows = Rows { batches: Vec::new(), len: 0 };
        loop {
            let mut b = RowBatch::default();
            // (A fill may give fewer than asked for with more to come.)
            loop {
                let had = b.len();
                if had == BATCH {
                    break;
                }
                fill(&mut b, BATCH - had)?;
                if b.len() == had {
                    break;
                }
            }
            debug_assert!(b.len() <= BATCH);
            rows.len += b.len();
            let last = b.len() < BATCH;
            if !b.is_empty() {
                rows.batches.push(b);
            }
            if last {
                return Ok(rows);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Each row's key and stored bytes, in the order read.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> + Clone + '_ {
        self.batches.iter().flat_map(|b| (0..b.len()).map(|i| b.get(i)))
    }
}

/// The rows' positions by their TIDs; rows without one after all others, rows of one TID (there
/// are none in a heap) as read.
pub(super) fn by_tid(tids: &[Option<Tid>]) -> Vec<u32> {
    let n = tids.len();
    let pages = tids.iter().flatten().map(|t| t.0 as usize + 1).max().unwrap_or(0);
    if pages > 4 * n + 1024 {
        // (Few rows left in a long heap.)
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by_key(|&i| (tids[i as usize].is_none(), tids[i as usize], i));
        return order;
    }
    // Where each page's rows start; those without a TID behind the last page's.
    let page = |t: &Option<Tid>| t.map_or(pages, |t| t.0 as usize);
    let mut start = vec![0u32; pages + 2];
    for t in tids {
        start[page(t) + 1] += 1;
    }
    for p in 0..=pages {
        start[p + 1] += start[p];
    }
    let mut order = vec![0u32; n];
    let mut next = start.clone();
    for (i, t) in tids.iter().enumerate() {
        let at = &mut next[page(t)];
        order[*at as usize] = i as u32;
        *at += 1;
    }
    // (A page's rows mostly went in as their keys rise.)
    for p in 0..pages {
        let on = &mut order[start[p] as usize..start[p + 1] as usize];
        if !on.is_sorted_by_key(|&i| (tids[i as usize], i)) {
            on.sort_unstable_by_key(|&i| (tids[i as usize], i));
        }
    }
    order
}

/// A run of rows in heap order (a parallel scan's chunk), a fill at a time.
pub(super) struct PlacedFill {
    rows: Arc<(Rows, Vec<u32>)>,
    at: Range<usize>,
}

impl PlacedFill {
    /// `rows` in `order`, cut into `n` runs.
    pub fn split(rows: Rows, order: Vec<u32>, n: usize) -> Vec<PlacedFill> {
        debug_assert_eq!(rows.len, order.len());
        let len = order.len();
        let rows = Arc::new((rows, order));
        let per = len.div_ceil(n.max(1)).max(1);
        (0..len).step_by(per).map(|i| PlacedFill { rows: rows.clone(), at: i..(i + per).min(len) }).collect()
    }
}

impl FillRows for PlacedFill {
    fn fill(&mut self, b: &mut RowBatch, max: usize) -> Result<()> {
        let to = self.at.end.min(self.at.start + max);
        let (rows, order) = &*self.rows;
        let mut same = None;
        for &i in &order[self.at.start..to] {
            let (from, i) = (i as usize / BATCH, i as usize % BATCH);
            b.push_from(&rows.batches[from], from, i, &mut same);
        }
        super::parscan::LIST_FILL_ROWS.fetch_add((to - self.at.start) as u64, std::sync::atomic::Ordering::Relaxed);
        self.at.start = to;
        Ok(())
    }
}

impl Iterator for PlacedFill {
    type Item = (Vec<u8>, bytes::Bytes);

    fn next(&mut self) -> Option<Self::Item> {
        let i = self.rows.1[self.at.clone()].first().copied()? as usize;
        self.at.start += 1;
        let b = &self.rows.0.batches[i / BATCH];
        Some((b.key(i % BATCH).to_vec(), b.value_bytes(i % BATCH)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_by_tid_are_the_sorted_ones() {
        let mut x = 88172645463325252u64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        for n in [0usize, 1, 2, 63, 1500] {
            // (Dense pages; every row on one; a long heap with few rows left.)
            for pages in [1u64, 9, 40, 3_000_000] {
                for none in [0u64, 5] {
                    let tids: Vec<Option<Tid>> = (0..n).map(|_| (none == 0 || rnd(none) > 0).then(|| (rnd(pages) as u32, rnd(291) as u16 + 1))).collect();
                    let mut want: Vec<u32> = (0..n as u32).collect();
                    want.sort_by_key(|&i| (tids[i as usize].is_none(), tids[i as usize]));
                    assert_eq!(by_tid(&tids), want, "{n} rows on {pages} pages, one in {none} without a TID");
                }
            }
        }
    }

    #[test]
    fn rows_come_as_placed() {
        struct Src(u32, u32);
        impl FillRows for Src {
            fn fill(&mut self, b: &mut RowBatch, max: usize) -> Result<()> {
                // (Fills of odd sizes, some rows copied, the rest of shared buffers.)
                let buf = bytes::Bytes::from((0..64u8).collect::<Vec<_>>());
                for _ in 0..max.min(301) {
                    if self.0 == self.1 {
                        break;
                    }
                    let k = self.0.to_be_bytes();
                    match self.0 % 5 {
                        0 => b.push_copy(&k, &k),
                        r => b.push_in(&k, &buf, r as usize, 7),
                    }
                    self.0 += 1;
                }
                Ok(())
            }
        }
        for n in [0u32, 1, 1024, 1025, 5000] {
            let mut src = Src(0, n);
            let rows = Rows::read(|b, max| src.fill(b, max)).unwrap();
            let want: Vec<(Vec<u8>, Vec<u8>)> = rows.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
            assert_eq!((rows.len(), want.len()), (n as usize, n as usize));
            let order: Vec<u32> = (0..n).filter(|i| i % 3 == 1).chain((0..n).filter(|i| i % 3 != 1)).collect();
            let mut got = Vec::new();
            for mut f in PlacedFill::split(rows, order.clone(), 7) {
                loop {
                    let mut b = RowBatch::default();
                    f.fill(&mut b, 200).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    got.extend((0..b.len()).map(|i| (b.get(i).0.to_vec(), b.get(i).1.to_vec())));
                }
            }
            assert!(got.iter().eq(order.iter().map(|&i| &want[i as usize])), "{n} rows");
        }
    }
}

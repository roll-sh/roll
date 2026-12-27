//! A hash join past hash_mem: nodeHash.c's hybrid hash join (the private, serial table).
//! The inner rows are counted as nodeHash counts them (HJTUPLE_OVERHEAD and the
//! MinimalTuple of the Hash's target list, the bucket array); a table past its space
//! doubles its batches (or, first, its space: ExecHashIncreaseBatchSize), keeps the rows of
//! its batch and writes the others to their batch's file, walking its dense chunks as
//! ExecHashIncreaseNumBatches does. Outer rows of later batches go to their batch's outer
//! file; each later batch is then loaded and probed in turn (ExecHashJoinNewBatch). So the
//! rows come out in PostgreSQL's order, and EXPLAIN ANALYZE's Buckets / Batches / Memory
//! Usage are its numbers. The skew table keeps the outer column's most common values'
//! inner rows in batch 0 until its buckets exceed their share of memory.

use super::pghash::JoinTable;
use super::spill::{RowReader, TempAcct, TempFile, put_tagged_raw, put_tagged_row};
use super::workmem::BLCKSZ;
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::types::Value;

const HJTUPLE_OVERHEAD: i64 = 16;
const HASH_CHUNK_SIZE: i64 = 32 * 1024;
const HASH_CHUNK_THRESHOLD: i64 = HASH_CHUNK_SIZE / 4;
/// MaxAllocSize / sizeof(HashJoinTuple).
const MAX_POINTERS: u64 = ((1 << 30) - 1) / 8;
/// The engine's buffer per batch file (a BufFile's is a block).
const FILE_BUF: usize = 8192;

pub const INNER: usize = 0;
pub const OUTER: usize = 1;

/// One of PostgreSQL's batch files (a BufFile of hash values and MinimalTuples): its rows
/// as chunks of the engine's spill file, and PostgreSQL's bytes.
struct BatchFile {
    chunks: Vec<(u64, u64)>,
    buf: Vec<u8>,
    acct: Option<TempAcct>,
    cleanup: std::rc::Rc<super::spill::TempCleanup>,
    bytes: u64,
    /// Tuples written.
    rows: u64,
}

impl Drop for BatchFile {
    fn drop(&mut self) {
        if let Some(acct) = self.acct.take() {
            acct.close_later(self.bytes, &self.cleanup);
        }
    }
}

/// The batch files, inner and outer per batch, in one file of the engine's.
#[derive(Default)]
struct Files {
    file: Option<TempFile>,
    batches: Vec<[Option<BatchFile>; 2]>,
    /// The last inner row saved (`Lead`).
    lead: Lead,
}

/// Whether `a` and `b` are one value: the same allocation of a string or a numeric (a joined
/// row's copy of its outer row's value), equal integers or dates, two NULLs. Values that are
/// the same encode alike and take the same bytes of a tuple.
pub(super) fn same_value(a: &Value, b: &Value) -> bool {
    use std::sync::Arc;
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => Arc::ptr_eq(x, y),
        (Value::Numeric(x), Value::Numeric(y)) => Arc::ptr_eq(x, y),
        (Value::Int4(x), Value::Int4(y)) => x == y,
        (Value::Int8(x), Value::Int8(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

/// The leading values of the last inner row saved to a batch file and their encoding: the
/// next row with the same ones (`same_value`) copies the bytes instead of encoding each value
/// again. A build side that is a nested loop gives each outer row's columns once per inner
/// row, the same `Arc`s, before the inner row's (TPC-H q02: six columns of supplier and
/// nation, 80 partsupp rows each, seven of eight rows written to a batch file). The values
/// tracked are those that stay from one row to the next: a place that differs in two rows
/// running ends them there (none left: every row is encoded whole, as before).
#[derive(Default)]
struct Lead {
    vals: Vec<Value>,
    /// Their encodings end to end, and where each ends.
    enc: Vec<u8>,
    ends: Vec<u32>,
    /// Where the row before differed (`usize::MAX`: nowhere).
    miss: usize,
    started: bool,
}

impl Lead {
    /// `put_tagged_row` of `row`.
    fn put(&mut self, buf: &mut Vec<u8>, tag: [u32; 2], row: &[Value]) {
        if self.started && self.vals.is_empty() {
            return put_tagged_row(buf, tag, row);
        }
        buf.extend_from_slice(&tag[0].to_le_bytes());
        buf.extend_from_slice(&tag[1].to_le_bytes());
        let start = buf.len();
        buf.extend_from_slice(&[0; 4]);
        crate::storage::sst::put_varint(buf, row.len() as u64);
        if !self.started {
            self.started = true;
            self.miss = usize::MAX;
            self.vals.resize(row.len(), Value::Null);
            self.ends.resize(row.len(), 0);
            self.track(0, row);
        }
        let k = self.vals.len().min(row.len());
        let m = self.vals[..k].iter().zip(row).take_while(|(a, b)| same_value(a, b)).count();
        if m < self.vals.len() {
            if m == self.miss {
                // (This place differs row after row: the values before it are the run's.)
                self.vals.truncate(m);
                self.ends.truncate(m);
            } else {
                self.miss = m;
                self.track(m, row);
            }
        } else {
            self.miss = usize::MAX;
        }
        let k = self.vals.len().min(row.len());
        buf.extend_from_slice(&self.enc[..self.ends[..k].last().map_or(0, |&e| e as usize)]);
        for v in &row[k..] {
            crate::storage::row::encode_value(buf, v);
        }
        let n = (buf.len() - start - 4) as u32;
        buf[start..start + 4].copy_from_slice(&n.to_le_bytes());
    }

    /// The tracked values from place `m` on become `row`'s.
    fn track(&mut self, m: usize, row: &[Value]) {
        self.enc.truncate(if m == 0 { 0 } else { self.ends[m - 1] as usize });
        for i in m..self.vals.len() {
            match row.get(i) {
                Some(v) => {
                    self.vals[i] = v.clone();
                    crate::storage::row::encode_value(&mut self.enc, v);
                    self.ends[i] = self.enc.len() as u32;
                }
                None => {
                    self.vals.truncate(i);
                    self.ends.truncate(i);
                    break;
                }
            }
        }
    }
}

impl Files {
    fn has(&self, batch: usize, side: usize) -> bool {
        self.batches.get(batch).is_some_and(|b| b[side].is_some())
    }

    /// ExecHashJoinSaveTuple: the file made at its first tuple.
    fn save(&mut self, batch: usize, side: usize, hash: u32, row: &[Value], tlen: i64, ctx: &ExecCtx) -> Result<()> {
        let Files { file, batches, lead } = self;
        if side != INNER {
            return save_with(file, batches, batch, side, tlen, ctx, |buf| put_tagged_row(buf, [hash, tlen as u32], row));
        }
        // (An inner row: its leading values' bytes copied when the row before had them. `lead`
        // borrowed apart from the files, not moved out and back each row: 13% of `save` in
        // TPC-H q02's build.)
        save_with(file, batches, batch, side, tlen, ctx, |buf| lead.put(buf, [hash, tlen as u32], row))
    }

    /// `save` of a row as its file had it (`RowReader::read_tagged_raw`).
    fn save_raw(&mut self, batch: usize, side: usize, hash: u32, enc: &[u8], tlen: i64, ctx: &ExecCtx) -> Result<()> {
        save_with(&mut self.file, &mut self.batches, batch, side, tlen, ctx, |buf| put_tagged_raw(buf, [hash, tlen as u32], enc))
    }

    /// A batch's file of `side`, rewound to be read (BufFileSeek flushes its buffer).
    fn take(&mut self, batch: usize, side: usize, ctx: &ExecCtx) -> Result<Option<BatchReader>> {
        let Some(mut f) = self.batches.get_mut(batch).and_then(|b| b[side].take()) else {
            return Ok(None);
        };
        f.acct.as_ref().unwrap().pg_size(f.bytes)?;
        f.acct.as_ref().unwrap().pg_read(f.bytes);
        if !f.buf.is_empty() {
            let file = match &mut self.file {
                Some(file) => file,
                None => self.file.insert(TempFile::create_raw(ctx)?),
            };
            push_chunk(&mut f.chunks, file.append(&f.buf)?);
            f.buf = Vec::new();
        }
        f.chunks.reverse();
        Ok(Some(BatchReader { f, cur: None }))
    }

    /// The tuples written to batch `batch`'s file of `side`.
    fn rows(&self, batch: usize, side: usize) -> u64 {
        self.batches.get(batch).and_then(|b| b[side].as_ref()).map_or(0, |f| f.rows)
    }

    /// The hash values of batch `batch`'s file of `side`, its rows passed over unread.
    fn hashes(&mut self, batch: usize, side: usize, ctx: &ExecCtx) -> Result<Vec<u32>> {
        let Some(f) = self.batches.get_mut(batch).and_then(|b| b[side].as_mut()) else {
            return Ok(Vec::new());
        };
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(TempFile::create_raw(ctx)?),
        };
        if !f.buf.is_empty() {
            push_chunk(&mut f.chunks, file.append(&f.buf)?);
            f.buf.clear();
        }
        let mut out = Vec::with_capacity(f.rows as usize);
        for &(s, e) in &f.chunks {
            let mut r = file.reader(s, e)?;
            while let Some((t, _)) = r.read_tagged_raw()? {
                out.push(t[0]);
            }
        }
        Ok(out)
    }

    fn close(&mut self, batch: usize, side: usize) -> Result<()> {
        if let Some(f) = self.batches.get_mut(batch).and_then(|b| b[side].take()) {
            // BufFileClose flushes even a skipped batch's buffered tail.
            f.acct.as_ref().unwrap().pg_size(f.bytes)?;
        }
        Ok(())
    }
}

/// `Files::save`'s writing of a row (`put` encodes it) to batch `batch`'s file of `side`: the
/// file made at its first tuple (ExecHashJoinSaveTuple).
fn save_with(file: &mut Option<TempFile>, batches: &mut Vec<[Option<BatchFile>; 2]>, batch: usize, side: usize, tlen: i64, ctx: &ExecCtx, put: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
    if batches.len() <= batch {
        batches.resize_with(batch + 1, Default::default);
    }
    let f = batches[batch][side].get_or_insert_with(|| BatchFile {
        chunks: Vec::new(),
        buf: Vec::new(),
        acct: Some(TempAcct::new(ctx)),
        cleanup: ctx.temp_cleanup.clone(),
        bytes: 0,
        rows: 0,
    });
    put(&mut f.buf);
    f.rows += 1;
    f.bytes += 4 + tlen as u64;
    // (BufFile writes its buffer out a block at a time.)
    f.acct.as_ref().unwrap().pg_size(f.bytes / BLCKSZ as u64 * BLCKSZ as u64)?;
    if f.buf.len() >= FILE_BUF {
        let tf = match &mut *file {
            Some(tf) => tf,
            None => file.insert(TempFile::create_raw(ctx)?),
        };
        push_chunk(&mut f.chunks, tf.append(&f.buf)?);
        f.buf.clear();
    }
    Ok(())
}

fn push_chunk(chunks: &mut Vec<(u64, u64)>, (s, e): (u64, u64)) {
    match chunks.last_mut() {
        Some(last) if last.1 == s => last.1 = e,
        _ => chunks.push((s, e)),
    }
}

/// A batch file read back (ExecHashJoinGetSavedTuple): (hash value, t_len, row). Closed
/// (its PostgreSQL file reported) when dropped.
pub struct BatchReader {
    /// (Its chunks, the next one last.)
    f: BatchFile,
    cur: Option<RowReader>,
}

impl BatchReader {
    /// The next row as stored, to `f`: its (hash value, t_len) and its encoding.
    fn next_with<T>(&mut self, files: &mut Files, mut f: impl FnMut([u32; 2], &[u8]) -> Result<T>) -> Result<Option<T>> {
        loop {
            if let Some(r) = &mut self.cur
                && let Some((tag, b)) = r.read_tagged_raw()?
            {
                return f(tag, b).map(Some);
            }
            let Some((s, e)) = self.f.chunks.pop() else { return Ok(None) };
            let file = files.file.as_mut().ok_or_else(|| crate::error::internal("hash join batch file missing"))?;
            self.cur = Some(file.reader(s, e)?);
        }
    }

    /// The next row, decoded into `row` (emptied first): its (hash value, t_len).
    fn next_into(&mut self, files: &mut Files, row: &mut Row) -> Result<Option<(u32, u32)>> {
        loop {
            if let Some(r) = &mut self.cur
                && let Some([h, len]) = r.read_tagged_row_into(row)?
            {
                return Ok(Some((h, len)));
            }
            let Some((s, e)) = self.f.chunks.pop() else { return Ok(None) };
            let file = files.file.as_mut().ok_or_else(|| crate::error::internal("hash join batch file missing"))?;
            self.cur = Some(file.reader(s, e)?);
        }
    }
}

/// Reloaded batches' inner rows kept as stored, no outer row able to match them (tests).
pub static KEPT_STORED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A Hash node's table (HashJoinTableData) and its batch files. `rows` are the batch's
/// inner rows in the order dense_alloc placed them since the table was last copied, which
/// is also the order they were pushed onto their buckets.
pub struct HashTable {
    pub nbuckets: u32,
    nbuckets_optimal: u32,
    pub nbuckets_original: u32,
    pub nbatch: u32,
    pub nbatch_original: u32,
    nbatch_outstart: u32,
    pub curbatch: u32,
    grow: bool,
    space_used: i64,
    space_allowed: i64,
    pub space_peak: i64,
    pub total_tuples: u64,
    pub rows: Vec<Row>,
    hashes: Vec<u32>,
    lens: Vec<u32>,
    /// A reloaded batch's rows no outer row of the batch can match, as their file had them
    /// (their `rows` empty): written as they are when they move to a later batch, never
    /// decoded (`new_batch`).
    stored: Vec<Option<Box<[u8]>>>,
    /// The build's end made the buckets anew (ExecHashIncreaseNumBuckets).
    rebucketed: bool,
    files: Files,
    /// The skew optimization's MCVs it may use, and its table while batch 0 runs.
    skew_mcvs: u32,
    skew: Option<Skew>,
    space_used_skew: i64,
    space_allowed_skew: i64,
}

/// ExecHashBuildSkewHash's table: buckets for the outer column's most common values' hash
/// values (open addressing over `slots`), their inner tuples kept apart from the main
/// table in batch 0.
struct Skew {
    slots: Vec<Option<usize>>,
    /// The buckets in the order they were made (skewBucketNums): the last goes first.
    buckets: Vec<SkewBucket>,
}

struct SkewBucket {
    hash: u32,
    slot: usize,
    /// (row, t_len), in the order they came (the chain's head last).
    tuples: Vec<(Row, u32)>,
}

/// SKEW_BUCKET_OVERHEAD.
const SKEW_BUCKET_OVERHEAD: i64 = 16;

impl HashTable {
    /// ExecHashTableCreate over the planner's estimate of the inner side.
    pub fn new(rows: f64, width: u32, useskew: bool, ctx: &ExecCtx) -> HashTable {
        let hash_bytes = super::pghash::hash_mem(ctx).floor();
        let (nb, nbatch, space, skew_mcvs) = crate::sql::joins::choose_hash_table_size(rows, width, hash_bytes, useskew);
        Self::sized(nb, nbatch, space, skew_mcvs)
    }

    /// A Parallel Hash's table when the participants' combined hash_mem holds it whole
    /// (ExecChooseHashTableSize's try_combined_hash_mem: one batch); None when it doesn't.
    pub fn new_shared(ph: &crate::sql::explain::ParallelHash, ctx: &ExecCtx) -> Option<HashTable> {
        let g = crate::sql::joins::JoinGucs::read(ctx);
        let (nb, nbatch, space) = crate::sql::joins::parallel_hash_table_space(ph.rows_total, ph.width, &g, ph.workers);
        (nbatch == 1).then(|| Self::sized(nb, 1, space, 0))
    }

    fn sized(nb: u32, nbatch: u32, space: f64, skew_mcvs: u32) -> HashTable {
        HashTable {
            nbuckets: nb,
            nbuckets_optimal: nb,
            nbuckets_original: nb,
            nbatch,
            nbatch_original: nbatch,
            nbatch_outstart: nbatch,
            curbatch: 0,
            grow: true,
            space_used: 0,
            space_allowed: space as i64,
            space_peak: 0,
            total_tuples: 0,
            rows: Vec::new(),
            hashes: Vec::new(),
            lens: Vec::new(),
            stored: Vec::new(),
            rebucketed: false,
            files: Files::default(),
            skew_mcvs,
            skew: None,
            space_used_skew: 0,
            space_allowed_skew: space as i64 * 2 / 100,
        }
    }

    /// Whether ExecHashTableCreate would set up the skew table (more than one batch, MCVs
    /// to use): then `build_skew` with the outer column's MCVs.
    pub fn wants_skew(&self) -> bool {
        self.nbatch > 1 && self.skew_mcvs > 0
    }

    /// ExecHashBuildSkewHash over the outer column's MCVs: (their hash values, their
    /// frequencies), most common first.
    pub fn build_skew(&mut self, mcvs: &[(u32, f32)]) {
        let n = (self.skew_mcvs as usize).min(mcvs.len());
        if n == 0 || mcvs[..n].iter().map(|m| m.1 as f64).sum::<f64>() < 0.01 {
            return;
        }
        let len = ((n + 1).next_power_of_two() << 2) as u32;
        let mut s = Skew { slots: vec![None; len as usize], buckets: Vec::new() };
        let bytes = len as i64 * 8 + n as i64 * 4;
        self.space_used += bytes;
        self.space_used_skew += bytes;
        self.space_peak = self.space_peak.max(self.space_used);
        for &(h, _) in &mcvs[..n] {
            let mut b = (h & (len - 1)) as usize;
            while let Some(i) = s.slots[b]
                && s.buckets[i].hash != h
            {
                b = (b + 1) & (len as usize - 1);
            }
            if s.slots[b].is_some() {
                continue;
            }
            s.slots[b] = Some(s.buckets.len());
            s.buckets.push(SkewBucket { hash: h, slot: b, tuples: Vec::new() });
            self.space_used += SKEW_BUCKET_OVERHEAD;
            self.space_used_skew += SKEW_BUCKET_OVERHEAD;
            self.space_peak = self.space_peak.max(self.space_used);
        }
        self.skew = Some(s);
    }

    /// ExecHashGetSkewBucket: the skew bucket of hash value `h`.
    pub fn skew_bucket(&self, h: u32) -> Option<usize> {
        let s = self.skew.as_ref()?;
        let len = s.slots.len();
        let mut b = h as usize & (len - 1);
        while let Some(i) = s.slots[b] {
            if s.buckets[i].hash == h {
                return Some(i);
            }
            b = (b + 1) & (len - 1);
        }
        None
    }

    /// ExecHashSkewTableInsert.
    fn skew_insert(&mut self, i: usize, row: Row, tlen: i64, ctx: &ExecCtx) -> Result<()> {
        self.skew.as_mut().unwrap().buckets[i].tuples.push((row, tlen as u32));
        let size = HJTUPLE_OVERHEAD + tlen;
        self.space_used += size;
        self.space_used_skew += size;
        self.space_peak = self.space_peak.max(self.space_used);
        while self.space_used_skew > self.space_allowed_skew && self.skew.is_some() {
            self.remove_next_skew_bucket(ctx)?;
        }
        if self.space_used > self.space_allowed {
            self.increase_batches(ctx)?;
        }
        Ok(())
    }

    /// ExecHashRemoveNextSkewBucket: the last bucket made goes, its tuples (head first) to
    /// the main table or their batch's file.
    fn remove_next_skew_bucket(&mut self, ctx: &ExecCtx) -> Result<()> {
        let s = self.skew.as_mut().unwrap();
        let b = s.buckets.pop().unwrap();
        s.slots[b.slot] = None;
        let batch = self.batch_of(b.hash);
        for (row, len) in b.tuples.into_iter().rev() {
            let size = HJTUPLE_OVERHEAD + len as i64;
            if batch == self.curbatch {
                self.rows.push(row);
                self.hashes.push(b.hash);
                self.lens.push(len);
                self.stored.push(None);
                self.space_used_skew -= size;
            } else {
                self.files.save(batch as usize, INNER, b.hash, &row, len as i64, ctx)?;
                self.space_used -= size;
                self.space_used_skew -= size;
            }
        }
        self.space_used -= SKEW_BUCKET_OVERHEAD;
        self.space_used_skew -= SKEW_BUCKET_OVERHEAD;
        if self.skew.as_ref().is_some_and(|s| s.buckets.is_empty()) {
            self.skew = None;
            self.space_used -= self.space_used_skew;
            self.space_used_skew = 0;
        }
        Ok(())
    }

    /// ExecHashGetBucketAndBatch's batch.
    pub fn batch_of(&self, hash: u32) -> u32 {
        if self.nbatch > 1 { hash.rotate_right(self.nbuckets.trailing_zeros()) & (self.nbatch - 1) } else { 0 }
    }

    /// A projected join with column keys, building a table in batches.
    /// For a lookup's run of matches keep one working row. Only the table
    /// and its skew buckets need owned copies.
    pub(super) fn build_projected(
        &mut self,
        node: &mut dyn super::Node,
        keys: &[usize],
        ktypes: &[crate::types::DataType],
        keep_nulls: bool,
        types: &[crate::types::DataType],
        order: &[usize],
        cat: &crate::catalog::Catalog,
        ctx: &ExecCtx,
    ) -> Result<()> {
        use crate::storage::row::encode_value;
        let hash = |row: &[Value]| {
            (keep_nulls || !keys.iter().any(|&c| row[c].is_null()))
                .then(|| super::pghash::combine_refs(keys.iter().map(|&c| &row[c]), ktypes, Some(cat)))
        };
        let mut lens = super::workmem::OrderLen::default();
        let mut enc = Vec::new();
        while let Some(mut row) = node.next(ctx)? {
            ctx.check()?;
            let Some(mut tail) = node.projected_tail() else {
                if let Some(h) = hash(&row) {
                    let len = lens.of(&row, types, order, ctx);
                    self.build_insert(row, h, len, ctx)?;
                }
                continue;
            };
            let outer = row.len() - tail.inner_width();
            let prefix = super::workmem::OrderPrefix::new(&row, outer, types, order, ctx);
            enc.clear();
            loop {
                if let Some(h) = hash(&row) {
                    let len = prefix.of(&row, types, order, ctx);
                    let batch = self.batch_of(h);
                    if batch == self.curbatch || self.skew_bucket(h).is_some() {
                        self.build_insert(row.clone(), h, len, ctx)?;
                    } else {
                        // The file uses row order, independently of the tuple's order.
                        // Encode its header and outer values once, on the first spill.
                        if enc.is_empty() {
                            crate::storage::sst::put_varint(&mut enc, row.len() as u64);
                            for v in &row[..outer] {
                                encode_value(&mut enc, v);
                            }
                        }
                        let start = enc.len();
                        for v in &row[outer..] {
                            encode_value(&mut enc, v);
                        }
                        self.files.save_raw(batch as usize, INNER, h, &enc, len, ctx)?;
                        enc.truncate(start);
                        self.total_tuples += 1;
                    }
                }
                if !tail.advance(&mut row, ctx)? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// MultiExecPrivateHash: an inner row (not one of a NULL key it drops).
    pub fn build_insert(&mut self, row: Row, hash: u32, tlen: i64, ctx: &ExecCtx) -> Result<()> {
        match self.skew_bucket(hash) {
            Some(i) => self.skew_insert(i, row, tlen, ctx)?,
            None => self.insert(row, hash, tlen, ctx)?,
        }
        self.total_tuples += 1;
        Ok(())
    }

    /// ExecHashTableInsert.
    fn insert(&mut self, row: Row, hash: u32, tlen: i64, ctx: &ExecCtx) -> Result<()> {
        self.insert_entry(row, None, hash, tlen, ctx)
    }

    /// `insert` of a row, or of one as stored (`stored`, its `row` empty).
    fn insert_entry(&mut self, row: Row, stored: Option<Box<[u8]>>, hash: u32, tlen: i64, ctx: &ExecCtx) -> Result<()> {
        let b = self.batch_of(hash);
        if b != self.curbatch {
            return match &stored {
                Some(enc) => self.files.save_raw(b as usize, INNER, hash, enc, tlen, ctx),
                None => self.files.save(b as usize, INNER, hash, &row, tlen, ctx),
            };
        }
        // (NTUP_PER_BUCKET exceeded by the tuples before this one, while there is one batch.)
        if self.nbatch == 1
            && self.total_tuples > self.nbuckets_optimal as u64
            && self.nbuckets_optimal <= i32::MAX as u32 / 2
            && self.nbuckets_optimal as u64 * 2 <= MAX_POINTERS
        {
            self.nbuckets_optimal *= 2;
        }
        self.rows.push(row);
        self.hashes.push(hash);
        self.lens.push(tlen as u32);
        self.stored.push(stored);
        self.space_used += HJTUPLE_OVERHEAD + tlen;
        self.space_peak = self.space_peak.max(self.space_used);
        if self.space_used + self.nbuckets_optimal as i64 * 8 > self.space_allowed {
            self.increase_batches(ctx)?;
        }
        Ok(())
    }

    /// ExecHashIncreaseNumBatches (with ExecHashIncreaseBatchSize first).
    fn increase_batches(&mut self, ctx: &ExecCtx) -> Result<()> {
        if !self.grow || self.nbatch as u64 > (i32::MAX as u64 / 2).min(((1 << 30) - 1) / 16) {
            return Ok(());
        }
        // (Doubling the table's space costs less than the batch files' buffers would.)
        if self.space_allowed <= self.nbatch as i64 * 2 * BLCKSZ {
            self.space_allowed *= 2;
            return Ok(());
        }
        self.nbatch *= 2;
        self.nbuckets = self.nbuckets_optimal;
        let order = chunk_walk(&self.lens);
        let mut rows = std::mem::take(&mut self.rows);
        let hashes = std::mem::take(&mut self.hashes);
        let lens = std::mem::take(&mut self.lens);
        let mut stored = std::mem::take(&mut self.stored);
        let mut freed = 0;
        for &i in &order {
            let (h, len) = (hashes[i], lens[i]);
            let row = std::mem::take(&mut rows[i]);
            let enc = stored.get_mut(i).and_then(Option::take);
            let b = self.batch_of(h);
            if b == self.curbatch {
                self.rows.push(row);
                self.hashes.push(h);
                self.lens.push(len);
                self.stored.push(enc);
            } else {
                match &enc {
                    Some(enc) => self.files.save_raw(b as usize, INNER, h, enc, len as i64, ctx)?,
                    None => self.files.save(b as usize, INNER, h, &row, len as i64, ctx)?,
                }
                self.space_used -= HJTUPLE_OVERHEAD + len as i64;
                freed += 1;
            }
        }
        // (All or none moved: tuples of one hash value, which more batches can't split.)
        if freed == 0 || freed == order.len() {
            self.grow = false;
        }
        Ok(())
    }

    /// The end of MultiExecPrivateHash: the buckets grown to their optimal count, and the
    /// bucket array counted.
    pub fn finish_build(&mut self) {
        if self.nbuckets != self.nbuckets_optimal {
            self.nbuckets = self.nbuckets_optimal;
            self.rebucketed = true;
        }
        self.space_used += self.nbuckets as i64 * 8;
        self.space_peak = self.space_peak.max(self.space_used);
        self.nbatch_outstart = self.nbatch;
    }

    /// Whether rows go to batch files (now or later batches are left).
    pub fn batched(&self) -> bool {
        self.nbatch > 1
    }

    /// The batch's rows (the main table's, then the skew buckets') and their bucket chains
    /// (the order of matches and of unmatched inner rows), taken out of the table, and which
    /// rows were decoded (None: all; the others match no outer row of the batch).
    pub fn take_batch(&mut self) -> (Vec<Row>, JoinTable, Option<Vec<bool>>) {
        let stored = std::mem::take(&mut self.stored);
        let mut decoded = stored.iter().any(Option::is_some).then(|| stored.iter().map(Option::is_none).collect::<Vec<bool>>());
        let seq: Vec<usize> = if self.rebucketed { chunk_walk(&self.lens) } else { (0..self.rows.len()).collect() };
        let mut table = JoinTable::flat(self.nbuckets, seq.into_iter().map(|i| (i, self.hashes[i])));
        let mut rows = std::mem::take(&mut self.rows);
        if let Some(s) = &mut self.skew {
            let mut chains = Vec::with_capacity(s.buckets.len());
            for b in &mut s.buckets {
                let start = rows.len();
                rows.extend(b.tuples.drain(..).map(|(r, _)| r));
                chains.push((start..rows.len()).rev().collect());
            }
            table = table.with_skew(chains);
        }
        if let Some(d) = &mut decoded {
            d.resize(rows.len(), true);
        }
        (rows, table, decoded)
    }

    /// An outer row of a later batch, to that batch's outer file.
    pub fn save_outer(&mut self, batch: u32, hash: u32, row: &[Value], tlen: i64, ctx: &ExecCtx) -> Result<()> {
        self.files.save(batch as usize, OUTER, hash, row, tlen, ctx)
    }

    /// The next row of a batch file: (hash value, t_len, row).
    pub fn read(&mut self, r: &mut BatchReader) -> Result<Option<(u32, u32, Row)>> {
        let mut row = Vec::new();
        Ok(self.read_into(r, &mut row)?.map(|(h, len)| (h, len, row)))
    }

    /// The next row of a batch file, decoded into `row` (a vector a row before held): its
    /// (hash value, t_len).
    pub fn read_into(&mut self, r: &mut BatchReader, row: &mut Row) -> Result<Option<(u32, u32)>> {
        r.next_into(&mut self.files, row)
    }

    /// ExecHashJoinNewBatch: the next batch with work, its inner rows loaded (None: no
    /// more), and its outer file to probe with.
    pub fn new_batch(&mut self, fill_outer: bool, fill_inner: bool, ctx: &ExecCtx) -> Result<Option<Option<BatchReader>>> {
        let nbatch = self.nbatch as usize;
        let mut cur = self.curbatch as usize;
        if cur > 0 {
            self.files.close(cur, OUTER)?;
        } else {
            // (The skew table is batch 0's only.)
            self.skew = None;
            self.space_used_skew = 0;
        }
        cur += 1;
        while cur < nbatch && (!self.files.has(cur, OUTER) || !self.files.has(cur, INNER)) {
            let (o, i) = (self.files.has(cur, OUTER), self.files.has(cur, INNER));
            if (o && fill_outer)
                || (i && fill_inner)
                || (i && nbatch != self.nbatch_original as usize)
                || (o && nbatch != self.nbatch_outstart as usize)
            {
                break;
            }
            self.files.close(cur, INNER)?;
            self.files.close(cur, OUTER)?;
            cur += 1;
        }
        if cur >= nbatch {
            return Ok(None);
        }
        self.curbatch = cur as u32;
        // ExecHashTableReset.
        self.rows.clear();
        self.hashes.clear();
        self.lens.clear();
        self.stored.clear();
        self.space_used = 0;
        self.rebucketed = false;
        // A batch of a few outer rows: only the inner rows of their hash values can match,
        // the others are kept as stored, never decoded (none is returned unmatched). The
        // outer file's hash values are read first, its rows passed over.
        let few = !fill_inner && self.files.rows(cur, OUTER) * 4 < self.files.rows(cur, INNER);
        let matchable: Option<std::collections::HashSet<u32>> =
            if few { Some(self.files.hashes(cur, OUTER, ctx)?.into_iter().collect()) } else { None };
        if let Some(mut r) = self.files.take(cur, INNER, ctx)? {
            let entry = |[h, len]: [u32; 2], b: &[u8]| -> Result<(u32, u32, Row, Option<Box<[u8]>>)> {
                Ok(match &matchable {
                    Some(m) if !m.contains(&h) => {
                        KEPT_STORED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        (h, len, Vec::new(), Some(b.into()))
                    }
                    _ => {
                        let mut row = Vec::new();
                        super::spill::decode_spilled(b, &mut row)?;
                        (h, len, row, None)
                    }
                })
            };
            while let Some((h, len, row, stored)) = r.next_with(&mut self.files, entry)? {
                ctx.check()?;
                self.insert_entry(row, stored, h, len as i64, ctx)?;
            }
        }
        Ok(Some(self.files.take(cur, OUTER, ctx)?))
    }

    /// EXPLAIN ANALYZE's numbers (HashInstrumentation).
    pub fn stats(&self) -> super::HashStats {
        super::HashStats {
            nbuckets: self.nbuckets,
            nbuckets_original: self.nbuckets_original,
            nbatch: self.nbatch,
            nbatch_original: self.nbatch_original,
            space_peak: self.space_peak as u64,
            tuples: self.total_tuples,
        }
    }
}

/// The tuples of `lens` (t_len, in the order dense_alloc placed them) in the order a walk
/// of the table's chunks meets them: the newest chunk first, a tuple over the chunk
/// threshold in a chunk of its own second in the list.
fn chunk_walk(lens: &[u32]) -> Vec<usize> {
    // (The list's head last: each chunk's tuples and the room left in it.)
    let mut list: Vec<(Vec<u32>, i64)> = Vec::new();
    for (i, &len) in lens.iter().enumerate() {
        let size = super::workmem::maxalign(HJTUPLE_OVERHEAD + len as i64);
        if size > HASH_CHUNK_THRESHOLD {
            let at = list.len().saturating_sub(1);
            list.insert(at, (vec![i as u32], 0));
            continue;
        }
        match list.last_mut() {
            Some((ts, room)) if *room >= size => {
                ts.push(i as u32);
                *room -= size;
            }
            _ => list.push((vec![i as u32], HASH_CHUNK_SIZE - size)),
        }
    }
    list.iter().rev().flat_map(|(ts, _)| ts.iter().map(|&i| i as usize)).collect()
}

/// EXPLAIN ANALYZE's Memory Usage (kB) of a Parallel Hash of `nbuckets` buckets (at first
/// `nbuckets_original`) in `nbatch` batches, over its inner tuples, (hash value, t_len) in the
/// order they were hashed, a list a build: the largest batch (ExecHashTableDetachBatch's
/// spacePeak), its chunks' bytes and the bucket array. Each participant fills 32 kB chunks of
/// its own (ExecParallelHashTupleAlloc; a tuple past the threshold takes a chunk of its own
/// size); one chunk more for batch 0, which `participants` build together (their partly
/// filled last chunks). One batch that grew its buckets counts half of each new bucket array
/// (ExecParallelHashIncreaseNumBuckets). PostgreSQL 18.6 itself prints one chunk more or
/// fewer from run to run, as its participants happen to share the tuples.
pub fn parallel_memory_kb(builds: &[std::sync::Arc<[(u32, u32)]>], nbuckets: u64, nbuckets_original: u64, nbatch: u64, participants: u64) -> u64 {
    /// HASH_CHUNK_HEADER_SIZE.
    const HEADER: u64 = 32;
    const CHUNK: u64 = HASH_CHUNK_SIZE as u64;
    let shift = nbuckets.trailing_zeros();
    let mut peak = 0;
    for tuples in builds {
        // (Each batch's bytes, and the room left in its chunk.)
        let mut batches = vec![(0u64, 0u64); nbatch.max(1) as usize];
        for &(h, len) in tuples.iter() {
            let b = if nbatch > 1 { (h.rotate_right(shift) & (nbatch as u32 - 1)) as usize } else { 0 };
            let size = super::workmem::maxalign(HJTUPLE_OVERHEAD + len as i64) as u64;
            let (bytes, room) = &mut batches[b];
            if size > HASH_CHUNK_THRESHOLD as u64 {
                *bytes += size + HEADER;
            } else if *room >= size {
                *room -= size;
            } else {
                *bytes += CHUNK;
                *room = CHUNK - HEADER - size;
            }
        }
        if participants > 1 && batches[0].0 > CHUNK {
            batches[0].0 += CHUNK;
        }
        if nbatch <= 1 {
            let mut n = nbuckets_original.max(1);
            while n < nbuckets {
                n *= 2;
                batches[0].0 += n * 8 / 2;
            }
        }
        peak = peak.max(batches.iter().map(|b| b.0).max().unwrap_or(0));
    }
    (peak + nbuckets * 8).div_ceil(1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// `Lead::put` writes what `put_tagged_row` writes, whatever the rows share: runs of rows
    /// with the same leading values (the same allocations), a run's values changing, a place
    /// that differs row after row, rows sharing nothing, a NULL, a value `same_value` doesn't
    /// compare, a shorter row.
    #[test]
    fn lead_rows_are_put_tagged_rows() {
        let text = |s: &str| Value::Text(Arc::from(s));
        let num = |i: i64| Value::Numeric(Arc::new(crate::types::numeric::Numeric::from_i64(i)));
        let mut rows: Vec<Vec<Value>> = Vec::new();
        for outer in 0..6i64 {
            let (a, b, c) = (text(&format!("supplier {outer}")), num(outer * 1000 + 7), text("a comment of some length"));
            for inner in 0..5i64 {
                let lead = if outer == 3 { Value::Null } else { a.clone() };
                rows.push(vec![lead, b.clone(), Value::Int4(outer as i32), c.clone(), Value::Int4(inner as i32), num(inner)]);
            }
        }
        // (Equal strings of other allocations, a float in the lead, a shorter row.)
        for i in 0..4 {
            rows.push(vec![text("same"), Value::Float8(1.5), Value::Int4(i), text("same"), Value::Int4(i), num(1)]);
        }
        rows.push(vec![text("short"), Value::Int4(1)]);
        rows.push(vec![text("short"), Value::Int4(1)]);
        for start in [0, 7, 30] {
            let mut lead = Lead::default();
            for (i, r) in rows[start..].iter().enumerate() {
                let (mut a, mut b) = (Vec::new(), Vec::new());
                lead.put(&mut a, [i as u32, 40], r);
                put_tagged_row(&mut b, [i as u32, 40], r);
                assert_eq!(a, b, "row {} from {start}", start + i);
            }
        }
        // (Rows that share nothing: every row whole from the third on.)
        let mut lead = Lead::default();
        for i in 0..5 {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            let r = vec![Value::Int4(i), text("x")];
            lead.put(&mut a, [1, 2], &r);
            put_tagged_row(&mut b, [1, 2], &r);
            assert_eq!(a, b);
        }
        assert!(lead.started && lead.vals.is_empty());
    }
}

//! Hashed grouping sets past hash_mem: nodeAgg's spilling over several hash tables. The
//! tables' memory is counted together (hash_agg_check_limits: the meta context holding every
//! table's bucket array, the tuple context, the per-tuple context); once a new group takes
//! them past the limits every table is in spill mode: a row of a group not in a table goes
//! to that table's partitions (hash_agg_enter_spill_mode gives each set its own, sized for
//! its estimated groups). When the input ends the tables' groups come out, then each
//! partition in turn (the last made first) is aggregated afresh as a batch of its one set,
//! which may spill again into partitions of the next hash bits.
//!
//! Nothing here is shared with `hashspill` (one table, the GROUP BY's and DISTINCT's): its
//! functions and `workmem`'s tape set have one caller each, inlined into `AggNode::run`,
//! and a second caller would compile that function differently (HANDOFF "Query memory,
//! round 10"). So the HyperLogLog, the logical tape set and the limits are written again
//! here; what is called from both has several callers already (`TempFile`, `Blocks`, the
//! tuple lengths).

use super::spill::{RowReader, TempFile};
use super::workmem::{self, HashAggMem};
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::types::{DataType, Value};

/// HASHAGG_READ_BUFFER_SIZE / HASHAGG_WRITE_BUFFER_SIZE, the HyperLogLog width.
const BUF: i64 = 8192;
const HLL_BITS: u32 = 5;
/// The engine's write buffer per partition.
const PART_BUF: usize = 16 << 10;
/// logtape.c's bytes of data a block (TapeBlockPayloadSize).
const TAPE_DATA: i64 = workmem::BLCKSZ - 16;

/// PostgreSQL's hyperloglog.c (initHyperLogLog of width 5, addHyperLogLog, estimate).
#[derive(Clone, Default)]
struct Card([u8; 32]);

impl Card {
    fn add(&mut self, hash: u32) {
        let index = (hash >> (32 - HLL_BITS)) as usize;
        let x = hash << HLL_BITS;
        let b = 32 - HLL_BITS;
        let rho = if x == 0 { b + 1 } else { (x.leading_zeros() + 1).min(b + 1) };
        self.0[index] = self.0[index].max(rho as u8);
    }

    fn estimate(&self) -> f64 {
        let m = 32.0;
        let sum: f64 = self.0.iter().map(|&r| 1.0 / 2f64.powi(r as i32)).sum();
        let mut result = 0.697 * m * m / sum;
        let p32 = 4294967296.0;
        if result <= 2.5 * m {
            let zeros = self.0.iter().filter(|&&r| r == 0).count();
            if zeros != 0 {
                result = m * (m / zeros as f64).ln();
            }
        } else if result > p32 / 30.0 {
            result = -p32 * (1.0 - result / p32).ln();
        }
        result
    }
}

/// logtape.c's block numbers for the node's tape set (every set's partitions are tapes of
/// one set): each tape takes block numbers in runs of 8 doubling to 128, the lowest free
/// ones first; a block read back is freed at once; the file is as big as its highest block
/// written (LogicalTapeSetBlocks, what "Disk Usage" shows).
#[derive(Default)]
struct Blocks {
    allocated: i64,
    free: std::collections::BinaryHeap<std::cmp::Reverse<i64>>,
    /// nBlocksWritten.
    written: i64,
}

/// One tape of the set.
#[derive(Default)]
struct Tape {
    /// The preallocated block numbers, the next one last, and the list's size.
    prealloc: Vec<i64>,
    size: usize,
    /// The block being filled and its bytes.
    cur: Option<i64>,
    used: i64,
    /// Its blocks, in order, and how many have been read (and freed).
    blocks: Vec<i64>,
    read: usize,
    consumed: i64,
}

impl Blocks {
    fn next_block(&mut self, t: &mut Tape) -> i64 {
        if t.prealloc.is_empty() {
            t.size = if t.size == 0 { 8 } else { (t.size * 2).min(128) };
            t.prealloc = (0..t.size)
                .map(|_| match self.free.pop() {
                    Some(std::cmp::Reverse(b)) => b,
                    None => {
                        self.allocated += 1;
                        self.allocated - 1
                    }
                })
                .collect();
            t.prealloc.reverse();
        }
        t.prealloc.pop().unwrap()
    }

    /// `n` bytes written to tape `t` (LogicalTapeWrite: a full block goes out when more
    /// comes).
    fn write(&mut self, t: &mut Tape, n: i64) {
        if t.cur.is_none() {
            t.cur = Some(self.next_block(t));
        }
        t.used += n;
        while t.used > TAPE_DATA {
            let next = self.next_block(t);
            let cur = t.cur.replace(next).unwrap();
            self.written = self.written.max(cur + 1);
            t.blocks.push(cur);
            t.used -= TAPE_DATA;
        }
    }

    /// LogicalTapeRewindForRead: the last block written, the unused preallocated numbers
    /// freed.
    fn rewind(&mut self, t: &mut Tape) {
        if let Some(c) = t.cur.take()
            && t.used > 0
        {
            self.written = self.written.max(c + 1);
            t.blocks.push(c);
        }
        for b in t.prealloc.drain(..) {
            self.free.push(std::cmp::Reverse(b));
        }
        t.size = 0;
    }

    /// `n` bytes read back from tape `t`: each block freed as it is read into the buffer.
    fn read(&mut self, t: &mut Tape, n: i64) {
        while t.read < t.blocks.len() && t.consumed + n > t.read as i64 * TAPE_DATA {
            self.free.push(std::cmp::Reverse(t.blocks[t.read]));
            t.read += 1;
        }
        t.consumed += n;
    }
}

struct Part {
    chunks: Vec<(u64, u64)>,
    buf: Vec<u8>,
    card: Card,
    /// PostgreSQL's bytes on its tape (0: no row).
    pg: i64,
    tape: Tape,
}

/// One table's partitions (a HashAggSpill): chosen by `mask` of the hash, shifted.
#[derive(Default)]
struct Parts {
    parts: Vec<Part>,
    shift: u32,
    mask: u32,
}

/// A partition's rows, read back as a batch of its set: its chunks in order.
pub struct Batch {
    /// The table (grouping set) its rows are aggregated in.
    pub table: usize,
    chunks: std::collections::VecDeque<(u64, u64)>,
    cur: Option<RowReader>,
    used_bits: u32,
    input_card: f64,
    pg: i64,
    tape: Tape,
}

pub struct SetsSpill {
    pub mem: HashAggMem,
    /// Groups not in a table go to its partitions (hash_spill_mode).
    pub spilling: bool,
    file: Option<TempFile>,
    /// Each table's partitions: every table's while the input is read, the batch's table's
    /// while a batch is.
    parts: Vec<Parts>,
    /// The groups each table's partitions are made for: the planner's estimate of its set
    /// (the input), the batch's cardinality (a batch).
    cards: Vec<f64>,
    /// The batches left, the last one next (hash_batches).
    batches: Vec<Batch>,
    batches_used: u64,
    /// Of the batch running: its hash bits used.
    used_bits: u32,
    entry_size: f64,
    hash_mem: f64,
    /// The input's columns the aggregation reads (the others go to disk as NULLs), and
    /// their types.
    need: Vec<bool>,
    types: Vec<DataType>,
    tapes: Blocks,
    disk_peak: i64,
    /// The meta context (`HashAggMem::meta` is its total): each table's bucket array as
    /// last counted, in slots; the context's own blocks (the tables' structures and the
    /// bucket arrays up to aset.c's chunk limit); and the arrays past it, a block each.
    slots: Vec<u64>,
    own: workmem::Blocks,
    big: Vec<i64>,
}

/// What a hash table's own structures take of the meta context (BuildTupleHashTable: the
/// table, its hash and equality expressions, its slot and descriptor), and its expression
/// context, a child of the meta context with a first block of its own. PostgreSQL 18.6's
/// "Memory Usage" of 1, 2, 3, 4 and 8 tables of a few groups each: 32, 40, 56, 64, 112 kB
/// (8 kB each the tuple and per-tuple contexts): 8 kB a table, and the context's own blocks
/// 8, 8, 16, 16, 32 kB.
const TABLE_STRUCTS: i64 = 3200;
const TABLE_EXPR_CONTEXT: i64 = 8192;

impl SetsSpill {
    /// The tables of sets estimated at `groups` groups each, made with `slots` buckets each,
    /// an entry `entry_size` bytes (hash_agg_entry_size): the limits are
    /// hash_agg_set_limits' for all their groups.
    pub fn new(mem: HashAggMem, entry_size: f64, groups: Vec<f64>, slots: &[u64], hash_mem: f64, need: Vec<bool>, types: Vec<DataType>) -> SetsSpill {
        let n = groups.len();
        let mut s = SetsSpill {
            mem,
            spilling: false,
            file: None,
            parts: (0..n).map(|_| Parts::default()).collect(),
            batches: Vec::new(),
            batches_used: 1,
            used_bits: 0,
            entry_size,
            hash_mem,
            need,
            types,
            tapes: Blocks::default(),
            disk_peak: 0,
            slots: vec![0; n],
            own: workmem::Blocks::aset(8 << 20),
            big: vec![0; n],
            cards: Vec::new(),
        };
        for (table, &sl) in slots.iter().enumerate() {
            s.own.alloc(TABLE_STRUCTS);
            s.array(table, sl);
        }
        s.set_limits(groups.iter().sum());
        s.cards = groups;
        s
    }

    /// Table `table`'s bucket array is (now) `slots` big (tuplehash_create, SH_GROW): a chunk
    /// of the meta context's blocks up to aset.c's chunk limit (the one it replaces goes to
    /// a free list, not back), a block of its own past it (the one it replaces freed).
    fn array(&mut self, table: usize, slots: u64) {
        self.slots[table] = slots;
        let arr = slots as i64 * 16;
        if arr > 8192 {
            self.big[table] = arr + 48;
        } else {
            self.own.alloc(workmem::aset_chunk(arr));
        }
        self.mem.meta = self.own.allocated + TABLE_EXPR_CONTEXT * self.slots.len() as i64 + self.big.iter().sum::<i64>();
    }

    /// hash_choose_num_partitions: (partitions, their bits).
    fn num_partitions(&self, groups: f64) -> (usize, u32) {
        let limit = (self.hash_mem * 0.25 - BUF as f64) / BUF as f64;
        let mut d = 1.0 + 1.5 * groups * self.entry_size / self.hash_mem;
        if d > limit {
            d = limit;
        }
        let n = d.clamp(4.0, 1024.0) as u32;
        // (my_log2 rounds up.)
        let mut bits = 31 - n.leading_zeros();
        if n > 1 << bits {
            bits += 1;
        }
        if bits + self.used_bits >= 32 {
            bits = 32 - self.used_bits;
        }
        (1 << bits, bits)
    }

    /// hash_agg_set_limits for `groups` groups coming (the input's, a batch's).
    fn set_limits(&mut self, groups: f64) {
        let hm = self.hash_mem;
        let e = self.entry_size;
        if groups * e <= hm {
            self.mem.mem_limit = hm as i64;
            self.mem.ngroups_limit = (hm / e) as u64;
            return;
        }
        let (n, _) = self.num_partitions(groups);
        let partition_mem = (BUF + BUF * n as i64) as f64;
        let limit = if hm > 4.0 * partition_mem { hm - partition_mem } else { hm * 0.75 };
        self.mem.mem_limit = limit as i64;
        self.mem.ngroups_limit = if limit > e { (limit / e) as u64 } else { 1 };
    }

    /// A new group in table `table` (its tuple `tuple_len` bytes, the table's bucket array
    /// `slots` big): counted, and the node goes into spill mode when the tables are past a
    /// limit (initialize_hash_entry, hash_agg_check_limits).
    pub fn new_group(&mut self, table: usize, tuple_len: i64, slots: u64) {
        if self.slots[table] != slots {
            self.array(table, slots);
        }
        let m = &mut self.mem;
        m.entries.alloc(workmem::maxalign(tuple_len + m.additional));
        for &c in &m.trans_chunks {
            m.tvals.alloc(c);
        }
        m.ngroups += 1;
        if m.total() > m.mem_limit || m.ngroups > m.ngroups_limit {
            self.spilling = true;
        }
    }

    /// hashagg_spill_tuple: a row of a group not in table `table`, its key hashing to `hash`.
    pub fn spill(&mut self, table: usize, hash: u32, row: &Row, ctx: &ExecCtx) -> Result<()> {
        if self.parts[table].parts.is_empty() {
            // hashagg_spill_init.
            let (n, bits) = self.num_partitions(self.cards[table]);
            let shift = 32 - self.used_bits - bits;
            self.parts[table] = Parts {
                parts: (0..n)
                    .map(|_| Part { chunks: Vec::new(), buf: Vec::new(), card: Card::default(), pg: 0, tape: Tape::default() })
                    .collect(),
                shift,
                mask: if shift < 32 { ((n as u32) - 1) << shift } else { 0 },
            };
            if self.file.is_none() {
                self.file = Some(TempFile::create(ctx)?);
            }
        }
        let ps = &mut self.parts[table];
        let p = if ps.shift < 32 { ((hash & ps.mask) >> ps.shift) as usize } else { 0 };
        // (Columns past the mask's end aren't read either.)
        let masked: Row = row
            .iter()
            .enumerate()
            .map(|(i, v)| if self.need.get(i).copied().unwrap_or(false) { v.clone() } else { Value::Null })
            .collect();
        let pg = 4 + workmem::minimal_tuple_len(&masked, &self.types, ctx);
        let part = &mut ps.parts[p];
        part.card.add(crate::catalog::hashidx::hash_uint32(hash));
        part.pg += pg;
        super::spill::put_tagged_row(&mut part.buf, [pg as u32, 0], &masked);
        self.tapes.write(&mut part.tape, pg);
        let file = self.file.as_mut().unwrap();
        if part.buf.len() >= PART_BUF {
            let c = file.append(&part.buf)?;
            part.chunks.push(c);
            part.buf.clear();
        }
        file.pg_size((self.tapes.written * workmem::BLCKSZ) as u64)
    }

    /// The input (or a batch, `from_tape`) ended: the tables' partitions become batches, in
    /// the tables' order (hashagg_finish_initial_spills, hashagg_spill_finish), and the
    /// metrics are updated (hash_agg_update_metrics).
    pub fn end_input(&mut self, from_tape: bool) -> Result<()> {
        let mut nparts = 0;
        for table in 0..self.parts.len() {
            let ps = std::mem::take(&mut self.parts[table]);
            nparts += ps.parts.len() as i64;
            let used_bits = 32 - ps.shift;
            for mut part in ps.parts {
                if part.pg == 0 {
                    continue;
                }
                if !part.buf.is_empty() {
                    let c = self.file.as_mut().unwrap().append(&part.buf)?;
                    part.chunks.push(c);
                }
                self.tapes.rewind(&mut part.tape);
                self.batches.push(Batch {
                    table,
                    chunks: part.chunks.into(),
                    cur: None,
                    used_bits,
                    input_card: part.card.estimate(),
                    pg: part.pg,
                    tape: part.tape,
                });
                self.batches_used += 1;
            }
        }
        let m = &mut self.mem;
        m.peak = m.peak.max(m.total() + nparts * BUF + if from_tape { BUF } else { 0 });
        if m.ngroups > 0 {
            self.entry_size = 16.0 + m.tvals.allocated as f64 / m.ngroups as f64;
        }
        let blocks = self.tapes.written;
        self.disk_peak = self.disk_peak.max(blocks * workmem::BLCKSZ / 1024);
        if let Some(f) = &self.file {
            f.pg_size((blocks * workmem::BLCKSZ) as u64)?;
        }
        self.spilling = false;
        Ok(())
    }

    /// The next batch to aggregate (agg_refill_hash_table): every table emptied, the limits
    /// set for the batch's groups.
    pub fn next_batch(&mut self) -> Option<Batch> {
        let b = self.batches.pop()?;
        self.used_bits = b.used_bits;
        self.cards[b.table] = b.input_card;
        self.set_limits(b.input_card);
        let m = &mut self.mem;
        m.entries.reset();
        m.tvals.reset();
        m.ngroups = 0;
        if let Some(f) = &self.file {
            f.pg_read(b.pg as u64);
        }
        Some(b)
    }

    /// The next row of batch `b` (its tape's blocks freed as they are read).
    pub fn read(&mut self, b: &mut Batch) -> Result<Option<Row>> {
        loop {
            if let Some(r) = &mut b.cur
                && let Some(([pg, _], row)) = r.read_tagged_row()?
            {
                self.tapes.read(&mut b.tape, pg as i64);
                return Ok(Some(row));
            }
            let Some((s, e)) = b.chunks.pop_front() else { return Ok(None) };
            b.cur = Some(self.file.as_mut().unwrap().reader(s, e)?);
        }
    }

    /// EXPLAIN ANALYZE's "Batches: N  Memory Usage: NkB  Disk Usage: NkB".
    pub fn stats(&self) -> (u64, u64, u64) {
        let peak = self.mem.peak.max(self.mem.total());
        (self.batches_used, (peak as u64).div_ceil(1024), self.disk_peak as u64)
    }
}

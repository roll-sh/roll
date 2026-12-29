//! Kept rows whose texts lie in the blocks they were read from: which of them are copied out.
//!
//! A text that was read is a part of its block and keeps all of it. Where most of a block is kept anyway, as when a whole table
//! is sorted, its texts stay there: a copy of each would take longer than the sort. Where few of them are, they get memory of
//! their own, or each would hold a block and count itself alone. What stays counts the rest of its block too, once.
//!
//! Nothing says which block a text is from. But those of one block lie within its length of each other, and rows come out of a
//! scan block after block. (What lies beside a block by chance, an earlier copy or another block, may pass for a part of it.
//! Then one is kept that needn't be, and never one for each row.)

use super::work::Charge;
use bytes::Bytes;
use mysql_types::{Result, Row, Value};

/// What a block has, about: it ends behind the value that fills it. A longer text isn't in one.
const BLOCK: usize = 32 << 10;

/// Rows of so many blocks are gathered before they are looked at. So much isn't counted meanwhile.
const BLOCKS: usize = 32;

/// A key and its row.
type Pair = (Row, Row);

/// Rows that were pushed and not looked at yet: the last ones.
#[derive(Default)]
pub struct Near {
    from: usize,
    blocks: usize,
    /// Where the texts of the last row lie.
    last: Vec<usize>,
    /// What is counted for the blocks that are kept, beside the texts in them.
    beside: usize,
}

impl Near {
    /// The last of `rows` was just pushed. (Only the row's texts are asked where they lie: a key is made of the row that comes
    /// with it, or was taken in before. One whose text is from elsewhere would hold blocks that nobody sees here.)
    pub fn pushed(&mut self, rows: &mut [Pair], charge: &mut Charge) -> Result<()> {
        let Some((_, row)) = rows.last() else { return Ok(()) };
        for (n, b) in row.iter().filter_map(text).enumerate() {
            let at = b.as_ptr().addr();
            match self.last.get_mut(n) {
                Some(last) => self.blocks += (std::mem::replace(last, at).abs_diff(at) >= BLOCK) as usize,
                None => self.last.push(at),
            }
        }
        if self.blocks >= BLOCKS { self.look(rows, charge) } else { Ok(()) }
    }

    /// Those that weren't looked at yet. (Before they are put in another order.)
    pub fn look(&mut self, rows: &mut [Pair], charge: &mut Charge) -> Result<()> {
        let beside = leave_few(rows.get_mut(self.from..).unwrap_or_default());
        self.looked(rows.len(), self.beside + beside, charge)
    }

    /// All of them: others are gone, with whom they shared their blocks.
    pub fn look_again(&mut self, rows: &mut [Pair], charge: &mut Charge) -> Result<()> {
        let beside = leave_few(rows);
        self.looked(rows.len(), beside, charge)
    }

    fn looked(&mut self, rows: usize, beside: usize, charge: &mut Charge) -> Result<()> {
        (self.from, self.blocks) = (rows, 0);
        let before = std::mem::replace(&mut self.beside, beside);
        charge.give(before.saturating_sub(beside));
        charge.add(beside.saturating_sub(before))
    }
}

fn text(v: &Value) -> Option<&Bytes> {
    match v {
        Value::Bytes(b) if (1..BLOCK).contains(&b.len()) => Some(b),
        _ => None,
    }
}

/// Texts that lie together and are less than half a block are copied. What the blocks of the others have beside them. (Two blocks
/// side by side, of which a part of each is kept, may pass for one: then about half of what they are is counted.)
fn leave_few(rows: &mut [Pair]) -> usize {
    let mut all = Vec::new();
    for (n, (key, row)) in rows.iter().enumerate() {
        all.extend(key.iter().chain(row).enumerate().filter_map(|(at, v)| text(v).map(|b| (b.as_ptr().addr(), b.len(), n, at))));
    }
    all.sort_unstable();
    let (mut left, mut beside) = (&all[..], 0);
    while let Some(first) = left.first() {
        let (near, rest) = left.split_at(left.partition_point(|t| t.0 < first.0 + BLOCK));
        left = rest;
        // (A row's key is often one of its texts: both are the same bytes.)
        let (mut bytes, mut to) = (0, 0);
        for (at, len, ..) in near {
            bytes += (at + len).saturating_sub(to.max(*at));
            to = to.max(at + len);
        }
        if bytes >= BLOCK / 2 {
            beside += BLOCK.saturating_sub(bytes);
            continue;
        }
        for (.., n, at) in near {
            let (key, row) = &mut rows[*n];
            let v = if *at < key.len() { &mut key[*at] } else { &mut row[at - key.len()] };
            if let Value::Bytes(b) = v {
                *b = Bytes::copy_from_slice(b);
            }
        }
    }
    beside
}

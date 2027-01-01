//! Records of bytes in a temporary file, compressed a block at a time and read back in the order they went in, from any mark on. (It stands
//! for none of PostgreSQL's files: nothing counts it, temp_file_limit doesn't stop it. It has no name: with the process it is gone.)

use super::ExecCtx;
use super::spill::{RowReader, TempFile};
use crate::error::{Result, internal};

/// Records are compressed together from this many bytes on.
const BLOCK: usize = 64 << 10;

pub struct BlockFile {
    file: TempFile,
    /// The records not written yet, each after its length.
    block: Vec<u8>,
}

impl BlockFile {
    pub fn create(ctx: &ExecCtx) -> Result<BlockFile> {
        Ok(BlockFile { file: TempFile::create_raw(ctx)?, block: Vec::new() })
    }

    /// One more record, which `write` appends to what it is given.
    pub fn push(&mut self, write: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        let at = self.block.len();
        self.block.extend_from_slice(&[0; 4]);
        write(&mut self.block);
        let len = u32::try_from(self.block.len() - at - 4).map_err(|_| internal("a record of 4 GB"))?;
        self.block[at..at + 4].copy_from_slice(&len.to_le_bytes());
        if self.block.len() >= BLOCK { self.end_block() } else { Ok(()) }
    }

    fn end_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        let packed = lz4_flex::block::compress(&self.block);
        for len in [self.block.len(), packed.len()] {
            self.file.append(&(len as u64).to_le_bytes())?;
        }
        self.file.append(&packed)?;
        self.block.clear();
        if self.block.capacity() > 4 * BLOCK {
            self.block = Vec::new();
        }
        Ok(())
    }

    /// Where the next record will be.
    pub fn mark(&mut self) -> Result<u64> {
        self.end_block()?;
        Ok(self.file.pos())
    }

    /// The records between two marks.
    pub fn read(&mut self, from: u64, to: u64) -> Result<Records> {
        Ok(Records { file: self.file.reader(from, to)?, block: Vec::new(), at: 0 })
    }
}

pub struct Records {
    file: RowReader,
    block: Vec<u8>,
    at: usize,
}

impl Records {
    pub fn next(&mut self) -> Result<Option<&[u8]>> {
        if self.at == self.block.len() {
            let Some(head) = self.file.read_bytes(16)? else { return Ok(None) };
            let len = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("eight bytes")) as usize;
            let (whole, packed) = (len(0), len(8));
            self.block.resize(whole, 0);
            let packed = self.file.read_bytes(packed)?.ok_or_else(|| internal("a temporary file ends within a block"))?;
            let n = lz4_flex::block::decompress_into(packed, &mut self.block).map_err(|e| internal(format!("a block of a temporary file: {e}")))?;
            if n != whole {
                return Err(internal("a block of a temporary file is short"));
            }
            self.at = 0;
        }
        let start = self.at + 4;
        let len = self.block.get(self.at..start).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")) as usize);
        let end = start + len.ok_or_else(|| internal("a record without its length"))?;
        self.at = end;
        self.block.get(start..end).map(Some).ok_or_else(|| internal("a record ends past its block"))
    }
}

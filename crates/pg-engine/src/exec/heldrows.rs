//! The rows of a query that a command writes only once the query has ended (a materialized view's: a function in the query may still
//! read the old ones): in memory up to maintenance_work_mem, all of them in a file past it. PostgreSQL writes them to the new heap as
//! they come, so the file is none of its temporary files: nothing counts it, temp_file_limit doesn't stop it.

use super::blockfile::BlockFile;
use super::workmem::{maintenance_work_mem, minimal_tuple_len};
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::types::{DataType, Value};

pub struct HeldRows {
    types: Vec<DataType>,
    rows: Vec<Row>,
    /// What `rows` take, and may take.
    bytes: usize,
    limit: usize,
    file: Option<BlockFile>,
    n: usize,
}

impl HeldRows {
    pub fn new(types: Vec<DataType>, ctx: &ExecCtx) -> HeldRows {
        HeldRows { types, rows: Vec::new(), bytes: 0, limit: maintenance_work_mem(ctx), file: None, n: 0 }
    }

    pub fn push(&mut self, row: Row, ctx: &ExecCtx) -> Result<()> {
        self.n += 1;
        if let Some(f) = &mut self.file {
            return f.push(|b| crate::storage::row::encode_row_into(b, &row));
        }
        self.bytes += size_of::<Row>() + row.len() * size_of::<Value>() + minimal_tuple_len(&row, &self.types, ctx) as usize;
        self.rows.push(row);
        if self.bytes > self.limit {
            let mut f = BlockFile::create(ctx)?;
            for r in std::mem::take(&mut self.rows) {
                f.push(|b| crate::storage::row::encode_row_into(b, &r))?;
            }
            self.file = Some(f);
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.n
    }

    /// The rows, if they stayed in memory.
    pub fn in_memory(self) -> std::result::Result<Vec<Row>, HeldRows> {
        match self.file {
            None => Ok(self.rows),
            Some(_) => Err(self),
        }
    }

    /// All of them.
    pub fn into_rows(self) -> Result<Vec<Row>> {
        let n = self.n;
        match self.in_memory() {
            Ok(rows) => Ok(rows),
            Err(held) => {
                let mut rows = Vec::with_capacity(n);
                held.each(|r| {
                    rows.push(r);
                    Ok(())
                })?;
                Ok(rows)
            }
        }
    }

    /// Each row, in the order they came.
    pub fn each(self, mut f: impl FnMut(Row) -> Result<()>) -> Result<()> {
        for r in self.rows {
            f(r)?;
        }
        if let Some(mut file) = self.file {
            let end = file.mark()?;
            let mut rows = file.read(0, end)?;
            while let Some(r) = rows.next()? {
                f(crate::storage::row::decode_row(r)?)?;
            }
        }
        Ok(())
    }
}

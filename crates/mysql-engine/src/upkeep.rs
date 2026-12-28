//! ANALYZE, CHECK, OPTIMIZE and REPAIR TABLE, and the statistics the planner goes by.

use crate::api::{Column, ColumnFlags, Killer, Sink};
use crate::catalog::{IndexKind, Relation, Stats, Table, keys};
use crate::error::from_store;
use crate::names::{Mode, Name};
use crate::session::Session;
use crate::statement::text_column;
use kv_store::{Db, Isolation, KeyRange, ScanOptions, Span, TxOptions};
use mysql_parser::ast::{MaintenanceTask as T, TableMaintenance};
use mysql_types::codec::encode_key;
use mysql_types::{Error, Kind, Result, Type, Value};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Entries of an index that are looked at: enough for a guess, and a fraction of a second.
pub const SAMPLE: usize = 20_000;
/// The same for a statement that waits for its plan: some milliseconds.
pub const GLANCE: usize = 1_000;

/// About how many rows a table has, without reading them.
pub async fn row_estimate(db: &Db, t: &Table) -> Result<u64> {
    let range = KeyRange::from(Span::prefix(keys::index(t.id, t.clustered().id)));
    Ok(db.estimate(&range).await.map_err(from_store)?.rows)
}

/// Count the different values of each index's first parts, in a sample from its beginning, and
/// take the rest to be like it. `reads`: whose statement is asked for the room of large rows.
pub async fn sample(db: &Db, t: &Table, most: usize, reads: Option<kv_store::Reads>) -> Result<Stats> {
    let rows = row_estimate(db, t).await?;
    let layout = crate::rows::Rows::new(Arc::new(t.clone()))?;
    let mut out = Stats { rows, sampled: rows, ..Stats::default() };
    let tx = db.begin(TxOptions { reads, ..TxOptions::default() }).map_err(from_store)?;
    for (n, i) in t.indexes.iter().enumerate().filter(|(_, i)| !matches!(i.kind, IndexKind::Hidden | IndexKind::FullText)) {
        let e = &layout.indexes[n];
        let columns: Vec<usize> = {
            let mut c: Vec<usize> = e.parts.iter().map(|(at, _)| *at).collect();
            c.sort_unstable();
            c
        };
        let mut distinct = vec![0u64; e.parts.len()];
        let mut before: Vec<Vec<u8>> = Vec::new();
        let mut seen = 0;
        let options = ScanOptions { limit_hint: most, ..ScanOptions::default() };
        let mut scan = tx.scan(e.span.clone().into(), options).map_err(from_store)?;
        let mut row = vec![Value::Null; t.columns.len()];
        while seen < most {
            let batch = scan.next_batch().await.map_err(from_store)?;
            if batch.is_empty() {
                break;
            }
            for at in 0..batch.len() {
                match n {
                    0 => layout.decode(batch.value(at), &columns, &mut row)?,
                    _ => layout.decode_entry(n, batch.key(at), batch.value(at), &columns, &mut row, &mut Default::default())?,
                }
                let mut parts = Vec::with_capacity(e.parts.len());
                for (c, p) in &e.parts {
                    let mut k = Vec::new();
                    encode_key(&row[*c], p, &mut k)?;
                    parts.push(k);
                }
                // Entries come in order: a value is new when its part, or one before it, changed.
                let same = before.iter().zip(&parts).take_while(|(a, b)| a == b).count();
                distinct[same.min(parts.len())..].iter_mut().for_each(|d| *d += 1);
                before = parts;
                seen += 1;
            }
        }
        // All of a small table was seen. Of a larger one the sample says how often a value repeats;
        // a value that is new in every row goes on being new.
        let scale = if seen < most { 1.0 } else { (rows as f64 / seen as f64).max(1.0) };
        out.distinct.insert(i.id, distinct.into_iter().map(|d| if d as usize * 10 > seen { d as f64 * scale } else { d as f64 }).collect());
    }
    tx.rollback().await.map_err(from_store)?;
    Ok(out)
}

/// How many entries, and the sum of their hashes: the same for the same entries in any order.
#[derive(Default, PartialEq)]
struct Seen {
    entries: u64,
    sum: u64,
}

impl Seen {
    fn add(&mut self, key: &[u8], value: &[u8]) {
        let mut h = std::hash::DefaultHasher::new();
        (key, value).hash(&mut h);
        self.entries += 1;
        self.sum = self.sum.wrapping_add(h.finish());
    }
}

/// CHECK TABLE: every row is read, and every index has the entries that the rows make, no fewer and no others. What
/// is wrong, a line for each index. (Not of a FULLTEXT index, whose entries are the rows' words.)
async fn check(engine: &crate::Engine, t: &Arc<Table>, killer: &Killer) -> Result<Vec<String>> {
    let layout = crate::rows::Rows::new(t.clone())?;
    let reads = Some(crate::exec::work::Budget::reads(engine, killer));
    let tx = engine.db.begin(TxOptions { isolation: Isolation::RepeatableRead, reads, ..TxOptions::default() }).map_err(from_store)?;
    let looked: Vec<usize> = (1..t.indexes.len()).filter(|n| t.indexes[*n].kind != IndexKind::FullText).collect();
    let all: Vec<usize> = (0..t.columns.len()).collect();
    let indexed: Vec<usize> = all.iter().copied().filter(|c| layout.types[*c].kind != Kind::Json).collect();
    let (mut made, mut there, mut wrong) = (Vec::new(), Vec::new(), Vec::new());
    made.resize_with(looked.len(), Seen::default);
    there.resize_with(looked.len(), Seen::default);
    let mut row = vec![Value::Null; t.columns.len()];
    let (mut rows, mut unread) = (0u64, 0u64);
    let mut scan = tx.scan(layout.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
    loop {
        let batch = killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
        if batch.is_empty() {
            break;
        }
        for at in 0..batch.len() {
            rows += 1;
            if layout.decode(batch.value(at), &all, &mut row).is_err() {
                unread += 1;
                // Its entries can be right all the same: no document is in one.
                if layout.decode(batch.value(at), &indexed, &mut row).is_err() {
                    continue;
                }
            }
            for (seen, n) in made.iter_mut().zip(&looked) {
                let (k, v) = layout.entry(*n, &row, batch.key(at))?;
                seen.add(&k, &v);
            }
        }
        tokio::task::yield_now().await;
    }
    if unread > 0 {
        wrong.push(format!("InnoDB: {unread} of {rows} rows can't be read."));
    }
    for ((seen, made), n) in there.iter_mut().zip(&made).zip(&looked) {
        let mut scan = tx.scan(layout.indexes[*n].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        loop {
            let batch = killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                break;
            }
            (0..batch.len()).for_each(|at| seen.add(batch.key(at), batch.value(at)));
            tokio::task::yield_now().await;
        }
        let name = &t.indexes[*n].name;
        if seen.entries != made.entries {
            wrong.push(format!("InnoDB: Index '{name}' contains {} entries, should be {}.", seen.entries, made.entries));
        } else if seen != made {
            wrong.push(format!("InnoDB: Index '{name}' has entries that aren't those of the rows."));
        }
    }
    tx.rollback().await.map_err(from_store)?;
    Ok(wrong)
}

impl Session {
    pub(crate) async fn maintain(&mut self, m: &TableMaintenance, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let op = match &m.task {
            T::Analyze => "analyze",
            T::Optimize => "optimize",
            T::Check(_) => "check",
            T::Repair { .. } => "repair",
            T::Checksum { .. } => return Err(Error::unsupported("CHECKSUM TABLE")),
            T::UpdateHistogram { .. } | T::DropHistogram { .. } => return Err(Error::unsupported("histograms")),
        };
        let mut rows = Vec::new();
        for t in &m.tables {
            let name = self.full_name(t)?;
            let shown = format!("{}.{}", name.schema, name.name);
            let mut say = |kind: &str, message: &str| rows.push([shown.as_str(), op, kind, message].map(Value::str).to_vec());
            let _held = self.lock_name(Name { ..name.clone() }, Mode::Use).await?;
            let found = self.engine.catalog.relation(&name.schema, &name.name).await?;
            if let (Some(Relation::View(v)), T::Check(_)) = (found.as_deref(), &m.task) {
                match self.check_view(v).await? {
                    None => say("status", "OK"),
                    Some(why) => {
                        say("Error", &why);
                        say("error", "Corrupt");
                    }
                }
                continue;
            }
            let Some(Relation::Table(t)) = found.as_deref() else {
                match found {
                    Some(_) => say("Error", &format!("'{shown}' is not BASE TABLE")),
                    None => say("Error", &format!("Table '{shown}' doesn't exist")),
                }
                if found.is_none() {
                    say("status", "Operation failed");
                }
                continue;
            };
            match m.task {
                T::Analyze | T::Optimize => {
                    if op == "optimize" {
                        say("note", "Table does not support optimize, doing recreate + analyze instead");
                    }
                    self.engine.catalog.analyze(t, crate::exec::work::Budget::reads(&self.engine, &self.killer)).await?;
                    say("status", "OK");
                }
                T::Repair { .. } => say("note", "The storage engine for the table doesn't support repair"),
                _ => {
                    let wrong = check(&self.engine, t, &self.killer).await?;
                    wrong.iter().for_each(|w| say("Warning", w));
                    match wrong.is_empty() {
                        true => say("status", "OK"),
                        false => say("error", "Corrupt"),
                    }
                }
            }
        }
        self.table(&answer(), rows, more, sink).await
    }
}

/// The columns that maintenance answers.
pub fn answer() -> [Column; 4] {
    let mut columns = [("Table", 128), ("Op", 10), ("Msg_type", 10), ("Msg_text", 393_216)].map(|(n, w)| text_column(n, w));
    columns.iter_mut().for_each(|c| c.flags.set(ColumnFlags::NOT_NULL, false));
    // As many bytes as characters four times over: more than a VARCHAR has.
    let text = &mut columns[3];
    text.ty = Type::string(Kind::MediumText, text.ty.length, text.ty.collation);
    columns
}

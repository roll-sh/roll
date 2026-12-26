//! ANALYZE, CHECK, OPTIMIZE and REPAIR TABLE, and the statistics the planner goes by.

use crate::api::{Column, ColumnFlags, Sink};
use crate::catalog::{IndexKind, Relation, Stats, Table, keys};
use crate::error::from_store;
use crate::names::{Mode, Name};
use crate::session::Session;
use crate::statement::text_column;
use kv_store::{Db, KeyRange, ScanOptions, Span, TxOptions};
use mysql_parser::ast::{MaintenanceTask as T, TableMaintenance};
use mysql_types::codec::encode_key;
use mysql_types::{Error, Kind, Result, Type, Value};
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
/// take the rest to be like it.
pub async fn sample(db: &Db, t: &Table, most: usize) -> Result<Stats> {
    let rows = row_estimate(db, t).await?;
    let layout = crate::rows::Rows::new(Arc::new(t.clone()))?;
    let mut out = Stats { rows, sampled: rows, ..Stats::default() };
    let tx = db.begin(TxOptions::default()).map_err(from_store)?;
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
                    self.engine.catalog.analyze(t).await?;
                    say("status", "OK");
                }
                T::Repair { .. } => say("note", "The storage engine for the table doesn't support repair"),
                _ => say("status", "OK"),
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

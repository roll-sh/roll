//! Concurrent DDL: a transaction's catalog merged onto the catalog other transactions
//! committed since its DDL began.
//!
//! The catalog is one value, versioned as a whole, where Postgres has rows in catalog tables
//! that transactions change independently, serialized by locks on the objects (two CREATE
//! INDEXes on different tables, or on one table, run at once; `pg_restore -j` makes a
//! database's indexes and constraints that way). So a commit whose catalog's base is no
//! longer the current one carries its changes over: a three-way merge of the serialized
//! catalogs (base, this transaction's, current). Objects (map entries, keyed by oid) only
//! one side changed take that side's version; an object both changed is merged field by
//! field; a list both changed (a table's indexes, a set of oids) keeps the current one's
//! items, less those this transaction removed, plus those it added. What can't be merged
//! (one value both changed differently, a name both took) fails as a serialization failure,
//! which is what the transaction got before.

use crate::catalog::{Catalog, persist};
use crate::error::{Error, Result, code};
use bytes::Bytes;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

fn conflict() -> Error {
    Error::new(
        code::SERIALIZATION_FAILURE,
        "could not serialize access due to concurrent schema change",
    )
}

/// `mine` (made from `base`) carried onto `cur` (also made from `base`). The catalogs are
/// compared record by record as a commit stores them (`persist::record_changes`, whose cost
/// follows the objects changed, not the catalog's size): `cur` with the records only this
/// transaction changed, those both changed merged; the header record's fields merged as
/// values. (It serialized all three catalogs whole, which `pg_restore -j` over thousands of
/// tables paid for every index and constraint: 20x a serial restore.)
pub fn merge(base: &Catalog, mine: &Catalog, cur: &Catalog) -> Result<Catalog> {
    let mut out = cur.clone();
    // The header: scalars and lists (comments, ACLs, memberships, ...). Only the fields this
    // transaction changed are merged (`cur`'s are the rest): serializing all three headers,
    // whose lists hold an item per commented or granted object, made every racing commit
    // O(catalog).
    let mut head = Map::new();
    for k in persist::header_changed(base, mine) {
        let v = match k {
            // (Bumped by the caller; the format is `cur`'s.)
            "version" | "catalog_format" => continue,
            // pg_class's heap order: below.
            "class_tick" => continue,
            // Counters: the larger.
            "next_oid" => Some(Value::from(mine.next_oid.max(cur.next_oid))),
            "shared_stamp" => {
                let field = |c: &Catalog| persist::header_field(c, k);
                newer_stamp(field(mine)?.as_ref(), field(cur)?.as_ref())
            }
            // (Comments' ticks: those this transaction set are set again below.)
            "comment_tick" => continue,
            _ => {
                let field = |c: &Catalog| persist::header_field(c, k);
                merge_opt(field(base)?.as_ref(), field(mine)?.as_ref(), field(cur)?.as_ref())?
            }
        };
        if let Some(v) = v {
            head.insert(k.to_string(), v);
        }
    }
    persist::set_header(&mut out, &head)?;
    // The records: this transaction's changes. Those the current catalog has as the base
    // did are copied (the entries themselves, shared by pointer); only those both changed
    // are merged, as JSON. (Every racing commit serialized and parsed again every record it
    // changed, and every record the commits since its base did: 0.5 ms a commit under the
    // commit lock, which `pg_restore -j`'s workers took turns at.)
    let internal = |e: serde_json::Error| crate::error::internal(e.to_string());
    let mut moved = Vec::new();
    let mut commented = Vec::new();
    // The relations whose name index entries may change (tables, indexes, views, sequences).
    let mut rels = BTreeSet::new();
    for (tag, oid) in persist::changed_record_keys(base, mine) {
        if tag == persist::CLASS_ORDER_TAG {
            moved.push((oid, mine.class_order.contains_key(&oid)));
            continue;
        }
        if tag == persist::COMMENTS_TAG {
            commented.push(oid);
            continue;
        }
        if matches!(tag, 2..=5) {
            rels.insert(oid);
        }
        if persist::same_record(base, cur, tag, oid) {
            persist::copy_record(mine, &mut out, tag, oid);
            continue;
        }
        if persist::same_record(mine, cur, tag, oid) {
            continue;
        }
        // Statistics both changed: VACUUM and ANALYZE process each relation in a transaction
        // of their own and let its lock go before the next (vacuum's use_own_xacts), so what
        // another session's VACUUM or ANALYZE (an autovacuum worker's) committed for it since
        // came after ours did in PostgreSQL, and overwrote it: the current catalog's stays.
        // (They failed the commit as a concurrent schema change: partition_aggregate's ANALYZE
        // of a partitioned table racing autovacuum's ANALYZE of a partition.)
        if persist::STATS_TAGS.contains(&tag) {
            continue;
        }
        let j = |c: &Catalog| persist::record_json(c, tag, oid);
        let sequence = tag == persist::SEQUENCE_TAG || tag == persist::FILENODE_TAG && mine.sequences.contains_key(&oid);
        let merge = if sequence { merge_later } else { merge_opt };
        let v = merge(j(base)?.as_ref(), j(mine)?.as_ref(), j(cur)?.as_ref())?
            .map(|m| serde_json::to_vec(&m).map(Bytes::from).map_err(internal))
            .transpose()?;
        persist::apply_record(&mut out, tag, oid, v.as_deref()).map_err(|_| conflict())?;
    }
    class_order(mine, moved, &mut out);
    merge_comments(base, mine, &commented, &mut out);
    out.oids = mine.oids.clone();
    out.catalog_format = cur.catalog_format;
    // (The name index and children of the relations this transaction changed, and the
    // check that no two took one name: `cur`'s were whole. Rebuilding them over the whole
    // catalog, under the commit lock, made every racing DDL commit O(catalog).)
    out.reindex_rels(cur, &rels)?;
    // (Checked against the full rebuild in debug builds, over catalogs small enough not to
    // hide what the merge itself costs: tests/ddl_scaling.rs times it.)
    #[cfg(debug_assertions)]
    if out.tables.len() + out.indexes.len() < 500 {
        let mut full = out.clone();
        full.reindex();
        debug_assert!(full.names_eq(&out), "a merged catalog's name index");
        if unique_names(&full).is_err() {
            panic!("a merged catalog with a name taken twice");
        }
    }
    Ok(out)
}

/// The comments of the objects in `oids` (whose comment records this transaction changed
/// since `base`) carried onto `out` (the current catalog's): those it removed go, those it
/// set are set again, in its order, after the current ones (a comment set again is a new row
/// at pg_description's end, as the transaction had it).
fn merge_comments(base: &Catalog, mine: &Catalog, oids: &[u32], out: &mut Catalog) {
    let mut set: Vec<(u64, u32, i32, String)> = Vec::new();
    for &oid in oids {
        let (b, m) = (base.comments_of(oid), mine.comments_of(oid));
        for (sub, _, _) in b {
            if !m.iter().any(|x| x.0 == *sub) {
                out.drop_comment(oid, *sub);
            }
        }
        for x in m {
            if !b.contains(x) {
                set.push((x.1, oid, x.0, x.2.clone()));
            }
        }
    }
    set.sort_by_key(|x| (x.0, x.1, x.2));
    for (_, oid, sub, text) in set {
        out.set_comment(oid, sub, text);
    }
}

fn max_num(a: Option<&Value>, b: Option<&Value>) -> Value {
    let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
    Value::from(n(a).max(n(b)))
}

/// `shared_stamp`, the (version, hash) of the cluster-wide catalogs a copy holds: one value,
/// not a list (merged as one, two racing role commits' stamps made a list of four numbers that
/// no catalog reads). The newer version's: a commit that changed the shared catalogs merged
/// the current ones into its own first, under the shared lock, so its copy holds both.
fn newer_stamp(m: Option<&Value>, c: Option<&Value>) -> Option<Value> {
    let version = |v: Option<&Value>| v.and_then(|v| v.get(0)).and_then(Value::as_u64).unwrap_or(0);
    if version(m) >= version(c) { m.or(c).cloned() } else { c.cloned() }
}

/// A prepared transaction's catalog changes, kept in its state record (`hb` / `hm`: the
/// header fields of the catalog its DDL started from and of its own; `changes`: its records
/// that differ from that base's, `persist::record_changes`), carried onto `cur` when it is
/// recovered. The objects it changed were locked since it prepared, so its records go in as
/// they are; header fields merge as in `merge`.
pub fn reapply(
    cur: &Catalog,
    hb: &Map<String, Value>,
    hm: &Map<String, Value>,
    changes: Vec<(u8, u32, Option<Bytes>)>,
) -> Result<Catalog> {
    let mut out = cur.clone();
    let hc = persist::header_fields(cur)?;
    let mut head = Map::new();
    let keys: BTreeSet<&String> = hb.keys().chain(hm.keys()).chain(hc.keys()).collect();
    for k in keys {
        let (bv, mv, cv) = (hb.get(k), hm.get(k), hc.get(k));
        let v = match k.as_str() {
            "version" | "catalog_format" | "class_tick" => continue,
            "next_oid" | "comment_tick" => Some(max_num(mv, cv)),
            "shared_stamp" => newer_stamp(mv, cv),
            _ => merge_opt(bv, mv, cv)?,
        };
        if let Some(v) = v {
            head.insert(k.clone(), v);
        }
    }
    persist::set_header(&mut out, &head)?;
    let mut set = Vec::new();
    for (tag, oid, v) in changes {
        if tag == persist::CLASS_ORDER_TAG {
            match v {
                None => {
                    out.class_order.remove(&oid);
                }
                Some(b) => set.push((serde_json::from_slice::<u64>(&b).unwrap_or(0), oid)),
            }
            continue;
        }
        persist::apply_record(&mut out, tag, oid, v.as_deref())?;
    }
    set.sort();
    for (_, oid) in set {
        out.class_tick += 1;
        out.class_order.insert(oid, out.class_tick);
    }
    out.catalog_format = cur.catalog_format;
    out.reindex();
    Ok(out)
}

/// A value that may be absent on any side (absent: not there, or a default skipped).
fn merge_opt(b: Option<&Value>, m: Option<&Value>, c: Option<&Value>) -> Result<Option<Value>> {
    if m == b {
        return Ok(c.cloned());
    }
    if c == b || c == m {
        return Ok(m.cloned());
    }
    match (b, m, c) {
        // Both changed it: merged when both still have it.
        (_, Some(m), Some(c)) => {
            let empty = match m {
                Value::Object(_) => Value::Object(Map::new()),
                Value::Array(_) => Value::Array(Vec::new()),
                _ => Value::Null,
            };
            merge_value(b.unwrap_or(&empty), m, c).map(Some)
        }
        _ => Err(conflict()),
    }
}

/// `merge_opt` of a sequence's record or file number. Whatever changes its options holds its
/// lock to the end, so what `cur` has was committed before this transaction got it: where both
/// changed one, this one did so later. Not so its schema, name and owner, which are a conflict
/// as any other relation's: SET SCHEMA, REASSIGN OWNED and ALTER TABLE ... OWNER TO take no lock
/// on it, and RENAME finds it by the name it had in this transaction's older catalog.
fn merge_later(b: Option<&Value>, m: Option<&Value>, c: Option<&Value>) -> Result<Option<Value>> {
    match (m, c) {
        (Some(Value::Object(m)), Some(Value::Object(c))) => {
            let was = |k: &String| b.and_then(|b| b.get(k));
            let changed = m.iter().filter(|(k, v)| was(k) != Some(v)).map(|(k, v)| (k.clone(), v.clone()));
            let mut out = c.clone();
            // (A default is skipped: a field back at it is in `b` alone.)
            out.retain(|k, _| m.contains_key(k) || was(k).is_none());
            out.extend(changed);
            for k in ["schema", "name", "owner"] {
                if let Some(v) = merge_opt(b.and_then(|b| b.get(k)), m.get(k), c.get(k))? {
                    out.insert(k.into(), v);
                }
            }
            Ok(Some(Value::Object(out)))
        }
        (Some(m), Some(_)) => Ok(Some(m.clone())),
        _ => merge_opt(b, m, c),
    }
}

fn merge_value(b: &Value, m: &Value, c: &Value) -> Result<Value> {
    if m == b {
        return Ok(c.clone());
    }
    if c == b || c == m {
        return Ok(m.clone());
    }
    match (b, m, c) {
        (Value::Object(b), Value::Object(m), Value::Object(c)) => {
            let mut out = Map::new();
            let keys: std::collections::BTreeSet<&String> =
                b.keys().chain(m.keys()).chain(c.keys()).collect();
            for k in keys {
                // (A table's index counter: both counted on; ids are oids now.)
                let v = if k == "next_index_id" {
                    Some(max_num(m.get(k), c.get(k)))
                } else {
                    merge_opt(b.get(k), m.get(k), c.get(k))?
                };
                if let Some(v) = v {
                    out.insert(k.clone(), v);
                }
            }
            Ok(Value::Object(out))
        }
        (Value::Array(b), Value::Array(m), Value::Array(c)) => {
            // (By the items' text in hash sets: lists such as the header's comments and ACLs
            // hold an item per object, and comparing every pair was quadratic.)
            let key = |x: &Value| x.to_string();
            let (bk, mk): (std::collections::HashSet<String>, std::collections::HashSet<String>) =
                (b.iter().map(key).collect(), m.iter().map(key).collect());
            let removed: std::collections::HashSet<&String> = bk.iter().filter(|x| !mk.contains(*x)).collect();
            let mut seen = std::collections::HashSet::new();
            let mut out: Vec<Value> = Vec::with_capacity(c.len() + m.len());
            for x in c {
                let k = key(x);
                if !removed.contains(&k) {
                    seen.insert(k);
                    out.push(x.clone());
                }
            }
            for x in m {
                let k = key(x);
                if !bk.contains(&k) && seen.insert(k) {
                    out.push(x.clone());
                }
            }
            Ok(Value::Array(out))
        }
        _ => Err(conflict()),
    }
}

/// `class_order` / `class_tick`: the current catalog's, plus the relations whose position
/// this transaction set (new rows, rows updated other than in place), after them in the
/// order it set them; those it removed (dropped relations) gone. `moved`: its class_order
/// records that differ from the base's.
fn class_order(mine: &Catalog, moved: Vec<(u32, bool)>, out: &mut Catalog) {
    let mut tick = out.class_tick;
    let mut set = Vec::new();
    for (oid, v) in moved {
        match v {
            false => {
                out.class_order.remove(&oid);
            }
            true => set.push((mine.class_order.get(&oid).copied().unwrap_or(0), oid)),
        }
    }
    set.sort();
    for (_, oid) in set {
        tick += 1;
        out.class_order.insert(oid, tick);
    }
    out.class_tick = tick;
}

/// pg_class_relname_nsp_index / pg_type_typname_nsp_index: two transactions may not both
/// have taken a name. (Debug builds check `Catalog::reindex_rels`'s check with it.)
#[cfg(debug_assertions)]
fn unique_names(c: &Catalog) -> Result<()> {
    let mut rels = std::collections::HashSet::new();
    let mut take = |schema: u32, name: &str| {
        if rels.insert((schema, name.to_string())) {
            Ok(())
        } else {
            Err(Error::new(
                code::UNIQUE_VIOLATION,
                "duplicate key value violates unique constraint \"pg_class_relname_nsp_index\"",
            )
            .detail(format!("Key (relname, relnamespace)=({name}, {schema}) already exists.")))
        }
    };
    for t in c.tables.values() {
        take(t.schema, &t.name)?;
    }
    for v in c.views.values() {
        take(v.schema, &v.name)?;
    }
    for s in c.sequences.values() {
        take(s.schema, &s.name)?;
    }
    for i in c.indexes.values() {
        // (An index is in its table's schema.)
        if let Some(t) = c.index_table(i.table) {
            take(t.schema, &i.name)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::RelStats;

    /// Two ALTER SEQUENCEs, this transaction's catalog from before the other committed: its
    /// own options are the later ones, the other's stay otherwise.
    #[test]
    fn a_later_alter_sequence_keeps_the_earlier_ones_options() {
        let j = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let base = j(r#"{"increment":1,"cache":1,"max":9,"unlogged":true}"#);
        let cur = j(r#"{"increment":10,"cache":5,"max":9,"unlogged":true,"cycle":true}"#);
        let mine = j(r#"{"increment":3,"cache":1,"max":7}"#);
        let out = merge_later(Some(&base), Some(&mine), Some(&cur)).unwrap().unwrap();
        assert_eq!(out, j(r#"{"increment":3,"cache":5,"max":7,"cycle":true}"#));
        // (Another's committed RENAME, SET SCHEMA or owner isn't written over.)
        for k in ["name", "schema", "owner"] {
            let v = |x: &str| serde_json::json!({ k: x, "increment": 1 });
            assert!(merge_later(Some(&v("a")), Some(&v("b")), Some(&v("c"))).is_err(), "{k}");
            assert_eq!(merge_later(Some(&v("a")), Some(&v("a")), Some(&v("c"))).unwrap(), Some(v("c")), "{k}");
        }
        let files = [1, 2, 3].map(Value::from);
        assert_eq!(merge_later(Some(&files[0]), Some(&files[1]), Some(&files[2])).unwrap(), Some(files[1].clone()));
    }

    /// Two VACUUMs' or ANALYZEs' statistics of one relation: the one committed last (`cur`'s)
    /// stays, as PostgreSQL's later per-relation transaction overwrote the earlier; what only
    /// one changed is merged as before.
    #[test]
    fn racing_statistics_keep_the_later_commit() {
        let stats = |tuples: f64| RelStats { pages: tuples as i32, tuples, allvisible: 0, allfrozen: 0 };
        let mut base = Catalog::bootstrap("postgres");
        base.relstats.insert(70_000, stats(1.0));
        let (mut mine, mut cur) = (base.clone(), base.clone());
        mine.relstats.insert(70_000, stats(10.0));
        mine.relstats.insert(70_001, stats(5.0));
        mine.frozen_xids.insert(70_000, 7);
        cur.relstats.insert(70_000, stats(20.0));
        cur.frozen_xids.insert(70_000, 9);
        let out = merge(&base, &mine, &cur).expect("statistics merge without a conflict");
        assert_eq!(out.relstats.get(&70_000).map(|s| s.tuples), Some(20.0));
        assert_eq!(out.relstats.get(&70_001).map(|s| s.tuples), Some(5.0));
        assert_eq!(out.frozen_xids.get(&70_000), Some(&9));
    }
}

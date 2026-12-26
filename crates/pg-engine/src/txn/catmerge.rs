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
//! field; a list both changed by what it is (`list_of`): a table's columns by position, a list
//! of things with a key item by item, a set (a table's indexes) keeps the current one's items,
//! less those this transaction removed, plus those it added; any other list is one value. What
//! can't be merged (one value both changed differently, a name both took) fails as a
//! serialization failure, which is what the transaction got before. So does a merge of changes
//! that don't go together although no value was changed twice (`check_tables`): an index on a
//! column the other side dropped, a CHECK naming one it renamed.
//!
//! While the transaction runs, its catalog moves on with the committed one at each statement and
//! each lock (`advance`), as every backend's does (AcceptInvalidationMessages).

use crate::catalog::acl::{AclItem, ObjAcl, based_options, new_owner_acl};
use crate::catalog::{Catalog, Table, persist};
use crate::error::{Error, Result, code};
use bytes::Bytes;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub fn conflict() -> Error {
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
    let apart = given_away(base, mine, cur);
    let (base, mine, cur) = apart.as_ref().map_or((base, mine, cur), |[b, m, c]| (b, m, c));
    // (Prepared before this database's partitioned tables were looked at, which its first login did since: that isn't
    // another's change of theirs.)
    let looked = match cur.places_checked && !base.places_checked {
        true => Some(looked_at(base.clone(), mine.clone(), cur)?),
        false => None,
    };
    let (base, mine) = looked.as_ref().map_or((base, mine), |(b, m)| (b, m));
    shared_apart(base, mine, cur)?;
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
                merge_opt(field(base)?.as_ref(), field(mine)?.as_ref(), field(cur)?.as_ref(), At { tag: 0, path: k })?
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
    let mut moved = Vec::new();
    let mut commented = Vec::new();
    // The relations whose name index entries may change (tables, indexes, views, sequences).
    let mut rels = BTreeSet::new();
    let changed = persist::changed_record_keys(base, mine);
    for &(tag, oid) in &changed {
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
        merge_record(base, mine, cur, &mut out, tag, oid)?;
    }
    // What is kept beside a relation goes with one this transaction dropped: its new file, its
    // statistics (both changed those: the current ones stayed).
    for &(_, oid) in changed.iter().filter(|(tag, oid)| matches!(tag, 2..=5) && gone(mine, *oid)) {
        if !gone(&out, oid) {
            continue;
        }
        let toast = base.index_table(oid).map_or(0, |t| t.toast);
        for of in [Some(oid), (toast != 0).then_some(toast), (toast != 0).then_some(toast + 1)].into_iter().flatten() {
            for tag in persist::STATS_TAGS.into_iter().chain([persist::FILENODE_TAG, persist::CLASS_ORDER_TAG]) {
                persist::copy_record(mine, &mut out, tag, of);
            }
        }
    }
    if changed.iter().any(|(t, _)| NAMED.contains(t)) {
        same_names(base, mine, cur, &changed, &persist::changed_record_keys_of(base, cur, NAMED))?;
    }
    class_order(mine, moved, &mut out);
    grants_stand(base, mine, cur, &out)?;
    merge_comments(base, mine, &commented, &mut out);
    out.oids = mine.oids.clone();
    out.catalog_format = cur.catalog_format;
    check_tables(base, (mine, &changed), cur, &out)?;
    // (The name index and children of the relations this transaction changed, and the
    // check that no two took one name: `cur`'s were whole. Rebuilding them over the whole
    // catalog, under the commit lock, made every racing DDL commit O(catalog).)
    out.reindex_rels(cur, &rels)?;
    check_names(&out);
    Ok(out)
}

/// The name index of a merged catalog, checked against the full rebuild in debug builds, over
/// catalogs small enough not to hide what the merge itself costs: tests/ddl_scaling.rs times it.
fn check_names(_out: &Catalog) {
    #[cfg(debug_assertions)]
    if _out.tables.len() + _out.indexes.len() < 500 {
        // (A detach view's left-out partitions are none of the merge's.)
        let mut out = _out.clone();
        out.unview();
        let mut full = out.clone();
        full.reindex();
        debug_assert!(full.names_eq(&out), "a merged catalog's name index");
        if unique_names(&full).is_err() {
            panic!("a merged catalog with a name taken twice");
        }
    }
}

/// Record (`tag`, `oid`), which both changed since `base`, merged into `out`.
fn merge_record(base: &Catalog, mine: &Catalog, cur: &Catalog, out: &mut Catalog, tag: u8, oid: u32) -> Result<()> {
    // (Functions, triggers, languages, transforms, rules, views: CREATE OR REPLACE sets every field,
    // those it doesn't name to their defaults. Field by field, a function kept the SET clauses it was
    // replaced without.)
    if matches!(tag, 13 | 16 | 29 | 33 | 47) || tag == 4 && mine.views.get(&oid).is_none_or(|v| !v.materialized) {
        return Err(conflict());
    }
    let j = |c: &Catalog| persist::record_json(c, tag, oid);
    let sequence = tag == persist::SEQUENCE_TAG || tag == persist::FILENODE_TAG && mine.sequences.contains_key(&oid);
    let (b, m, theirs) = (j(base)?, j(mine)?, j(cur)?);
    let v = match sequence {
        true => merge_later(b.as_ref(), m.as_ref(), theirs.as_ref())?,
        false => merge_opt(b.as_ref(), m.as_ref(), theirs.as_ref(), At { tag, path: "" })?,
    };
    if v == theirs {
        // (Their entry itself: entries compare by pointer.)
        persist::copy_record(cur, out, tag, oid);
        return Ok(());
    }
    let v = v
        .map(|m| serde_json::to_vec(&m).map(Bytes::from).map_err(|e| crate::error::internal(e.to_string())))
        .transpose()?;
    persist::apply_record(out, tag, oid, v.as_deref()).map_err(|_| conflict())
}

/// `own`, a running transaction's catalog made from `base`, moved on to be one made from `cur`,
/// which others committed since: what they changed is put into it, as `merge` would have it. What
/// is left between `cur` and the result is the transaction's own changes, which its commit merges
/// as before. The cost follows what the others changed, not what the transaction did (`merge` at
/// each of its statements would take longer with every table it makes). An error leaves the caller
/// what it had: `own` isn't touched.
///
/// Whatever `merge` finds wrong has to be found here too: what came in is part of the new base, and the
/// commit, merging from that, doesn't look at it again.
pub fn advance(base: &Catalog, own: &Catalog, cur: &Catalog) -> Result<Catalog> {
    let apart = given_away(base, own, cur);
    let (base, own, cur) = apart.as_ref().map_or((base, own, cur), |[b, o, c]| (b, o, c));
    shared_apart(base, own, cur)?;
    let mut out = own.clone();
    // (What this transaction didn't write to is theirs, whole: it stays one with the current catalog's,
    // which the next step then doesn't compare entry by entry.)
    let mut whole = vec!["version", "catalog_format"];
    if own.members.is(&base.members) {
        out.members = cur.members.clone();
        whole.push("members");
    }
    if own.acls.is(&base.acls) {
        out.acls = cur.acls.clone();
        whole.push("acls");
    }
    if own.roles.is(&base.roles) {
        out.roles = cur.roles.clone();
    }
    let mut head = Map::new();
    for k in persist::header_changed(base, cur) {
        if whole.contains(&k) {
            continue;
        }
        let field = |c: &Catalog| persist::header_field(c, k);
        let v = match k {
            "next_oid" | "class_tick" | "comment_tick" => Some(max_num(field(own)?.as_ref(), field(cur)?.as_ref())),
            "shared_stamp" => newer_stamp(field(own)?.as_ref(), field(cur)?.as_ref()),
            _ => merge_opt(field(base)?.as_ref(), field(own)?.as_ref(), field(cur)?.as_ref(), At { tag: 0, path: k })?,
        };
        if let Some(v) = v {
            head.insert(k.to_string(), v);
        }
    }
    persist::set_header(&mut out, &head)?;
    let mut commented = Vec::new();
    let mut rels = BTreeSet::new();
    let theirs = persist::changed_record_keys(base, cur);
    if theirs.iter().any(|(tag, _)| NAMED.contains(tag)) {
        same_names(base, own, cur, &persist::changed_record_keys_of(base, own, NAMED), &theirs)?;
    }
    for &(tag, oid) in &theirs {
        if matches!(tag, 2..=5) {
            rels.insert(oid);
        }
        if tag == persist::ROLES_TAG && out.roles.is(&cur.roles) {
            continue;
        }
        if persist::same_record(base, own, tag, oid) || persist::STATS_TAGS.contains(&tag) {
            persist::copy_record(cur, &mut out, tag, oid);
        } else if persist::same_record(own, cur, tag, oid) {
        } else if tag == persist::COMMENTS_TAG {
            persist::copy_record(cur, &mut out, tag, oid);
            commented.push(oid);
        } else if tag != persist::CLASS_ORDER_TAG {
            // (Of a pg_class row both wrote, the place is where this transaction put it, unless
            // that's the very tick they gave it.)
            merge_record(base, own, cur, &mut out, tag, oid)?;
        }
    }
    grants_stand(base, own, cur, &out)?;
    merge_comments(base, own, &commented, &mut out);
    // (Tables both changed something of, under no lock that kept the other off. All this transaction
    // changed is gone through only then.)
    let tables: Vec<u32> = touched(base, cur, &theirs).into_keys().filter(|o| base.index_table(*o).is_some()).collect();
    if !tables.is_empty() && touches(base, own, &tables) {
        check_tables(base, (own, &persist::changed_record_keys(base, own)), cur, &out)?;
    }
    out.reindex_rels(own, &rels)?;
    check_names(&out);
    Ok(out)
}

/// An object's ACLs that differ between two catalogs, by (class, oid).
fn acls_changed(a: &Catalog, b: &Catalog) -> BTreeSet<(u32, u32)> {
    if a.acls.is(&b.acls) {
        return BTreeSet::new();
    }
    // (Mostly alike, in one order: compared from both ends first.)
    let front = a.acls.iter().zip(b.acls.iter()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a.acls[front..], &b.acls[front..]);
    let back = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - back], &b[..b.len() - back]);
    let by = |l: &[ObjAcl]| l.iter().map(|x| ((x.class, x.oid, x.sub), x.acl.clone())).collect::<BTreeMap<_, _>>();
    let (a, b) = (by(a), by(b));
    a.iter().filter(|(k, v)| b.get(k) != Some(v)).chain(b.iter().filter(|(k, v)| a.get(k) != Some(v))).map(|(k, _)| (k.0, k.1)).collect()
}

/// The three catalogs of a merge where one side gave an object to another owner whose rights the other changed: with that
/// object's ACL as its new owner has it (aclnewowner), on every side. So a GRANT or REVOKE of the old owner's, made beside
/// an ALTER ... OWNER TO, is as if it had come first. (An ACL says who granted: merged item by item, rights of the old
/// owner's stayed, which the new one's REVOKE doesn't touch, and what was revoked came back.) None: nothing of the kind.
fn given_away(base: &Catalog, mine: &Catalog, cur: &Catalog) -> Option<[Catalog; 3]> {
    if mine.acls.is(&base.acls) && cur.acls.is(&base.acls) {
        return None;
    }
    let mut sides: Option<[Catalog; 3]> = None;
    for (class, oid) in acls_changed(base, mine).union(&acls_changed(base, cur)).copied() {
        let Some([b, m, c]) = owners_of([base, mine, cur], class, oid) else { continue };
        let to = if m != b { m } else { c };
        if b == m && b == c {
            continue;
        }
        for (side, from) in sides.get_or_insert_with(|| [base.clone(), mine.clone(), cur.clone()]).iter_mut().zip([b, m, c]) {
            for a in side.acls.iter_mut().filter(|a| a.class == class && a.oid == oid) {
                a.acl = new_owner_acl(&a.acl, from, to);
            }
        }
    }
    sides
}

/// The owner of an object on each of three sides (None: it isn't there on one, or has none).
fn owners_of(sides: [&Catalog; 3], class: u32, oid: u32) -> Option<[u32; 3]> {
    if class == crate::catalog::shdepend::DATABASE {
        return crate::catalog::shared::SharedCatalog::owners_of(class, oid, sides.map(|c| (&c.databases, &c.tablespaces)));
    }
    let of = |c: &Catalog| c.acl_owner(class, oid, 0);
    Some([of(sides[0])?, of(sides[1])?, of(sides[2])?])
}

/// No right is left whose grantor's grant option doesn't come from the owner, where both sides changed an object's ACL: one
/// took the option back while the other granted by it, or each granted it to the other's grantor. (REVOKE and GRANT ask for
/// that themselves: 2BP01, or CASCADE; 0LP01.) Not what a side has already.
fn grants_stand(base: &Catalog, mine: &Catalog, cur: &Catalog, out: &Catalog) -> Result<()> {
    if mine.acls.is(&base.acls) || cur.acls.is(&base.acls) {
        return Ok(());
    }
    let lost = |c: &Catalog, class: u32, oid: u32, owner: u32| -> BTreeMap<(i32, u32, u32), u32> {
        let own: Vec<&ObjAcl> = c.acls.iter().filter(|a| a.class == class && a.oid == oid).collect();
        let mut out = BTreeMap::new();
        for a in &own {
            // (A column's right may rest on the table's option.)
            let all: Vec<&AclItem> = own.iter().filter(|x| x.sub == a.sub || x.sub == 0).flat_map(|x| &x.acl).collect();
            let held = based_options(&all, owner);
            let bare = a.acl.iter().map(|i| ((a.sub, i.grantee, i.grantor), i.privs & !held.get(&i.grantor).copied().unwrap_or(0)));
            out.extend(bare.filter(|x| x.1 != 0));
        }
        out
    };
    for (class, oid) in acls_changed(base, mine).intersection(&acls_changed(base, cur)).copied() {
        // (On every side the owner is the new one, to whom `given_away` has moved the ACLs. Asked for the old one's, a
        // side had no right with a basis, and excused what the merge left without one.)
        let Some([b, m, c]) = owners_of([base, mine, cur], class, oid) else { continue };
        let owner = if m != b { m } else { c };
        let had = [lost(mine, class, oid, owner), lost(cur, class, oid, owner)];
        if lost(out, class, oid, owner).iter().any(|(k, p)| p & !had.iter().fold(0, |m, h| m | h.get(k).copied().unwrap_or(0)) != 0) {
            return Err(conflict());
        }
    }
    Ok(())
}

/// The cluster-wide catalogs others changed since `base`, which `mine` was made from, against what `mine`
/// changed in them. (A commit has merged those of a newer version into its own already.)
fn shared_apart(base: &Catalog, mine: &Catalog, cur: &Catalog) -> Result<()> {
    use crate::catalog::shared::SharedCatalog;
    if base.shared_stamp == cur.shared_stamp || mine.shared_stamp != base.shared_stamp || SharedCatalog::alike(base, mine) {
        return Ok(());
    }
    // (Comments on databases, which need their oids, go the way of the others.)
    let none = Default::default();
    let [b, m, c] = [base, mine, cur].map(|x| SharedCatalog::extract(x, &none));
    SharedCatalog::merged(&b, &m, &c).map(|_| ())
}

/// Whether `side` changed anything since `base` of one of the tables `oids`, there in `base`: what
/// `touched` would have of them, without going through all `side` changed.
fn touches(base: &Catalog, side: &Catalog, oids: &[u32]) -> bool {
    let own = |oid: u32| {
        let (Some(b), Some(s)) = (base.index_table(oid), side.index_table(oid)) else { return true };
        !std::sync::Arc::ptr_eq(&b, &s)
            || (b.indexes.iter().chain(&b.pkey_index)).any(|i| !persist::same_record(base, side, 3, *i))
            || !persist::same_record(base, side, persist::FILENODE_TAG, oid)
            || base.children(oid) != side.children(oid)
            || referrers(base, oid) != referrers(side, oid)
    };
    // (What is a table's by its own record alone: views, triggers, policies, statistics, rules.)
    let beside = persist::changed_record_keys_of(base, side, &[4, 16, 17, 19, 47]);
    oids.iter().any(|o| own(*o)) || {
        let beside = touched(base, side, &beside);
        oids.iter().any(|o| beside.contains_key(o))
    }
}

/// The records `same_names` compares: types, functions, triggers, policies, extended statistics,
/// operators, publications, rules.
const NAMED: &[u8] = &[6, 7, 11, 12, 13, 16, 17, 19, 20, 37, 47];

/// Objects other than relations (whose names `reindex_rels` checks) that both sides made under one
/// name, and one that both dropped where a side made it again (ALTER COLUMN TYPE makes extended
/// statistics anew): the other's DROP would be lost.
/// (`changed`, `theirs`: the records each changed.)
fn same_names(base: &Catalog, mine: &Catalog, cur: &Catalog, changed: &[(u8, u32)], theirs: &[(u8, u32)]) -> Result<()> {
    let name = |c: &Catalog, tag: u8, oid: u32| -> Result<Option<String>> {
        let Some(v) = persist::record_json(c, tag, oid)? else { return Ok(None) };
        let at = |k: &str| v.get(k).map(Value::to_string).unwrap_or_default();
        let args: Vec<String> = v.get("args").and_then(Value::as_array).filter(|_| tag == 13).into_iter().flatten().filter_map(|a| a.get(1).map(Value::to_string)).collect();
        let kind = if matches!(tag, 6 | 7 | 11 | 12) { 6 } else { tag };
        Ok(Some(format!("{kind} {} {} {} {} {args:?}", at("schema"), at("table"), at("name"), if tag == 20 { at("left") + &at("right") } else { String::new() })))
    };
    let of = |side: &Catalog, keys: &[(u8, u32)], new: bool| -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        for &(tag, oid) in keys.iter().filter(|(t, _)| NAMED.contains(t)) {
            let (was, is) = (name(base, tag, oid)?, name(side, tag, oid)?);
            match (new, was, is) {
                (true, None, Some(n)) => _ = out.insert(n),
                (false, Some(n), None) => _ = out.insert(n),
                _ => {}
            }
        }
        Ok(out)
    };
    let (made, gone) = (of(mine, changed, true)?, of(mine, changed, false)?);
    let (made2, gone2) = (of(cur, theirs, true)?, of(cur, theirs, false)?);
    let remade = gone.intersection(&gone2).any(|n| made.contains(n) || made2.contains(n));
    if remade || made.intersection(&made2).next().is_some() { Err(conflict()) } else { Ok(()) }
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

/// Whether `c` has no relation `oid`.
fn gone(c: &Catalog, oid: u32) -> bool {
    !(c.tables.contains_key(&oid) || c.indexes.contains_key(&oid) || c.views.contains_key(&oid) || c.sequences.contains_key(&oid))
}

/// A prepared transaction's catalog and the one its DDL started from, made again from its state
/// record when the database opens with `cur`: `hb` / `hm` are their header fields, `changes`
/// the records of its own that differ, `was` those records in the base. Everything else is as
/// `cur` has it, which its commit's `merge` leaves alone. So what others changed too since
/// conflicts at COMMIT PREPARED as it did before the restart: it neither goes over their
/// change nor keeps the database from opening.
/// (`was` is None in a record from before it was kept: its records go over the current ones.)
pub fn recovered(
    cur: &Catalog,
    hb: &Map<String, Value>,
    hm: &Map<String, Value>,
    changes: Vec<(u8, u32, Option<Bytes>)>,
    was: Option<Vec<(u8, u32, Option<Bytes>)>>,
) -> Result<(Catalog, Catalog)> {
    let make = |from: &Catalog, head: &Map<String, Value>, records: Vec<(u8, u32, Option<Bytes>)>| -> Result<Catalog> {
        let mut c = from.clone();
        persist::set_header(&mut c, head)?;
        for (tag, oid, v) in records {
            persist::apply_record(&mut c, tag, oid, v.as_deref())?;
        }
        c.reindex();
        Ok(c)
    };
    // (A record nobody changed since stays `cur`'s own entry: `merge` compares entries by
    // pointer, and would take one read again for another's change, whose statistics win.)
    // (Compared as this build has it: one that a build before wrote lacks the fields made since.)
    let mut since = Vec::new();
    let mut old = Catalog::default();
    for (tag, oid, v) in was.unwrap_or_default() {
        persist::apply_record(&mut old, tag, oid, v.as_deref())?;
        if persist::record_json(cur, tag, oid)? != persist::record_json(&old, tag, oid)? {
            since.push((tag, oid, v));
        }
    }
    let tables: Vec<u32> = changes.iter().filter(|r| r.0 == persist::TABLE_TAG).map(|r| r.1).collect();
    let base = make(cur, hb, since)?;
    let mut mine = make(&base, hm, changes)?;
    // (Prepared by a build that names no such tables: the ones it made, changed or dropped. Where `cur`'s haven't been looked
    // at either, `merge` does it.)
    for oid in tables.iter().filter(|t| !mine.tables.contains_key(t)).copied().collect::<Vec<_>>() {
        mine.partition_new_places.remove(&oid);
    }
    // (One that such a build made there may have its rows and bounds in the order before: `Txn::unplaced`.)
    if hm.get("places_checked").and_then(Value::as_bool) != Some(true) {
        let made: Vec<u32> = (tables.into_iter())
            .filter(|t| !cur.tables.contains_key(t) && mine.tables.get(t).is_some_and(|t| crate::catalog::partition::reordered(&mine, t)))
            .collect();
        mine.partition_old_order.extend(made);
    }
    match cur.places_checked {
        true => looked_at(base, mine, cur),
        false => Ok((base, mine)),
    }
}

/// A prepared transaction's catalogs with what the first login of its database found out about partitioned tables
/// (`Catalog::look_at_places`), as `cur` has it. A table that is alike in two of them then is one entry: `merge` would take
/// two for a change.
fn looked_at(mut base: Catalog, mut mine: Catalog, cur: &Catalog) -> Result<(Catalog, Catalog)> {
    fn share(c: &mut Catalog, with: &Catalog) -> Result<()> {
        for (tag, oid) in persist::changed_record_keys_of(c, with, &[persist::TABLE_TAG]) {
            let j = persist::record_json(c, tag, oid)?;
            if j.is_some() && j == persist::record_json(with, tag, oid)? {
                persist::copy_record(with, c, tag, oid);
            }
        }
        Ok(())
    }
    base.look_at_places();
    mine.adopt_partition_classes(&base);
    mine.look_at_places();
    share(&mut base, cur)?;
    share(&mut mine, cur)?;
    share(&mut mine, &base)?;
    Ok((base, mine))
}

/// A value that may be absent on any side (absent: not there, or a default skipped).
fn merge_opt(b: Option<&Value>, m: Option<&Value>, c: Option<&Value>, at: At) -> Result<Option<Value>> {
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
            merge_value(b.unwrap_or(&empty), m, c, at).map(Some)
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
                if let Some(v) = merge_opt(b.and_then(|b| b.get(k)), m.get(k), c.get(k), At { tag: persist::SEQUENCE_TAG, path: k })? {
                    out.insert(k.into(), v);
                }
            }
            Ok(Some(Value::Object(out)))
        }
        (Some(m), Some(_)) => Ok(Some(m.clone())),
        _ => merge_opt(b, m, c, At { tag: persist::SEQUENCE_TAG, path: "" }),
    }
}

/// Where a value stands: in a record of `tag` (0: the header), under the fields `path` names
/// (dotted; a list's items are at the list's own).
#[derive(Clone, Copy)]
struct At<'a> {
    tag: u8,
    path: &'a str,
}

/// How a list both changed is merged.
enum List {
    /// By position: each item one side's (a table's columns, whose positions the rows, the
    /// indexes, the constraints and the statistics hold).
    Positions,
    /// Item by item, each found by its key. (As sets, two changes of one item were two items: a
    /// constraint one validated and the other renamed, two ACLs of one object.)
    Keyed(fn(&Value) -> Option<String>),
    /// Items without an order that matters, nor anything but themselves.
    Set,
    /// The current catalog's (statistics: as `STATS_TAGS`).
    Current,
    /// One value: its order or its items' positions mean something, or another list goes with it.
    Whole,
}

fn list_of(at: At) -> List {
    /// The fields `of` of an object, or the items at them of an array.
    fn key(x: &Value, of: &[&str]) -> Option<String> {
        let mut out = String::new();
        for k in of {
            let v = match k.parse::<usize>() {
                Ok(i) => x.get(i),
                Err(_) => x.get(*k),
            };
            out += &v.unwrap_or(&Value::Null).to_string();
            out.push(' ');
        }
        Some(out)
    }
    // "name=value"
    fn option(x: &Value) -> Option<String> {
        x.as_str().map(|s| s.split('=').next().unwrap_or(s).to_string())
    }
    // (A materialized view's storage is a table.)
    let (tag, path) = match (at.tag, at.path.strip_prefix("storage.")) {
        (4, Some(path)) => (2, path),
        _ => (at.tag, at.path),
    };
    // (Tags as `persist::stored_fields` numbers them: 2 tables, 3 indexes, 4 views, 15 extensions,
    // 19 extended statistics, 30 to 32 foreign wrappers, servers and user mappings, 34 tablespaces,
    // 37 publications, 51 a subscription's tables.)
    match (tag, path) {
        (19, "data") => List::Current,
        (2, "columns") => List::Positions,
        (2, "constraints") => List::Keyed(|x| {
            // (Constraints from before they had oids: by name.)
            let k = if x.get("oid").and_then(Value::as_u64).unwrap_or(0) == 0 { "name" } else { "oid" };
            key(x, &[k])
        }),
        (2, "indexes" | "inherits") => List::Set,
        (2, "foreign.col_options") => List::Keyed(|x| key(x, &["0"])),
        (2, "options" | "foreign.options") | (3 | 4 | 30..=32 | 34, "options") => List::Keyed(option),
        (15, "members") => List::Set,
        (15, "config") => List::Keyed(|x| key(x, &["0"])),
        (37, "rels") => List::Keyed(|x| key(x, &["rel"])),
        (37, "schemas") => List::Keyed(|x| key(x, &["schema"])),
        (51, "") => List::Keyed(|x| key(x, &["relid"])),
        (0, "acls") => List::Keyed(|x| key(x, &["class", "oid", "sub"])),
        (0, "default_acls") => List::Keyed(|x| key(x, &["role", "schema", "objtype"])),
        (0, "acls.acl" | "default_acls.acl") => List::Keyed(|x| key(x, &["grantee", "grantor"])),
        (0, "members") => List::Keyed(|x| key(x, &["role", "member", "grantor"])),
        (0, "role_settings") => List::Keyed(|x| key(x, &["role", "database"])),
        (0, "role_settings.settings") => List::Keyed(|x| key(x, &["0"])),
        (0, "extensions" | "parameters") => List::Keyed(|x| key(x, &["1"])),
        (0, "class_comments") => List::Keyed(|x| key(x, &["0", "1", "2"])),
        (0, "depend_edits.added" | "depend_edits.removed") => List::Set,
        _ => List::Whole,
    }
}

/// `merge_value` of two lists of columns: a position only one side changed is that side's, and
/// only one may have added any. Never moved: a row holds its values by them.
fn merge_positions(b: &[Value], m: &[Value], c: &[Value]) -> Result<Value> {
    if m.len() < b.len() || c.len() < b.len() || m.len() > b.len() && c.len() > b.len() {
        return Err(conflict());
    }
    let mut out = Vec::with_capacity(m.len().max(c.len()));
    for ((b, m), c) in b.iter().zip(m).zip(c) {
        out.push(match (m == b, c == b || c == m) {
            (true, _) => c.clone(),
            (_, true) => m.clone(),
            _ => return Err(conflict()),
        });
    }
    let longer = if m.len() > b.len() { m } else { c };
    out.extend_from_slice(&longer[b.len()..]);
    Ok(Value::Array(out))
}

/// `merge_value` of two lists whose items have keys: the current one's order, then what only
/// this transaction added.
fn merge_items(b: &[Value], m: &[Value], c: &[Value], key: fn(&Value) -> Option<String>, at: At) -> Result<Value> {
    type Items<'a> = std::collections::HashMap<String, &'a Value>;
    let by_key = |l: &'_ [Value]| -> Result<Vec<String>> { l.iter().map(|x| key(x).ok_or_else(conflict)).collect() };
    let (bk, mk, ck) = (by_key(b)?, by_key(m)?, by_key(c)?);
    let items = |keys: &[String], l: &'_ [Value]| -> Result<()> {
        let distinct: std::collections::HashSet<&String> = keys.iter().collect();
        if distinct.len() == l.len() { Ok(()) } else { Err(conflict()) }
    };
    items(&bk, b)?;
    items(&mk, m)?;
    items(&ck, c)?;
    let bi: Items = bk.into_iter().zip(b).collect();
    let mi: Items = mk.iter().cloned().zip(m).collect();
    let ci: Items = ck.iter().cloned().zip(c).collect();
    // (Gone on both sides, but one made it again under another key, as ALTER COLUMN TYPE does a
    // constraint: the other's DROP or change of it would be lost.)
    let name = |x: &Value| x.get("name").cloned();
    for (_, old) in bi.iter().filter(|(k, _)| !mi.contains_key(*k) || !ci.contains_key(*k)) {
        let Some(n) = name(old) else { continue };
        let again = |l: &Items| l.iter().any(|(k, x)| !bi.contains_key(k) && name(x).as_ref() == Some(&n));
        if again(&mi) != again(&ci) && (again(&mi) && !ci.values().any(|x| x == old) || again(&ci) && !mi.values().any(|x| x == old)) {
            return Err(conflict());
        }
    }
    let mut out = Vec::with_capacity(c.len().max(m.len()));
    for k in ck.iter().chain(mk.iter().filter(|k| !ci.contains_key(*k))) {
        let (b, m, c) = (bi.get(k).copied(), mi.get(k).copied(), ci.get(k).copied());
        // (Both made it: neither's is a change of the other's. An object's first GRANT and its first
        // REVOKE each start from the default rights: put together, PUBLIC kept what was revoked.)
        if b.is_none() && m.is_some() && c.is_some() && m != c {
            return Err(conflict());
        }
        out.extend(merge_opt(b, m, c, at)?);
    }
    Ok(Value::Array(out))
}

fn merge_value(b: &Value, m: &Value, c: &Value, at: At) -> Result<Value> {
    if m == b {
        return Ok(c.clone());
    }
    if c == b || c == m {
        return Ok(m.clone());
    }
    // (A stored definition is one value: a side's text with the other's decisions of what its names mean is neither's.)
    let definition = |v: &Value| v.get("sql").is_some() && v.get("uses").is_some();
    if definition(m) || definition(c) {
        return Err(conflict());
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
                    let path = if at.path.is_empty() { k.clone() } else { format!("{}.{k}", at.path) };
                    merge_opt(b.get(k), m.get(k), c.get(k), At { tag: at.tag, path: &path })?
                };
                if let Some(v) = v {
                    out.insert(k.clone(), v);
                }
            }
            Ok(Value::Object(out))
        }
        (Value::Array(b), Value::Array(m), Value::Array(c)) => {
            match list_of(at) {
                List::Positions => return merge_positions(b, m, c),
                List::Keyed(key) => return merge_items(b, m, c, key, at),
                List::Whole => return Err(conflict()),
                List::Current => return Ok(Value::Array(c.clone())),
                List::Set => {}
            }
            // (By the items' text in hash sets: comparing every pair was quadratic.)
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

/// Whether the relations both sides changed something of fit together, though neither changed what
/// the other did. A session's catalog is as old as its transaction's first DDL, so a change can
/// have been made of a table that another session had altered since: what it wrote then holds the
/// old column names, or rows laid out as the table was. The merge of the two fails as a conflict
/// does; stored, it would be a table that can't be written, or read as something else.
fn check_tables(base: &Catalog, (mine, changed): (&Catalog, &[(u8, u32)]), cur: &Catalog, out: &Catalog) -> Result<()> {
    let ours = touched(base, mine, changed);
    if ours.is_empty() {
        return Ok(());
    }
    let theirs_changed = persist::changed_record_keys(base, cur);
    let theirs = touched(base, cur, &theirs_changed);
    for (oid, m) in &ours {
        let Some(c) = theirs.get(oid) else { continue };
        let (Some(bt), Some(mt), Some(ct)) = (base.index_table(*oid), mine.index_table(*oid), cur.index_table(*oid)) else {
            // (One dropped it: what the other did of it goes nowhere. Its own record is a
            // conflict already.)
            match base.index_table(*oid).is_some() {
                true => return Err(conflict()),
                false => continue,
            }
        };
        // Its rows written again, or gone, as the table was: a column the other added, with its
        // values, and an index it made would hold the rows from before.
        if m.rewritten && (!alike(&ct.columns, &bt.columns) || ct.indexes != bt.indexes || ct.pkey_index != bt.pkey_index) {
            return Err(conflict());
        }
        // Columns one side renamed, retyped or dropped, and what the other wrote that names
        // columns.
        if reshaped(&bt, &mt) && c.names_columns || reshaped(&bt, &ct) && m.names_columns {
            return Err(conflict());
        }
        // A child or partition one side gave it, or took from it, and what the other did that every
        // child follows; two new partitions, whose bounds weren't compared.
        if m.children && (c.shape || c.children && bt.partkey.is_some()) || c.children && m.shape {
            return Err(conflict());
        }
        // Emptied beside a new foreign key that refers to it.
        if m.rewritten && referrers(base, *oid) != referrers(cur, *oid) {
            return Err(conflict());
        }
        whole(*oid, [mine, cur], out)?;
        // (A foreign key one side made is on the table that has it, which the other needn't have
        // touched when it took the key or the type it refers to.)
        let old = referrers(base, *oid);
        for (t, k) in referrers(out, *oid).into_iter().filter(|r| !old.contains(r)) {
            debug_assert!(k != 0 || t != 0);
            whole(t, [mine, cur], out)?;
        }
    }
    Ok(())
}

/// What one side changed of a table.
#[derive(Default)]
struct Touched {
    /// Its rows are stored anew (a rewrite, TRUNCATE).
    rewritten: bool,
    /// Something that names its columns in text was made or changed.
    names_columns: bool,
    /// Its columns, indexes, constraints or triggers changed.
    shape: bool,
    /// A table became its child, or no longer is one.
    children: bool,
}

/// The tables, by oid, `side` changed since `base`, itself or what belongs to them. (A table a new
/// foreign key references too.) `changed`: the records that differ.
fn touched(base: &Catalog, side: &Catalog, changed: &[(u8, u32)]) -> std::collections::BTreeMap<u32, Touched> {
    use crate::catalog::ConstraintKind;
    let mut all: std::collections::BTreeMap<u32, Touched> = Default::default();
    for &(tag, oid) in changed {
        // (2 tables, 3 indexes, 4 views, 16 triggers, 17 policies, 19 extended statistics, 47 rules.)
        match tag {
            2 => {
                let (was, now) = (base.tables.get(&oid), side.tables.get(&oid));
                let parents = |t: Option<&std::sync::Arc<Table>>| t.map_or(Vec::new(), |t| t.inherits.clone());
                if parents(was) != parents(now) || was.map(|t| &t.partbound) != now.map(|t| &t.partbound) {
                    for p in parents(was).into_iter().chain(parents(now)) {
                        all.entry(p).or_default().children = true;
                    }
                }
                let mut named = false;
                if let Some(t) = now {
                    for k in &t.constraints {
                        if was.is_some_and(|w| w.constraints.iter().any(|x| x.oid == k.oid && x.kind == k.kind)) {
                            continue;
                        }
                        named |= matches!(k.kind, ConstraintKind::Check { .. });
                        if let ConstraintKind::ForeignKey { ref_table, .. } = k.kind {
                            all.entry(ref_table).or_default();
                        }
                    }
                    named |= t.columns.iter().enumerate().any(|(i, c)| {
                        c.generated.is_some() && was.and_then(|w| w.columns.get(i)).is_none_or(|w| w.generated != c.generated)
                    });
                }
                let entry = all.entry(oid).or_default();
                entry.names_columns |= named;
                entry.shape |= was.zip(now).is_none_or(|(was, now)| outdated(was, now));
            }
            persist::FILENODE_TAG if side.index_table(oid).is_some() => all.entry(oid).or_default().rewritten = true,
            3 => {
                let Some(i) = side.indexes.get(&oid).or_else(|| base.indexes.get(&oid)) else { continue };
                let text = i.predicate.is_some() || i.columns.iter().any(|c| matches!(c.key, crate::catalog::IndexKey::Expr(_)));
                all.entry(i.table).or_default().names_columns |= text && side.indexes.contains_key(&oid);
            }
            4 => {
                // (A view's query, by the tables it reads.)
                let Some(v) = side.views.get(&oid) else { continue };
                if let Some(s) = &v.storage {
                    all.entry(s.oid).or_default();
                }
                if base.views.get(&oid).is_none_or(|b| b.query != v.query) {
                    for (_, d) in v.query.uses.users() {
                        all.entry(d).or_default().names_columns = true;
                    }
                }
            }
            16 => {
                let Some(t) = side.triggers.get(&oid) else { continue };
                let entry = all.entry(t.table).or_default();
                entry.names_columns |= t.when.is_some();
                entry.shape = true;
            }
            17 => {
                let Some(p) = side.policies.get(&oid) else { continue };
                all.entry(p.table).or_default().names_columns = true;
            }
            19 => {
                let Some(x) = side.statistics.get(&oid) else { continue };
                all.entry(x.table).or_default().names_columns |= !x.exprs.is_empty();
            }
            47 => {
                let Some(r) = side.rules.get(&oid) else { continue };
                all.entry(r.table).or_default().names_columns = true;
            }
            _ => {}
        }
    }
    all
}

/// Whether rows written to `now` as the table was in `was` would be wrong there: a column added,
/// whose values an UPDATE would lose, or dropped or retyped, an index their entries would miss, a
/// constraint they weren't checked by.
pub fn outdated(was: &Table, now: &Table) -> bool {
    let kinds = |t: &Table| t.constraints.iter().map(|k| (k.oid, k.kind.clone())).collect::<Vec<_>>();
    (&was.indexes, was.pkey_index) != (&now.indexes, now.pkey_index) || !alike(&was.columns, &now.columns) || kinds(was) != kinds(now)
}

/// The foreign keys that refer to table `rel`: (their table, their oid).
fn referrers(c: &Catalog, rel: u32) -> Vec<(u32, u32)> {
    c.referencing_fks(rel).into_iter().map(|(t, k)| (t.oid, k.oid)).collect()
}

fn alike<T: serde::Serialize>(a: &T, b: &T) -> bool {
    matches!((serde_json::to_value(a), serde_json::to_value(b)), (Ok(a), Ok(b)) if a == b)
}

/// Whether a column of `a` has another name or type in `b`, or is gone there.
fn reshaped(a: &Table, b: &Table) -> bool {
    a.columns.len() > b.columns.len()
        || a.columns.iter().zip(&b.columns).any(|(a, b)| {
            (&a.name, &a.ty, a.dropped, a.domain, &a.collation) != (&b.name, &b.ty, b.dropped, b.domain, &b.collation)
        })
}

/// Table `oid` of the merged catalog `out` holds together: its live columns' names are distinct,
/// each column is where one of the `sides` has it, and the numbers its constraints, indexes,
/// triggers and statistics keep are of columns that are there, an index's of the types it was made
/// over.
fn whole(oid: u32, sides: [&Catalog; 2], out: &Catalog) -> Result<()> {
    use crate::catalog::{ConstraintKind, IndexKey};
    let Some(t) = out.index_table(oid) else { return Ok(()) };
    let mut names = std::collections::HashSet::new();
    let live = |n: usize| t.columns.get(n).is_some_and(|c| !c.dropped);
    let mut good = t.live_columns().all(|(_, c)| names.insert(&c.name));
    let was = sides.map(|s| s.index_table(oid));
    good &= t.columns.iter().enumerate().all(|(i, c)| was.iter().flatten().any(|w| w.columns.get(i).is_some_and(|w| alike(w, c))));
    good &= t.pkey.iter().flatten().all(|&c| live(c));
    good &= t.partkey.iter().flat_map(|k| k.cols.iter().filter_map(|c| c.col)).all(live);
    let (mut oids, mut names) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    for k in &t.constraints {
        good &= (k.oid == 0 || oids.insert(k.oid)) && names.insert(&k.name);
        good &= match &k.kind {
            ConstraintKind::PrimaryKey { index } | ConstraintKind::Unique { index } | ConstraintKind::Exclusion { index, .. } => {
                out.indexes.get(index).is_some_and(|i| i.table == oid)
            }
            ConstraintKind::NotNull { column } => live(*column),
            ConstraintKind::ForeignKey { columns, ref_table, ref_columns, index, .. } => {
                // (Of the types they have on a side that has the constraint.)
                let made = was.iter().zip(sides).find_map(|(w, s)| {
                    let w = w.as_ref().filter(|w| w.constraints.iter().any(|x| x.oid == k.oid && x.kind == k.kind))?;
                    Some((w, s.tables.get(ref_table)?))
                });
                made.zip(out.tables.get(ref_table)).is_some_and(|((from, to), now)| {
                    let keys = |i: &crate::catalog::Index| {
                        let mut of: Vec<Option<usize>> =
                            i.columns.iter().map(|c| if let IndexKey::Column(n) = c.key { Some(n) } else { None }).collect();
                        of.sort_unstable();
                        of
                    };
                    let mut to_keys: Vec<Option<usize>> = ref_columns.iter().map(|c| Some(*c)).collect();
                    to_keys.sort_unstable();
                    (k.period.is_some()
                        || now.indexes.iter().chain(&now.pkey_index).filter_map(|x| out.indexes.get(x)).any(|i| i.unique && i.predicate.is_none() && keys(i) == to_keys && (*index == 0 || i.first_oid() == *index)))
                        && columns.len() == ref_columns.len()
                        && columns.iter().all(|&c| live(c) && from.columns.get(c).is_some_and(|w| w.ty == t.columns[c].ty))
                        && ref_columns.iter().all(|&c| {
                            now.columns.get(c).is_some_and(|n| !n.dropped && to.columns.get(c).is_some_and(|w| w.ty == n.ty))
                        })
                })
            }
            ConstraintKind::Check { .. } => true,
        };
    }
    for ix in t.indexes.iter().chain(&t.pkey_index) {
        let Some(i) = out.indexes.get(ix).filter(|i| i.table == oid) else { return Err(conflict()) };
        let keys = i.columns.iter().filter_map(|c| match c.key {
            IndexKey::Column(n) => Some(n),
            IndexKey::Expr(_) => None,
        });
        // (As the side that has this very entry has the table.)
        let made = sides.iter().zip(&was).find(|(s, _)| s.indexes.get(ix).is_some_and(|x| std::sync::Arc::ptr_eq(x, i)));
        for n in keys.chain(i.include.iter().copied()) {
            let of = made.and_then(|(_, w)| w.as_ref()).or(was[0].as_ref()).and_then(|w| w.columns.get(n));
            good &= live(n) && of.is_some_and(|w| (&w.ty, &w.collation) == (&t.columns[n].ty, &t.columns[n].collation));
        }
    }
    good &= out.triggers.values().filter(|x| x.table == oid).all(|x| x.columns.iter().all(|&c| live(c)));
    good &= out.statistics.values().filter(|x| x.table == oid).all(|x| x.columns.iter().all(|&c| live(c)));
    if good { Ok(()) } else { Err(conflict()) }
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

    /// A stored definition both changed is a conflict, though one changed its text alone and the other
    /// what its names mean alone.
    #[test]
    fn a_definition_is_one_value() {
        let def = |sql: &str, f: u32| serde_json::json!({"name": "c", "kind": {"Check": {"expr": {"sql": sql, "uses": {"version": 2, "answers": [["f", f]]}}}}});
        let at = At { tag: 2, path: "constraints" };
        let (b, m, c) = (def("f(a)", 1), def("g(a)", 1), def("f(a)", 2));
        assert!(merge_value(&b, &m, &c, at).is_err());
        assert_eq!(merge_value(&b, &m, &b, at).unwrap(), m);
        assert_eq!(merge_value(&b, &b, &c, at).unwrap(), c);
        let mut named = b.clone();
        named["name"] = "d".into();
        assert_eq!(merge_value(&b, &named, &c, at).unwrap()["kind"], c["kind"]);
    }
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
        // (So while the transaction runs.)
        let moved = advance(&base, &mine, &cur).unwrap();
        assert_eq!([70_000, 70_001].map(|o| moved.relstats.get(&o).map(|s| s.tuples)), [Some(20.0), Some(5.0)]);
    }

    /// Lists both changed: columns by position, keyed ones item by item, others not at all.
    #[test]
    fn lists_merge_by_what_they_are() {
        let j = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let merge = |tag: u8, path: &str, b: &str, m: &str, c: &str| {
            merge_opt(Some(&j(b)), Some(&j(m)), Some(&j(c)), At { tag, path }).ok().flatten().map(|v| v.to_string())
        };
        // (Neither side's change moves a column; each position is one side's.)
        assert_eq!(merge(2, "columns", "[1,2,3]", "[1,20,3]", "[1,2,30]").as_deref(), Some("[1,20,30]"));
        assert_eq!(merge(2, "columns", "[1,2,3]", "[1,20,3]", "[1,2,3,4]").as_deref(), Some("[1,20,3,4]"));
        assert_eq!(merge(2, "columns", "[1,2,3]", "[1,2,3,4]", "[10,2,3]").as_deref(), Some("[10,2,3,4]"));
        assert_eq!(merge(2, "columns", "[1,2,3]", "[1,20,3]", "[1,21,3]"), None);
        assert_eq!(merge(2, "columns", "[1,2,3]", "[1,2,3,4]", "[1,2,3,5]"), None);
        assert_eq!(merge(4, "storage.columns", "[1,2]", "[10,2]", "[1,20]").as_deref(), Some("[10,20]"));
        // (Two rights given on one object: one list of both, not two lists.)
        let acl = |g: &str| format!(r#"[{{"class":1,"oid":2,"sub":0,"acl":[{{"grantee":1,"grantor":1,"privs":1}}{g}]}}]"#);
        let (two, three) = (r#",{"grantee":2,"grantor":1,"privs":1}"#, r#",{"grantee":3,"grantor":1,"privs":1}"#);
        let both = merge(0, "acls", &acl(""), &acl(two), &acl(three)).expect("two grants");
        assert_eq!(j(&both), j(&acl(&format!("{three}{two}"))));
        // (One changed, the other removed; both changed.)
        assert_eq!(merge(2, "options", r#"["a=1","b=1"]"#, r#"["a=2","b=1"]"#, r#"["b=1"]"#), None);
        assert_eq!(merge(2, "options", r#"["a=1"]"#, r#"["a=2"]"#, r#"["a=3"]"#), None);
        assert_eq!(merge(2, "options", r#"["a=1","b=1"]"#, r#"["a=2","b=1"]"#, r#"["a=1"]"#).as_deref(), Some(r#"["a=2"]"#));
        assert_eq!(merge(6, "labels", r#"["a"]"#, r#"["a","b"]"#, r#"["a","c"]"#), None);
        assert_eq!(merge(2, "indexes", "[1,2]", "[1,2,4]", "[2,3]").as_deref(), Some("[2,3,4]"));
    }

    /// Changes of one table that merge, each where the other changed nothing, but don't go together: a
    /// key or a NOT NULL of a column the other dropped, one name given twice. As they come in
    /// (`advance`) and at the commit (`merge`) alike.
    #[test]
    fn a_table_that_no_longer_holds_together_is_a_conflict() {
        use crate::catalog::{Constraint, ConstraintKind, Table};
        let dir = tempfile::tempdir().unwrap();
        let eng = crate::engine::Engine::open(crate::engine::EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "merge-test").unwrap();
        s.query("CREATE TABLE t(a int, b text)").unwrap();
        let base = (*s.state.db.catalog()).clone();
        let oid = base.tables.values().find(|t| t.name == "t").unwrap().oid;
        let with = |f: &dyn Fn(&mut Table)| {
            let mut c = base.clone();
            let mut t = (*c.tables[&oid]).clone();
            c.remove_name(t.schema, &t.name);
            f(&mut t);
            c.put_table(t);
            c
        };
        let not_null = |name: &str, column| Constraint::new(40_000 + column as u32, name.into(), ConstraintKind::NotNull { column }, true);
        let drop_b = with(&|t| t.columns[1].dropped = true);
        let mut cases = vec![(with(&|t| t.constraints.push(not_null("n", 1))), &drop_b, false)];
        cases.push((with(&|t| t.constraints.push(not_null("n", 0))), &drop_b, true));
        let named = with(&|t| t.constraints.push(not_null("n", 0)));
        cases.push((with(&|t| t.constraints.push(not_null("n", 1))), &named, false));
        for (i, (own, cur, fits)) in cases.iter().enumerate() {
            assert_eq!([advance(&base, own, cur).is_ok(), merge(&base, own, cur).is_ok()], [*fits; 2], "case {i}");
        }
        drop(s);
        eng.shutdown();
    }

    /// What belongs to a table, made by the transaction, against a change of the table by others: found as
    /// it comes in, though the transaction didn't change the table's own record (`touches`).
    #[test]
    fn what_was_made_on_a_table_others_change_is_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let eng = crate::engine::Engine::open(crate::engine::EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "merge-test").unwrap();
        s.query("CREATE TABLE t(a int PRIMARY KEY, b text)").unwrap();
        let rename = ("ALTER TABLE t RENAME b TO c", "ALTER TABLE t RENAME c TO b");
        let add = ("ALTER TABLE t ADD c int", "ALTER TABLE t DROP c");
        for (own, theirs, fits) in [
            (("CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW WHEN (NEW.b IS NULL) EXECUTE FUNCTION suppress_redundant_updates_trigger()", "DROP TRIGGER g ON t"), rename, false),
            (("CREATE VIEW v AS SELECT b FROM t", "DROP VIEW v"), rename, false),
            (("CREATE POLICY p ON t USING (b = 'x')", "DROP POLICY p ON t"), rename, false),
            (("CREATE STATISTICS st ON (a + 1), b FROM t", "DROP STATISTICS st"), rename, false),
            (("CREATE RULE r AS ON DELETE TO t DO ALSO SELECT 1", "DROP RULE r ON t"), rename, false),
            (("CREATE TABLE kid() INHERITS (t)", "DROP TABLE kid"), add, false),
            (("CREATE TABLE f(x int REFERENCES t)", "DROP TABLE f"), ("ALTER TABLE t ALTER a TYPE bigint", "ALTER TABLE t ALTER a TYPE int"), false),
            (("CREATE TABLE u(i int)", "DROP TABLE u"), add, true),
            (("CREATE VIEW v AS SELECT b FROM t", "DROP VIEW v"), ("ANALYZE t", "ANALYZE t"), true),
        ] {
            let base = s.state.db.catalog();
            let mut side = |(make, undo): (&str, &str)| {
                s.query(make).unwrap();
                let c = s.state.db.catalog();
                s.query(undo).unwrap();
                c
            };
            let (mine, cur) = (side(own), side(theirs));
            assert_eq!([advance(&base, &mine, &cur).is_ok(), merge(&base, &mine, &cur).is_ok()], [fits; 2], "{} beside {}", own.0, theirs.0);
        }
        drop(s);
        eng.shutdown();
    }

    /// Rights and memberships both sides gave: a step takes the others' lists whole only if this
    /// transaction has written to neither, else both are there.
    #[test]
    fn rights_of_both_sides_stay() {
        use crate::catalog::acl::{AuthMember, ObjAcl};
        let base = Catalog::bootstrap("postgres");
        let give = |c: &mut Catalog, oid: u32| {
            c.acls.push(ObjAcl { class: 1259, oid, sub: 0, acl: Vec::new() });
            c.members.push(AuthMember { oid, role: 10, member: oid, grantor: 10, admin: false, inherit: true, set: true });
            let role = c.roles[&10].clone();
            c.roles.insert(oid, crate::catalog::Role { oid, name: format!("r{oid}"), ..role });
        };
        let (mut own, mut cur) = (base.clone(), base.clone());
        give(&mut own, 70_000);
        give(&mut cur, 70_001);
        for (own, all) in [(&own, 2), (&base, 1)] {
            let c = advance(&base, own, &cur).unwrap();
            let has = |o: &u32| (*o - 70_000 + 1) as usize > 2 - all;
            let new = [70_000, 70_001];
            assert_eq!(new.map(|o| c.acls.iter().any(|a| a.oid == o)), new.map(|o| has(&o)), "rights");
            assert_eq!(new.map(|o| c.members.iter().any(|m| m.oid == o)), new.map(|o| has(&o)), "memberships");
            assert_eq!(new.map(|o| c.roles.contains_key(&o)), new.map(|o| has(&o)), "roles");
        }
    }

    /// One name both sides gave an object that isn't a relation: refused as it comes in, not at the commit.
    #[test]
    fn a_name_both_sides_made_is_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let eng = crate::engine::Engine::open(crate::engine::EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "merge-test").unwrap();
        for (make, drop) in [
            ("CREATE TYPE nm AS ENUM ('a')", "DROP TYPE nm"),
            ("CREATE FUNCTION nm() RETURNS int LANGUAGE sql AS 'SELECT 1'", "DROP FUNCTION nm"),
            ("CREATE PUBLICATION nm", "DROP PUBLICATION nm"),
        ] {
            let base = s.state.db.catalog();
            s.query(make).unwrap();
            let own = s.state.db.catalog();
            s.query(drop).unwrap();
            s.query(make).unwrap();
            let cur = s.state.db.catalog();
            assert_eq!([advance(&base, &own, &cur).is_ok(), merge(&base, &own, &cur).is_ok()], [false; 2], "{make}");
            assert!(advance(&base, &base, &cur).is_ok() && advance(&base, &own, &base).is_ok(), "{make}");
            s.query(drop).unwrap();
        }
        drop(s);
        eng.shutdown();
    }

    /// A transaction's catalog that took in others' commits as they came (`advance`), then
    /// committed, is what one commit merge of all of theirs gives: over random DDL of both, on
    /// objects of their own and on one relation, comment lists, statistics and header lists they
    /// share.
    #[test]
    fn moving_on_as_others_commit_ends_as_one_merge() {
        struct Rng(u64);
        impl Rng {
            fn below(&mut self, n: u32) -> u32 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((self.0 >> 33) % n as u64) as u32
            }
        }
        const SHARED: u32 = 20_100;
        // One change of `side`'s (0: the transaction, 1: the others), its `k`th.
        fn change(c: &mut Catalog, side: u32, k: u32, rng: &mut Rng, template: &crate::catalog::Table) {
            let mut mine: Vec<u32> = c.tables.keys().copied().filter(|o| *o != SHARED && *o >= 20_000 && o % 2 == side).collect();
            mine.sort();
            let one = mine.get(rng.below(mine.len().max(1) as u32) as usize).copied();
            let edit = |c: &mut Catalog, oid: u32, f: &dyn Fn(&mut crate::catalog::Table)| {
                let mut t = (*c.tables[&oid]).clone();
                c.remove_name(t.schema, &t.name);
                f(&mut t);
                c.put_table(t);
            };
            match (rng.below(9), one) {
                (0 | 1, _) => {
                    let oid = 30_000 + 2 * k + side;
                    let name = format!("n{side}_{k}");
                    c.put_table(crate::catalog::Table { oid, name, rowtype: oid + 50_000, rowarray: oid + 100_000, ..template.clone() });
                    c.next_oid = c.next_oid.max(oid + 1);
                }
                (2, Some(o)) => edit(c, o, &|t| t.name = format!("r{side}_{k}")),
                (3, Some(o)) => {
                    c.drop_table(o);
                }
                (4, _) => c.set_comment(SHARED, side as i32, format!("{side} {k}")),
                (5, Some(o)) => c.set_comment(o, 0, format!("{side} {k}")),
                (6, Some(o)) => {
                    c.relstats.insert(o, RelStats { pages: k as i32, tuples: k as f64, allvisible: 0, allfrozen: 0 });
                }
                (7, _) => c.class_comments.push((SHARED, side, k as i32, "c".into())),
                _ if side == 0 => edit(c, SHARED, &|t| t.owner = 10 + k),
                _ => edit(c, SHARED, &|t| t.name = format!("shared{k}")),
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let eng = crate::engine::Engine::open(crate::engine::EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "merge-test").unwrap();
        s.query("CREATE TABLE template(a int, b text)").unwrap();
        let mut start = (*s.state.db.catalog()).clone();
        let template = start.tables.values().find(|t| t.name == "template").map(|t| (**t).clone()).unwrap();
        for oid in (20_000..20_012).chain([SHARED]) {
            let name = format!("t{oid}");
            start.put_table(crate::catalog::Table { oid, name, rowtype: oid + 50_000, rowarray: oid + 100_000, ..template.clone() });
        }
        for seed in 0..300u64 {
            let mut rng = Rng(seed * 7919 + 1);
            let (mut cur, mut plain) = (start.clone(), start.clone());
            let (mut base, mut own) = (start.clone(), start.clone());
            for k in 0..40 {
                match rng.below(3) {
                    0 => change(&mut cur, 1, k, &mut rng, &template),
                    1 => {
                        // (The same change of both, whatever else they hold.)
                        let mut again = Rng(rng.0);
                        change(&mut own, 0, k, &mut rng, &template);
                        change(&mut plain, 0, k, &mut again, &template);
                    }
                    _ => {
                        own = advance(&base, &own, &cur).unwrap_or_else(|e| panic!("seed {seed}, change {k}: {}", e.message));
                        base = cur.clone();
                        // Nothing of theirs is left between the two.
                        for (tag, oid) in persist::changed_record_keys(&base, &own) {
                            assert!(oid == SHARED || oid % 2 == 0, "seed {seed}, change {k}: record {tag} of {oid}");
                        }
                    }
                }
            }
            let (moved, once) = (merge(&base, &own, &cur).unwrap(), merge(&start, &plain, &cur).unwrap());
            for (tag, oid) in persist::changed_record_keys(&once, &moved) {
                if ![persist::COMMENTS_TAG, persist::CLASS_ORDER_TAG].contains(&tag) {
                    let j = |c: &Catalog| persist::record_json(c, tag, oid).unwrap();
                    assert_eq!(j(&moved), j(&once), "seed {seed}: record {tag} of {oid}");
                }
            }
            let comments = |c: &Catalog| {
                let mut all: Vec<_> = c.comments_in_order().iter().map(|x| format!("{x:?}")).collect();
                all.sort();
                all
            };
            assert_eq!(comments(&moved), comments(&once), "seed {seed}");
            let order = |c: &Catalog| {
                // (SHARED's row both moved: `advance` says where it is.)
                let mut all: Vec<u32> = c.tables.keys().copied().filter(|o| *o != SHARED).collect();
                all.sort_by_key(|o| c.class_scan_key(*o));
                all
            };
            assert_eq!(order(&moved), order(&once), "seed {seed}");
            assert_eq!((moved.next_oid, &moved.class_comments), (once.next_oid, &once.class_comments), "seed {seed}");
            assert!(moved.names_eq(&once), "seed {seed}");
        }
    }

    /// What both changed differently is an error, and leaves the transaction what it had.
    #[test]
    fn moving_on_over_a_conflict_fails() {
        let base = Catalog::bootstrap("postgres");
        let (mut own, mut cur) = (base.clone(), base.clone());
        let role = |c: &mut Catalog, n: &str| c.roles.values_mut().next().unwrap().name = n.into();
        role(&mut own, "ours");
        role(&mut cur, "theirs");
        assert_eq!(advance(&base, &own, &cur).unwrap_err().code, code::SERIALIZATION_FAILURE);
        // One name both made, of objects whose names nothing reserves.
        let (mut own, mut cur) = (base.clone(), base.clone());
        for (c, oid, name) in [(&mut own, 70_000, "p"), (&mut cur, 70_001, "p")] {
            let p = crate::catalog::pubsub::Publication {
                oid,
                name: name.into(),
                owner: 10,
                all_tables: false,
                insert: true,
                update: true,
                delete: true,
                truncate: true,
                via_root: false,
                gencols: 'n',
                rels: Vec::new(),
                schemas: Vec::new(),
            };
            c.publications.insert(oid, std::sync::Arc::new(p));
        }
        assert_eq!(advance(&base, &own, &cur).unwrap_err().code, code::SERIALIZATION_FAILURE);
    }
}

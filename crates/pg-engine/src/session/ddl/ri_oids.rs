//! Foreign keys whose triggers have the oids of something else.
//!
//! A key's triggers aren't stored: their oids are made up from the constraint's (`trigger::ri_triggers`), which was given out with
//! them, in one block. Two things made keys whose oids weren't theirs, so that what was made next has them too, another key's
//! triggers or somebody's own, and went with a DROP of the one or the other:
//! - DETACH PARTITION gave a partition's key the two after its action triggers' for its check triggers, and made keys of their own of
//!   what a partition's own key has for the partitions of the table it refers to;
//! - ALTER TYPE of a column of a key that isn't enforced made the key anew with one oid, and it was enforced again.
//!
//! The first left the partition's own key without them, too: rows had to be in every partition, and once somebody had dropped those keys,
//! nothing kept the rows that the key refers to.
//!
//! None of it happens any more (`detach_partition`, `rebuild_fk`). A database where it did is mended here, before a session of it.

use crate::catalog::{Catalog, Constraint, ConstraintKind, Table};
use crate::error::Result;
use crate::txn::Database;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Present once no key of the database has an oid that isn't its own (no format change: older builds ignore the key, and after one of
/// them has run, nobody looks again).
const CHECKED: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x2e];

/// Whether it was done here (kept in memory after the first look).
pub fn checked(db: &Database) -> Result<bool> {
    if db.ri_oids_checked.load(Relaxed) {
        return Ok(true);
    }
    let checked = db.store.get(CHECKED, db.store.visible_ts())?.is_some();
    db.ri_oids_checked.fetch_or(checked, Relaxed);
    Ok(checked)
}

pub fn set_checked(db: &Database) -> Result<()> {
    db.store.commit(vec![(CHECKED.to_vec(), Some(bytes::Bytes::new()))], |_| Ok(()))?;
    db.ri_oids_checked.store(true, Relaxed);
    Ok(())
}

/// What was mended.
#[derive(Default)]
pub struct Mended {
    /// Keys that a partition's own key has back, or has anew.
    pub gathered: usize,
    /// The keys (table.constraint) that had been cut off from these, valid ones: rows they refer to may be gone.
    pub unsure: Vec<String>,
    /// Keys that got oids of their own.
    pub parted: usize,
}

impl Mended {
    pub fn count(&self) -> usize {
        self.gathered + self.unsure.len() + self.parted
    }
}

/// Mend the foreign keys of `cat`. Nothing is left to do then.
pub fn mend(cat: &mut Catalog) -> Mended {
    let mut done = Mended::default();
    let mut cut: Vec<u32> = Vec::new();
    for o in with_keys(cat) {
        let Some(mut t) = cat.tables.get(&o).map(|t| (**t).clone()) else { continue };
        let before = done.gathered;
        for k in t.constraints.iter().filter(|c| is_fk(c) && c.parent == 0).map(|c| c.oid).collect::<Vec<_>>() {
            let Some(key) = t.constraints.iter().find(|c| c.oid == k && c.parent == 0).cloned() else { continue };
            let had = done.gathered;
            let left = left_over(cat, &t, &key);
            gather(cat, &mut t, k, &key.name, false, &mut done.gathered);
            if done.gathered > had || left {
                cut.push(k);
                if key.validated {
                    done.unsure.push(format!("{}.{}", t.name, key.name));
                }
            }
        }
        if done.gathered > before {
            cat.put_table(t);
        }
    }
    // While a key was cut off, a partition whose rows it refers to could be detached, and once somebody had dropped what was cut off,
    // the rows could be deleted. So it isn't known to be valid, nor its copies in partitions: VALIDATE CONSTRAINT asks.
    let from = come_from(cat);
    while let Some(k) = cut.pop() {
        let of = |c: &Constraint| c.oid == k || c.parent == k;
        for o in cat.tables.ix().con_owner.get(&k).into_iter().flat_map(|o| o.keys()).chain(from.get(&k).into_iter().flatten().copied()).collect::<BTreeSet<u32>>() {
            let Some(t) = cat.tables.get(&o).cloned() else { continue };
            cut.extend(t.constraints.iter().filter(|c| c.parent == k).map(|c| c.oid));
            if t.constraints.iter().any(|c| of(c) && c.validated) {
                let mut t = (*t).clone();
                t.constraints.iter_mut().filter(|c| of(c)).for_each(|c| c.validated = false);
                cat.put_table(t);
            }
        }
    }
    done.parted = part(cat);
    done
}

/// Whether `t` has one that was cut off from `key`, for a table that isn't a partition of the one it refers to any more: it was
/// detached meanwhile, and nobody asked for the rows that refer to its. That one needn't be valid: cut off from a key that was NOT VALID
/// then, it stays so when the key is validated. (One that is listed before the key was there before it, somebody's
/// own: a key's come after it.)
fn left_over(cat: &Catalog, t: &Table, key: &Constraint) -> bool {
    let ConstraintKind::ForeignKey { ref_table, ref_columns, .. } = &key.kind else { return false };
    let Some(to) = cat.tables.get(ref_table).filter(|t| t.partkey.is_some()) else { return false };
    let under = cat.inheritors(to.oid);
    key.validated
        && t.constraints.iter().skip_while(|c| c.oid != key.oid).any(|c| {
            let ConstraintKind::ForeignKey { ref_table: other, ref_columns: theirs, .. } = &c.kind else { return false };
            let mut kind = key.kind.clone();
            if let ConstraintKind::ForeignKey { ref_table, ref_columns, .. } = &mut kind {
                (*ref_table, *ref_columns) = (*other, theirs.clone());
            }
            let names = |t: &Table, of: &[usize]| of.iter().map(|c| t.columns[*c].name.clone()).collect::<Vec<_>>();
            c.parent == 0
                && c.oid != key.oid
                && c.kind == kind
                && c.enforced == key.enforced
                && c.period == key.period
                && named_after(&c.name, &key.name)
                && !under.contains(other)
                && cat.tables.get(other).is_some_and(|o| names(o, theirs) == names(to, ref_columns))
        })
}

/// What comes from each key: the tables with one, its own (for the partitions of the table it refers to) and its partitions (the copies).
fn come_from(cat: &Catalog) -> HashMap<u32, BTreeSet<u32>> {
    let mut from: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    for t in with_keys(cat).iter().filter_map(|o| cat.tables.get(o)) {
        for c in t.constraints.iter().filter(|c| is_fk(c) && c.parent != 0) {
            from.entry(c.parent).or_default().insert(t.oid);
        }
    }
    from
}

/// Give key `k` of `t` one for each partition of the table it refers to, if it refers to a partitioned one: it always has them, but
/// for a partition that is being detached. The one it had, if that is there: a key by itself with just the definition and the name
/// that it was given: `base`_1, .._2, or after `k` itself, for a partition made later. `cut`: `k` was such a key itself, and got others
/// since, which go.
fn gather(cat: &mut Catalog, t: &mut Table, k: u32, base: &str, cut: bool, count: &mut usize) {
    let Some(key) = t.constraints.iter().find(|c| c.oid == k).cloned() else { return };
    let ConstraintKind::ForeignKey { ref_table, ref_columns, .. } = &key.kind else { return };
    let Some(to) = (if *ref_table == t.oid { Some(Arc::new(t.clone())) } else { cat.tables.get(ref_table).cloned() }) else { return };
    if to.partkey.is_none() {
        return;
    }
    for p in cat.children(to.oid).to_vec() {
        let Some(part) = cat.tables.get(&p).filter(|p| p.partbound.is_some() && !p.detach_pending).cloned() else { continue };
        let Some(columns) = ref_columns.iter().map(|c| part.column_index(&to.columns[*c].name)).collect::<Option<Vec<usize>>>() else { continue };
        let mut kind = key.kind.clone();
        if let ConstraintKind::ForeignKey { ref_table, ref_columns, .. } = &mut kind {
            (*ref_table, *ref_columns) = (p, columns);
        }
        let has = t.constraints.iter().find(|c| c.parent == k && c.kind == kind).map(|c| c.oid);
        let had = (t.constraints.iter())
            .find(|c| c.parent == 0 && c.oid != k && c.kind == kind && c.enforced == key.enforced && c.period == key.period && (named_after(&c.name, base) || named_after(&c.name, &key.name)))
            .map(|c| c.oid);
        let (next, was_cut) = match (has, had) {
            (Some(o), Some(_)) if !cut => (o, false),
            (Some(o), None) => (o, false),
            (has, Some(had)) => {
                if let Some(o) = has {
                    let there: Vec<u32> = t.constraints.iter().map(|c| c.oid).collect();
                    super::partition::drop_constraint_family(t, o);
                    there.into_iter().filter(|o| !t.constraints.iter().any(|c| c.oid == *o)).for_each(|o| cat.drop_comments(o));
                }
                for c in t.constraints.iter_mut().filter(|c| c.oid == had) {
                    (c.parent, c.inhcount, c.islocal, c.from_parent, c.validated) = (k, 1, false, true, key.validated);
                    // (Its check triggers go, the key's own are enough.)
                    c.ri_check = 0;
                    c.ri_enabled.retain(|e| (had + 1..=had + 2).contains(&e.0));
                }
                *count += 1;
                (had, true)
            }
            (None, None) => {
                let taken = |n: &String| t.constraints.iter().chain(cat.tables.values().filter(|o| o.schema == t.schema).flat_map(|o| &o.constraints)).any(|c| c.name == *n);
                let Some(name) = (1..).map(|i| super::partition::derived_name(base, i)).find(|n| !taken(n)) else { continue };
                let oid = cat.alloc_oids(3);
                let new = Constraint { oid, name, kind, parent: k, inhcount: 1, islocal: false, from_parent: true, ri_check: 0, ri_enabled: Vec::new(), ..key.clone() };
                t.constraints.push(new);
                *count += 1;
                (oid, false)
            }
        };
        gather(cat, t, next, base, was_cut, count);
    }
}

/// Whether `name` is one that a key called `base` gives those it has for partitions.
fn named_after(name: &str, base: &str) -> bool {
    let i = name.rsplit_once('_').and_then(|(_, i)| i.parse::<usize>().ok());
    i.is_some_and(|i| i > 0 && super::partition::derived_name(base, i) == name)
}

/// A foreign key some of whose triggers' oids aren't its own.
struct Wrong {
    table: u32,
    con: u32,
    /// The two that follow the constraint's.
    first: bool,
    /// Its check triggers', if they aren't these.
    checks: bool,
}

/// Where a key's own oids for triggers start (the first is the next): the two of every key, and those of its check triggers that lie
/// elsewhere (`trigger::ri_triggers`). Whether it has the triggers or not: one that isn't enforced can be again, and a partition's
/// copy whose check triggers lie elsewhere has its first two free, for the action triggers it gets as it is detached.
fn bases(t: &Table, c: &Constraint) -> (u32, Option<u32>) {
    let derived = Catalog::fk_is_derived(t, c);
    let checks = match c.ri_check {
        _ if derived => None,
        // (A copy's are the first two.)
        0 if c.parent != 0 => None,
        0 => Some(c.oid + 2),
        b => Some(b),
    };
    (c.oid, checks)
}

fn is_fk(c: &Constraint) -> bool {
    matches!(c.kind, ConstraintKind::ForeignKey { .. })
}

/// The tables with foreign keys.
fn with_keys(cat: &Catalog) -> BTreeSet<u32> {
    cat.tables.ix().fk_refs.values().flat_map(|c| c.keys()).collect()
}

/// The keys with an oid that isn't theirs: one that isn't given out yet, or that something else has which it was given out with.
/// Oids are given out in blocks, an object's and its triggers' in one, so of all that say an oid is theirs it is the one's that
/// starts the least before it.
fn wrong(cat: &Catalog) -> Vec<Wrong> {
    let ix = cat.tables.ix();
    let tables = with_keys(cat);
    // (table, constraint, whether it is one of the first two, the oid, how far behind its start)
    let mut claims: Vec<(u32, u32, bool, u32, u32)> = Vec::new();
    for t in tables.iter().filter_map(|o| cat.tables.get(o)) {
        for c in t.constraints.iter().filter(|c| is_fk(c)) {
            let (first, checks) = bases(t, c);
            for k in 1..=2 {
                claims.push((t.oid, c.oid, true, first + k, k));
                // (After the first two they start with these.)
                claims.extend(checks.map(|b| (t.oid, c.oid, false, b + k, if b == c.oid + 2 { k + 2 } else { k })));
            }
        }
    }
    let mut nearest: HashMap<u32, (u32, usize)> = HashMap::new();
    for (i, c) in claims.iter().enumerate() {
        let e = nearest.entry(c.3).or_insert((c.4, i));
        if c.4 < e.0 {
            *e = (c.4, i);
        }
    }
    // A deferrable unique constraint's own trigger is the next after it (`trigger::recheck_triggers`).
    let recheck = |oid: u32| {
        ix.con_owner.get(&(oid - 1)).is_some_and(|o| {
            o.keys().filter_map(|t| cat.tables.get(&t)).any(|t| t.constraints.iter().any(|c| c.oid == oid - 1 && c.deferrable && c.kind.index().is_some()))
        })
    };
    let mut out: Vec<Wrong> = Vec::new();
    for (i, &(table, con, first, oid, _)) in claims.iter().enumerate() {
        if oid < cat.next_oid && nearest[&oid].1 == i && !cat.triggers.contains_key(&oid) && !recheck(oid) {
            continue;
        }
        let w = match out.last_mut().filter(|w| (w.table, w.con) == (table, con)) {
            Some(w) => w,
            None => {
                out.push(Wrong { table, con, first: false, checks: false });
                out.last_mut().expect("pushed")
            }
        };
        if first {
            w.first = true;
        } else {
            w.checks = true;
        }
    }
    out
}

/// Give each of `wrong` oids of its own, its triggers disabled where they were. What the old ones belong to keeps them, and what was
/// said of them (a comment on a trigger): nothing tells whom it was said of. For others than the two that follow the constraint's the
/// key is made anew, as by ALTER TYPE: its constraint gets another oid, which what comes from it and its comment follow.
fn part(cat: &mut Catalog) -> usize {
    let all = wrong(cat);
    if all.is_empty() {
        return 0;
    }
    let count = all.len();
    let from = come_from(cat);
    for w in all {
        let Some(mut t) = cat.tables.get(&w.table).map(|t| (**t).clone()) else { continue };
        let Some(i) = t.constraints.iter().position(|c| c.oid == w.con) else { continue };
        let (_, checks) = bases(&t, &t.constraints[i]);
        // (Those that follow the first two go with them.)
        let along = w.first && t.constraints[i].ri_check == 0 && checks.is_some();
        let con = if w.first { cat.alloc_oids(if along { 5 } else { 3 }) } else { w.con };
        let base = match checks {
            Some(_) if along => Some(con + 2),
            Some(_) if w.checks => Some(cat.alloc_oids(2) - 1),
            b => b,
        };
        let c = &mut t.constraints[i];
        for e in &mut c.ri_enabled {
            if (w.con + 1..=w.con + 2).contains(&e.0) && w.first {
                e.0 = con + (e.0 - w.con);
            } else if let (Some(was), Some(base)) = (checks, base)
                && (was + 1..=was + 2).contains(&e.0)
            {
                e.0 = base + (e.0 - was);
            }
        }
        c.oid = con;
        if w.checks && !along {
            c.ri_check = base.unwrap_or(0);
        }
        cat.put_table(t);
        if !w.first {
            continue;
        }
        for o in from.get(&w.con).into_iter().flatten() {
            if let Some(mut x) = cat.tables.get(o).map(|x| (**x).clone()) {
                x.constraints.iter_mut().filter(|c| c.parent == w.con).for_each(|c| c.parent = con);
                cat.put_table(x);
            }
        }
        cat.move_comments(w.con, con);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;
    use crate::txn::Isolation;
    use crate::types::Value;

    fn open(dir: &std::path::Path) -> Arc<Engine> {
        Engine::open(EngineOptions { data_dir: dir.into(), max_prepared_transactions: 5, ..Default::default() }).unwrap()
    }

    fn connect(e: &Arc<Engine>, pid: i32) -> Session {
        e.connect(pid, "postgres", "postgres", "t").unwrap()
    }

    /// The last statement's first column, comma-separated.
    fn get(s: &mut Session, sql: &str) -> String {
        let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {} {}", e.code, e.message));
        let show = |v: &Value| match v {
            Value::Text(t) => t.to_string(),
            Value::Null => "-".into(),
            v => v.as_i64().map_or_else(|| format!("{v:?}"), |i| i.to_string()),
        };
        r.last().map_or_else(String::new, |r| r.rows.iter().map(|r| show(&r[0])).collect::<Vec<_>>().join(","))
    }

    fn code_of(s: &mut Session, sql: &str) -> &'static str {
        s.query(sql).err().map_or("", |e| e.code)
    }

    const TWICE: &str = "SELECT count(*) - count(DISTINCT oid) FROM pg_trigger";
    /// What isn't to change: somebody's own triggers, the action triggers, a partition's, and a key's that has all four for itself.
    const OTHERS: &str = "SELECT string_agg(t.oid || ':' || tgrelid::regclass, ' ' ORDER BY t.oid) FROM pg_trigger t
        LEFT JOIN pg_constraint c ON c.oid = tgconstraint WHERE conrelid IS NULL OR tgrelid IN ('r'::regclass, 'p3'::regclass) OR conname = 'whole'";

    /// What an older build left: `f` changes `tables`, and nobody has looked at them.
    fn rework(s: &Session, tables: &[&str], f: impl Fn(&mut Catalog, &mut Table)) {
        let db = s.state.db.clone();
        let from = db.catalog();
        let mut c: Catalog = (*from).clone();
        for name in tables {
            let mut t = (**c.tables.values().find(|t| t.name == *name).unwrap()).clone();
            f(&mut c, &mut t);
            c.put_table(t);
        }
        let mut txn = db.begin(Isolation::ReadCommitted, false, Default::default());
        txn.set_catalog_from(c, &from).unwrap();
        txn.commit().unwrap();
        db.store.commit(vec![(CHECKED.to_vec(), None)], |_| Ok(())).unwrap();
    }

    /// `rework` of each foreign key.
    fn edit(s: &Session, tables: &[&str], f: impl Fn(&mut Catalog, &mut Constraint)) {
        rework(s, tables, |c, t| t.constraints.iter_mut().filter(|k| is_fk(k)).for_each(|k| f(c, k)));
    }

    /// Tables `p1`, `p2` and `q1` were partitions, and their keys are as DETACH left them before: `p1`'s and `p2`'s check
    /// triggers have the oids of the next key's triggers, `q1`'s those of `tg` and `tg2`.
    fn as_before(s: &mut Session) {
        s.query(
            "CREATE TABLE r (a int PRIMARY KEY); INSERT INTO r SELECT generate_series(1, 9);
             CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN new; END $$;
             CREATE TABLE p (a int, d int) PARTITION BY RANGE (a); CREATE TABLE q (a int, d int) PARTITION BY RANGE (a);
             CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10); CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (10) TO (20);
             CREATE TABLE p3 PARTITION OF p FOR VALUES FROM (20) TO (30); CREATE TABLE q1 PARTITION OF q FOR VALUES FROM (0) TO (10);
             CREATE TABLE z (d int CONSTRAINT whole REFERENCES r); CREATE TABLE o (a int);
             INSERT INTO p VALUES (1, 1), (11, 2), (21, 3); INSERT INTO q VALUES (1, 5);
             ALTER TABLE p ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES r; ALTER TABLE q ADD CONSTRAINT kq FOREIGN KEY (d) REFERENCES r",
        )
        .unwrap();
        s.query("CREATE TRIGGER tg BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf(); CREATE TRIGGER tg2 BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf()").unwrap();
        s.query("ALTER TABLE p DETACH PARTITION p1; ALTER TABLE p DETACH PARTITION p2; ALTER TABLE q DETACH PARTITION q1").unwrap();
        assert_eq!(get(s, TWICE), "0");
        edit(s, &["p1", "p2", "q1"], |_, c| c.ri_check = 0);
        assert_eq!(get(s, TWICE), "4");
    }

    /// The database is opened again, and somebody logs in.
    fn again(e: Arc<Engine>, s: Session, dir: &std::path::Path) -> (Arc<Engine>, Session) {
        drop(s);
        e.shutdown();
        drop(e);
        let e = open(dir);
        let s = connect(&e, 1);
        (e, s)
    }

    #[test]
    fn keys_a_detach_left_with_anothers_trigger_oids_get_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        as_before(&mut s);
        // (`p2` is a partition again, and was so before: its check triggers stayed where they were. `p1`'s are disabled.)
        s.query("ALTER TABLE p ATTACH PARTITION p2 FOR VALUES FROM (10) TO (20); COMMENT ON TRIGGER tg ON o IS 'mine'").unwrap();
        edit(&s, &["p1"], |_, k| k.ri_enabled = vec![(k.oid + 3, 'D'), (k.oid + 4, 'D')]);
        assert_ne!(get(&mut s, TWICE), "0");
        let others = get(&mut s, OTHERS);

        let (e, mut s) = again(e, s, dir.path());
        assert_eq!(get(&mut s, TWICE), "0");
        assert_eq!(get(&mut s, OTHERS), others);
        assert_eq!(get(&mut s, "SELECT string_agg(tgrelid::regclass || ':' || tgtype, ' ' ORDER BY tgrelid::regclass::text, tgtype) FROM pg_trigger WHERE tgenabled = 'D'"), "p1:5 p1:17");
        assert_eq!(get(&mut s, "SELECT tgrelid::regclass::text FROM pg_trigger WHERE obj_description(oid, 'pg_trigger') = 'mine'"), "o");
        let version = s.state.db.catalog().version;
        let (e, mut s) = again(e, s, dir.path());
        assert_eq!(s.state.db.catalog().version, version, "done once");

        s.query("INSERT INTO p1 VALUES (3, 99); DELETE FROM p1 WHERE d = 99; ALTER TABLE p1 ENABLE TRIGGER ALL").unwrap();
        for sql in ["INSERT INTO p1 VALUES (3, 99)", "INSERT INTO p2 VALUES (13, 99)", "INSERT INTO q1 VALUES (3, 99)", "DELETE FROM r WHERE a = 1", "DELETE FROM r WHERE a = 2", "DELETE FROM r WHERE a = 5"] {
            assert_eq!(code_of(&mut s, sql), "23503", "{sql}");
        }
        // What went for another's trigger too.
        s.query("ALTER TABLE o DISABLE TRIGGER tg").unwrap();
        assert_eq!(code_of(&mut s, "INSERT INTO q1 VALUES (3, 99)"), "23503");
        s.query("DROP TRIGGER tg ON o").unwrap();
        assert_eq!(code_of(&mut s, "INSERT INTO q1 VALUES (3, 99)"), "23503");
        s.query("DROP TABLE q1; INSERT INTO o VALUES (1); DROP TRIGGER tg2 ON o; DROP FUNCTION tf(); ALTER TABLE p DETACH PARTITION p2").unwrap();
        s.query("ALTER TABLE p2 DROP CONSTRAINT k; INSERT INTO p2 VALUES (13, 99)").unwrap();
        for sql in ["INSERT INTO p1 VALUES (3, 99)", "INSERT INTO p VALUES (23, 99)", "INSERT INTO q VALUES (3, 99)", "DELETE FROM r WHERE a = 3"] {
            assert_ne!(code_of(&mut s, sql), "", "{sql}");
        }
        s.query("DROP TABLE p1, p2, p, q, z; DROP TABLE r").unwrap();
        assert_eq!(get(&mut s, "SELECT count(*) FROM pg_trigger"), "0");
        drop(s);
        e.shutdown();
    }

    /// A prepared transaction can have changed the same table: its commit would fail for good.
    #[test]
    fn it_waits_for_what_is_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        as_before(&mut s);
        s.query("BEGIN; ALTER TABLE p1 ADD x int; PREPARE TRANSACTION 'p'").unwrap();
        let (e, mut s) = again(e, s, dir.path());
        assert_eq!(get(&mut s, TWICE), "4");
        s.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(get(&mut connect(&e, 2), TWICE), "0");
        assert_eq!(get(&mut s, "SELECT count(x) FROM p1"), "0");
        assert_eq!(get(&mut s, TWICE), "0");
        drop(s);
        e.shutdown();
    }

    const KEYS: &str = "SELECT string_agg(conrelid::regclass || '.' || conname, ' ' ORDER BY conrelid::regclass::text, conname) FROM pg_constraint WHERE contype = 'f'";
    const TRIGGERS: &str = "CREATE TRIGGER tg1 BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf(); CREATE TRIGGER tg2 BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf();
        CREATE TRIGGER tg3 BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf(); CREATE TRIGGER tg4 BEFORE INSERT ON o FOR EACH ROW EXECUTE FUNCTION tf()";

    /// The keys of `p1`, each with the one it comes from.
    const OWN: &str = "SELECT string_agg(c.conname || coalesce('<' || p.conname, ''), ' ' ORDER BY c.conname, p.conname NULLS FIRST) FROM pg_constraint c LEFT JOIN pg_constraint p ON p.oid = c.conparentid WHERE c.contype = 'f'";
    /// The foreign keys that aren't valid.
    const UNSURE: &str = "SELECT string_agg(conname, ' ' ORDER BY conname, conrelid) FROM pg_constraint WHERE contype = 'f' AND NOT convalidated";
    const PARTED: &str = "CREATE TABLE rp (a int PRIMARY KEY) PARTITION BY RANGE (a); CREATE TABLE rp1 PARTITION OF rp FOR VALUES FROM (0) TO (20); CREATE TABLE rp2 PARTITION OF rp FOR VALUES FROM (20) TO (50) PARTITION BY RANGE (a);
        CREATE TABLE rp2a PARTITION OF rp2 FOR VALUES FROM (20) TO (30); CREATE TABLE rp2b PARTITION OF rp2 FOR VALUES FROM (30) TO (50); INSERT INTO rp SELECT generate_series(1, 40);
        CREATE TABLE p1 (a int, d int, CONSTRAINT own FOREIGN KEY (d) REFERENCES rp)";

    /// A partition's own key to a partitioned table: an older DETACH made what it has for that table's partitions keys of their own,
    /// whose check triggers have the oids of the key's (rv-a375-repair: the key went with the last of them). They are its again.
    #[test]
    fn a_key_gets_back_what_a_detach_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query(PARTED).unwrap();
        rework(&s, &["p1"], |c, t| {
            let of = t.constraints.iter().find(|c| c.name == "own_2").unwrap().oid;
            // (It made those for the partitions of a partition again, too.)
            let again: Vec<Constraint> = (t.constraints.iter().filter(|c| ["own_3", "own_4"].contains(&&*c.name)).enumerate())
                .map(|(i, k)| Constraint { oid: c.alloc_oids(3), name: format!("own_2_{}", i + 1), parent: of, ..k.clone() })
                .collect();
            for k in t.constraints.iter_mut().filter(|c| is_fk(c) && c.parent != 0) {
                (k.parent, k.inhcount, k.islocal) = (0, 0, true);
            }
            t.constraints.extend(again);
        });
        assert_eq!(get(&mut s, OWN), "own own_1 own_2 own_2_1<own_2 own_2_2<own_2 own_3 own_4");
        assert_eq!(code_of(&mut s, "INSERT INTO p1 VALUES (1, 35)"), "23503");
        let (e, mut s) = again(e, s, dir.path());
        assert_eq!(get(&mut s, TWICE), "0");
        assert_eq!(get(&mut s, OWN), "own own_1<own own_2<own own_3<own_2 own_4<own_2");
        assert_eq!(get(&mut s, UNSURE), "own own_1 own_2 own_3 own_4");
        s.query("ALTER TABLE p1 VALIDATE CONSTRAINT own; INSERT INTO p1 VALUES (1, 35)").unwrap();
        assert_eq!(get(&mut s, UNSURE), "-");
        for sql in ["INSERT INTO p1 VALUES (1, 99)", "DELETE FROM rp WHERE a = 35"] {
            assert_eq!(code_of(&mut s, sql), "23503", "{sql}");
        }
        assert_eq!(code_of(&mut s, "ALTER TABLE p1 DROP CONSTRAINT own_1"), "42P16");
        s.query("DELETE FROM rp WHERE a = 5; ALTER TABLE p1 DROP CONSTRAINT own; DELETE FROM rp WHERE a = 35").unwrap();
        assert_eq!((get(&mut s, KEYS), get(&mut s, "SELECT count(*) FROM pg_trigger")), ("-".into(), "0".into()));
        drop(s);
        e.shutdown();
    }

    /// A partition whose rows the key refers to was detached while the key was cut off, which nobody refused: the key isn't valid any more,
    /// nor its copy in a partition, also where nothing is left to take back (rv-a375-repair).
    #[test]
    fn a_key_that_was_cut_off_is_not_valid_until_it_is_asked() {
        // (`asked`: what was cut off from a NOT VALID key stays that, though the key itself was validated since.)
        for (all, asked) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query(
                "CREATE TABLE rp (a int PRIMARY KEY) PARTITION BY RANGE (a); CREATE TABLE rp1 PARTITION OF rp FOR VALUES FROM (0) TO (20); CREATE TABLE rp2 PARTITION OF rp FOR VALUES FROM (20) TO (50); INSERT INTO rp SELECT generate_series(1, 40);
                 CREATE TABLE p1 (a int, d int, CONSTRAINT own FOREIGN KEY (d) REFERENCES rp) PARTITION BY RANGE (a); CREATE TABLE p1a PARTITION OF p1 FOR VALUES FROM (0) TO (9); INSERT INTO p1 VALUES (1, 5), (2, 35)",
            )
            .unwrap();
            rework(&s, &["p1"], |_, t| {
                for k in t.constraints.iter_mut().filter(|c| is_fk(c) && c.parent != 0) {
                    (k.parent, k.inhcount, k.islocal, k.validated) = (0, 0, true, !asked);
                }
            });
            s.query("ALTER TABLE rp DETACH PARTITION rp2").unwrap();
            if all {
                s.query("ALTER TABLE rp DETACH PARTITION rp1").unwrap();
            }
            let (e, mut s) = again(e, s, dir.path());
            assert_eq!(get(&mut s, OWN), if all { "own own<own own_1 own_2" } else { "own own<own own_1<own own_2" }, "all: {all}");
            assert_eq!(get(&mut s, UNSURE), if asked { "own own own_1 own_2" } else if all { "own own" } else { "own own own_1" }, "all: {all}, asked: {asked}");
            // (The copy says so by itself.)
            s.query("BEGIN; ALTER TABLE p1 DETACH PARTITION p1a").unwrap();
            assert_eq!(code_of(&mut s, "ALTER TABLE p1a VALIDATE CONSTRAINT own"), "23503", "all: {all}");
            s.query("ROLLBACK").unwrap();
            assert_eq!(code_of(&mut s, "ALTER TABLE p1 VALIDATE CONSTRAINT own"), "23503", "all: {all}");
            s.query(&format!("DELETE FROM p1 WHERE d {}; ALTER TABLE p1 VALIDATE CONSTRAINT own", if all { "> 0" } else { "= 35" })).unwrap();
            assert_eq!(get(&mut s, UNSURE), if asked { "own_1 own_2" } else { "-" }, "all: {all}, asked: {asked}");
            // Once is enough: what was asked since stays valid.
            let (e, mut s) = again(e, s, dir.path());
            assert_eq!(get(&mut s, UNSURE), if asked { "own_1 own_2" } else { "-" }, "all: {all}, asked: {asked}");
            drop(s);
            e.shutdown();
        }
    }

    /// Keys nothing was cut off from stay as they are, whatever they are called.
    #[test]
    fn keys_that_were_never_cut_off_stay_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query(PARTED).unwrap();
        s.query(
            "CREATE TABLE q (a int, d int); ALTER TABLE q ADD CONSTRAINT k_1 FOREIGN KEY (d) REFERENCES rp1; ALTER TABLE q ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES rp2; ALTER TABLE q ADD CONSTRAINT k_9 FOREIGN KEY (d) REFERENCES rp2a;
             CREATE TABLE w (a int, d int) PARTITION BY RANGE (a); CREATE TABLE w1 PARTITION OF w FOR VALUES FROM (0) TO (9); ALTER TABLE w ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES rp; ALTER TABLE w1 ADD CONSTRAINT own FOREIGN KEY (d) REFERENCES rp DEFERRABLE",
        )
        .unwrap();
        s.query("ALTER TABLE w DETACH PARTITION w1; ALTER TABLE rp2 DETACH PARTITION rp2b").unwrap();
        s.state.db.store.commit(vec![(CHECKED.to_vec(), None)], |_| Ok(())).unwrap();
        let all = "SELECT string_agg(conrelid::regclass || conname || oid || conparentid || convalidated::text || pg_get_constraintdef(oid), ';' ORDER BY oid) FROM pg_constraint WHERE contype = 'f'";
        let was = get(&mut s, all);
        let (e, mut s) = again(e, s, dir.path());
        assert!(checked(&s.state.db).unwrap());
        assert_eq!(get(&mut s, all), was);
        drop(s);
        e.shutdown();
    }

    /// Somebody has dropped what was cut off, so that rows could be inserted again: nothing kept the rows the key refers to.
    #[test]
    fn a_key_whose_cut_off_ones_were_dropped_gets_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query(PARTED).unwrap();
        s.query("ALTER TABLE p1 ADD CONSTRAINT own_1x FOREIGN KEY (d) REFERENCES rp1 NOT VALID; INSERT INTO p1 VALUES (1, 5)").unwrap();
        rework(&s, &["p1"], |_, t| t.constraints.retain(|c| c.parent == 0));
        s.query("ALTER TABLE p1 DISABLE TRIGGER ALL; INSERT INTO p1 VALUES (2, 35); ALTER TABLE p1 ENABLE TRIGGER ALL; DELETE FROM rp WHERE a = 35").unwrap();
        let (e, mut s) = again(e, s, dir.path());
        // (Somebody's own key stays what it was.)
        assert_eq!(get(&mut s, OWN), "own own_1<own own_1x own_2<own own_3<own_2 own_4<own_2");
        assert_eq!(get(&mut s, UNSURE), "own own_1 own_1x own_2 own_3 own_4");
        assert_eq!(code_of(&mut s, "ALTER TABLE p1 VALIDATE CONSTRAINT own"), "23503");
        s.query("DELETE FROM p1 WHERE a = 2; ALTER TABLE p1 VALIDATE CONSTRAINT own; ALTER TABLE p1 DROP CONSTRAINT own_1x; INSERT INTO p1 VALUES (3, 25)").unwrap();
        assert_eq!(get(&mut s, UNSURE), "-");
        for a in [5, 25] {
            assert_eq!(code_of(&mut s, &format!("DELETE FROM rp WHERE a = {a}")), "23503", "{a}");
        }
        assert_eq!(get(&mut s, TWICE), "0");
        drop(s);
        e.shutdown();
    }

    /// A key that an older ALTER TYPE made anew while it wasn't enforced has one oid: its action triggers' are the next object's too
    /// (rv-a375-repair), or nobody's yet, and whoever is made next has them.
    #[test]
    fn a_key_whose_action_triggers_share_oids_gets_another() {
        for (made_before, table) in [(true, "s"), (true, "p"), (false, "s"), (false, "p")] {
            let at = format!("{table}, the others made before: {made_before}");
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query(
                "CREATE TABLE r (a int PRIMARY KEY); INSERT INTO r VALUES (1), (2); CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN new; END $$; CREATE TABLE o (a int);
                 CREATE TABLE p (a int, d int) PARTITION BY RANGE (a); CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (9); CREATE TABLE s (a int, d int)",
            )
            .unwrap();
            s.query(&format!("ALTER TABLE {table} ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES r; COMMENT ON CONSTRAINT k ON {table} IS 'mine'; INSERT INTO {table} VALUES (1, 1)")).unwrap();
            let was = s.state.db.catalog().tables.values().find(|t| t.name == table).unwrap().constraints.iter().find(|c| is_fk(c)).unwrap().oid;
            let anew = std::cell::Cell::new(0);
            edit(&s, if table == "s" { &["s"] } else { &["p", "p1"] }, |c, k| {
                let o = c.alloc_oid();
                if k.oid == was {
                    c.move_comments(was, o);
                    k.ri_enabled = vec![(o + 2, 'D'), (o + 3, 'D')];
                    anew.set(o);
                } else {
                    k.parent = anew.get();
                }
                k.oid = o;
            });
            if made_before {
                s.query(TRIGGERS).unwrap();
                assert_ne!(get(&mut s, TWICE), "0", "{at}");
            }
            let user = "SELECT string_agg(tgname || oid, ' ' ORDER BY oid) FROM pg_trigger WHERE NOT tgisinternal";
            let (mine, states) = (get(&mut s, user), "SELECT string_agg(tgrelid::regclass || ':' || tgtype || tgenabled::text, ' ' ORDER BY tgrelid::regclass::text, tgtype) FROM pg_trigger WHERE tgisinternal");
            let keys = get(&mut s, KEYS);
            let (e, mut s) = again(e, s, dir.path());
            assert_eq!((get(&mut s, TWICE), get(&mut s, KEYS)), ("0".into(), keys.clone()), "{at}");
            assert_eq!(get(&mut s, user), mine, "{at}");
            assert_eq!(get(&mut s, states), if table == "s" { "r:9O r:17D s:5D s:17O" } else { "p:5D p:17O p1:5O p1:17O r:9O r:17D" }, "{at}");
            assert_eq!(get(&mut s, "SELECT count(*) FROM pg_trigger t WHERE tgparentid <> 0 AND NOT EXISTS (SELECT FROM pg_trigger p WHERE p.oid = t.tgparentid)"), "0", "{at}");
            assert_eq!(get(&mut s, "SELECT count(*) FROM pg_constraint c WHERE conparentid <> 0 AND NOT EXISTS (SELECT FROM pg_constraint p WHERE p.oid = c.conparentid)"), "0", "{at}");
            assert_eq!(get(&mut s, "SELECT conname::text FROM pg_constraint WHERE obj_description(oid, 'pg_constraint') = 'mine'"), "k", "{at}");
            if !made_before {
                s.query(TRIGGERS).unwrap();
                assert_eq!(get(&mut s, TWICE), "0", "{at}");
            }
            s.query("DROP FUNCTION tf() CASCADE; DROP TABLE o CASCADE").unwrap();
            assert_eq!(get(&mut s, KEYS), keys, "{at}");
            s.query(&format!("ALTER TABLE {table} ENABLE TRIGGER ALL; ALTER TABLE r ENABLE TRIGGER ALL")).unwrap();
            assert_eq!(code_of(&mut s, &format!("INSERT INTO {table} VALUES (1, 99)")), "23503", "{at}");
            assert_eq!(code_of(&mut s, "DELETE FROM r WHERE a = 1"), "23503", "{at}");
            assert_eq!(code_of(&mut s, "UPDATE r SET a = 3 WHERE a = 1"), "23503", "{at}");
            s.query(&format!("ALTER TABLE {table} DROP CONSTRAINT k")).unwrap();
            assert_eq!((get(&mut s, KEYS), get(&mut s, "SELECT count(*) FROM pg_trigger WHERE tgisinternal")), ("-".into(), "0".into()), "{at}");
            drop(s);
            e.shutdown();
        }
    }

    /// Beside another session nobody can say that all is well: it can have an oid that nobody sees. The next login looks again.
    #[test]
    fn beside_a_session_it_is_looked_at_again() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        as_before(&mut s);
        s.state.db.ri_oids_checked.store(false, Relaxed);
        let mut two = connect(&e, 2);
        assert_eq!(get(&mut two, TWICE), "0");
        assert!(!checked(&two.state.db).unwrap());
        drop(two);
        let (e, s) = again(e, s, dir.path());
        assert!(checked(&s.state.db).unwrap());
        drop(s);
        e.shutdown();
    }
}

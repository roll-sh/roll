//! Foreign keys whose check triggers have the oids of something else.
//!
//! DETACH PARTITION left a partition's key the oids after its action triggers' for its check triggers, which were never
//! theirs: what was made next has them, another key's triggers or somebody's own. DETACH gives such a key two of its own
//! since cand/a375-7b; a database where it happened before is mended here, once, before a session of it.

use crate::catalog::{Catalog, ConstraintKind};
use crate::error::Result;
use crate::txn::Database;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::Relaxed;

/// Present once a database's keys were looked at (no format change: older builds ignore the key).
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

/// The keys (table, constraint) whose check triggers' oids are another's: those that say theirs are the two after their
/// action triggers', where another constraint or trigger is. A key made with its triggers has all four for itself.
pub fn shared(cat: &Catalog) -> Vec<(u32, u32)> {
    let ix = cat.tables.ix();
    let from: BTreeSet<u32> = ix.fk_refs.values().flat_map(|c| c.keys()).collect();
    let mut out = Vec::new();
    for t in from.iter().filter_map(|o| cat.tables.get(o)) {
        for c in t.constraints.iter().filter(|c| c.enforced && matches!(c.kind, ConstraintKind::ForeignKey { .. })) {
            let after = c.oid + 2;
            // (One that ATTACH made a copy since says so outright; any other copy has the two after its own oid.)
            let there = c.ri_check == after || (c.ri_check == 0 && c.parent == 0);
            if !there {
                continue;
            }
            let anothers = |b: u32| ix.ri_checks.get(&b).is_some_and(|o| o.keys().any(|o| b != after || o != t.oid));
            if (c.oid + 1..=c.oid + 3).any(|o| ix.con_owner.contains_key(&o))
                || (after + 1..=after + 2).any(|o| cat.triggers.contains_key(&o))
                || (after - 1..=after + 1).any(anothers)
            {
                out.push((t.oid, c.oid));
            }
        }
    }
    out
}

/// Give each of `shared` two oids of its own for its check triggers, disabled if they were. What else has the old ones keeps
/// them, and what was said of them (a comment): nothing tells whom it was said of.
pub fn part(cat: &mut Catalog) {
    for (table, con) in shared(cat) {
        let Some(mut t) = cat.tables.get(&table).map(|t| (**t).clone()) else { continue };
        let base = cat.alloc_oids(2) - 1;
        for c in t.constraints.iter_mut().filter(|c| c.oid == con) {
            c.ri_check = base;
            for e in c.ri_enabled.iter_mut().filter(|e| e.0 > con + 2) {
                e.0 = base + (e.0 - con - 2);
            }
        }
        cat.put_table(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;
    use crate::txn::Isolation;
    use crate::types::Value;
    use std::sync::Arc;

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
        let db = s.state.db.clone();
        let from = db.catalog();
        let mut c: Catalog = (*from).clone();
        for name in ["p1", "p2", "q1"] {
            let mut t = (**c.tables.values().find(|t| t.name == name).unwrap()).clone();
            t.constraints.iter_mut().filter(|c| matches!(c.kind, ConstraintKind::ForeignKey { .. })).for_each(|c| c.ri_check = 0);
            c.put_table(t);
        }
        let mut txn = db.begin(Isolation::ReadCommitted, false, Default::default());
        txn.set_catalog_from(c, &from).unwrap();
        txn.commit().unwrap();
        db.store.commit(vec![(CHECKED.to_vec(), None)], |_| Ok(())).unwrap();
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
        let mut p1 = (**s.state.db.catalog().tables.values().find(|t| t.name == "p1").unwrap()).clone();
        let k = p1.constraints.iter_mut().find(|c| c.name == "k").unwrap();
        k.ri_enabled = vec![(k.oid + 3, 'D'), (k.oid + 4, 'D')];
        let from = s.state.db.catalog();
        let mut c: Catalog = (*from).clone();
        c.put_table(p1);
        let mut txn = s.state.db.begin(Isolation::ReadCommitted, false, Default::default());
        txn.set_catalog_from(c, &from).unwrap();
        txn.commit().unwrap();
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
}

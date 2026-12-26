# CREATE INDEX CONCURRENTLY in its transactions (DefineIndex's phases):
# - a row a writer commits while the build reads the table, after its snapshot, is in the index
#   once it is valid (validate_index adds its entry);
# - a transaction holding a snapshot older than the build's commit makes the statement wait
#   before the index is made valid (WaitForOlderSnapshots);
# - a VACUUM that comes while the build runs waits for the whole statement (its session lock),
#   not for one of its transactions: held in its last transaction by an older snapshot, the
#   statement keeps it out (a VACUUM is no snapshot WaitForOlderSnapshots waits for: anything
#   that is deadlocks there, in 18.6 too);
# - a LOCK TABLE queued behind the build's session lock holds the catalog snapshot its name's
#   lookup took while it waits (18.6's MyProc->xmin in LockRelationOid's sleep), so the build's
#   WaitForOlderSnapshots waits for it: the LOCK is the deadlock's victim, the index ends valid;
#   one whose transaction read the table before resolves the name from the cache and holds none;
# - a statement canceled while it waits leaves the index INVALID: not ready when it waited for
#   the writers before the build, ready when it waited for the older snapshot;
# - a materialized view's index is built the same way.

setup
{
  CREATE TABLE cic_t (id int, v int);
  INSERT INTO cic_t SELECT g, g FROM generate_series(1, 100) g;
  CREATE FUNCTION cic_wait(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$
    BEGIN PERFORM pg_advisory_xact_lock_shared(4242); RETURN $1; END $$;
  CREATE MATERIALIZED VIEW cic_mv AS SELECT id, v FROM cic_t;
}

teardown
{
  DROP MATERIALIZED VIEW cic_mv;
  DROP TABLE cic_t;
  DROP FUNCTION cic_wait(int);
}

session s1
setup           { RESET statement_timeout; }
step s1cicwait  { CREATE INDEX CONCURRENTLY cic_w ON cic_t (cic_wait(v)); }
step s1cic      { CREATE INDEX CONCURRENTLY cic_p ON cic_t (v); }
step s1timeout  { SET statement_timeout = '500ms'; }
step s1check    { SELECT c.relname, i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'cic_t'::regclass ORDER BY 1; }
step s1findw    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM cic_t WHERE cic_wait(v) = 1000; }
step s1cicmv    { CREATE INDEX CONCURRENTLY cic_mv_v ON cic_mv (v); }
step s1checkmv  { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT c.relname, i.indisvalid, i.indisready, (SELECT id FROM cic_mv WHERE v = 7) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'cic_mv'::regclass; }
step s1findp    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM cic_t WHERE v = 1000; }

session s2
step s2lock     { SELECT pg_advisory_lock(4242); }
step s2insert   { INSERT INTO cic_t VALUES (1000, 1000); }
step s2unlock   { SELECT pg_advisory_unlock(4242); }
step s2begin    { BEGIN; }
step s2ins      { INSERT INTO cic_t VALUES (2000, 2000); }
step s2commit   { COMMIT; }

session s3
step s3rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM cic_t; }
step s3commit   { COMMIT; }

session s4
step s4vacuum   { VACUUM cic_t; }
step s4begin    { BEGIN; }
step s4lock     { LOCK TABLE cic_t IN ACCESS EXCLUSIVE MODE; }
step s4read     { SELECT count(*) FROM cic_t; }
step s4commit   { COMMIT; }

# The build waits on the advisory lock after its snapshot; the row inserted then is added by
# validation.
permutation s2lock s1cicwait s2insert s2unlock s1check s1findw
# A held older snapshot: the statement waits for it before the index is valid.
permutation s3rr s1cic s3commit s1check s1findp
# Canceled while waiting for a writer before the build: INVALID, not ready.
permutation s2begin s2ins s1timeout s1cic s2commit s1check
# Canceled while waiting for the older snapshot: INVALID, ready.
permutation s1timeout s3rr s1cic s3commit s1check
# A VACUUM queued during the build waits for the statement's end, not for its build's commit:
# it is still waiting while an older snapshot holds the statement in its last transaction.
permutation s3rr s2lock s1cicwait s4vacuum s2unlock s3commit s1check
# A materialized view's index, with an older snapshot held: valid once it has gone.
permutation s3rr s1cicmv s3commit s1checkmv
# A LOCK TABLE queued behind the build in a READ COMMITTED transaction with no statement before
# it: the build waits for its catalog snapshot; the LOCK gets the deadlock, as in 18.6.
permutation s2lock s1cicwait s4begin s4lock s2unlock s4commit s1check
# The same LOCK after the transaction read the table: its name is resolved already (18.6's lookup
# hits the backend's cache, no catalog snapshot), so the build doesn't wait for it: no deadlock,
# the LOCK is granted once the build is done.
permutation s2lock s1cicwait s4begin s4read s4lock s2unlock s4commit s1check

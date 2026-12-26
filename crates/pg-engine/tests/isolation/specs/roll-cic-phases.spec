# CREATE INDEX CONCURRENTLY in its transactions (DefineIndex's phases):
# - a row a writer commits while the build reads the table, after its snapshot, is in the index
#   once it is valid (validate_index adds its entry);
# - the entries of rows changed or deleted meanwhile go: an index scan finds none of their old
#   values, whoever wrote them: before the index was maintained, or as it was being validated;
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
step s1cicu     { CREATE UNIQUE INDEX CONCURRENTLY cic_u ON cic_t (cic_wait(v)); }
step s1timeout  { SET statement_timeout = '500ms'; }
step s1check    { SELECT c.relname, i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'cic_t'::regclass ORDER BY 1; }
step s1findw    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM cic_t WHERE cic_wait(v) = 1000; }
step s1cicmv    { CREATE INDEX CONCURRENTLY cic_mv_v ON cic_mv (v); }
step s1checkmv  { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT c.relname, i.indisvalid, i.indisready, (SELECT id FROM cic_mv WHERE v = 7) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'cic_mv'::regclass; }
step s1findp    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM cic_t WHERE v = 1000; }
step s1all       { SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off; SELECT id, v FROM cic_t WHERE cic_wait(v) < 14 ORDER BY cic_wait(v); SELECT id, v FROM cic_t WHERE cic_wait(v) > 98 ORDER BY cic_wait(v); }

session s2
step s2lock     { SELECT pg_advisory_lock(4242); }
step s2insert   { INSERT INTO cic_t VALUES (1000, 1000); }
step s2unlock   { SELECT pg_advisory_unlock(4242); }
step s2begin    { BEGIN; }
step s2ins      { INSERT INTO cic_t VALUES (2000, 2000); }
step s2commit   { COMMIT; }
step s2change   { UPDATE cic_t SET v = v + 5000 WHERE id BETWEEN 5 AND 8; UPDATE cic_t SET id = id WHERE id = 3; DELETE FROM cic_t WHERE id = 9; }
step s2dup      { INSERT INTO cic_t VALUES (3001, 3000); }
step s2nodup    { UPDATE cic_t SET v = 3001 WHERE id = 3000; INSERT INTO cic_t VALUES (3001, 3000); }
step s2row      { UPDATE cic_t SET v = v + 700 WHERE id = 12; }
step s2row2     { UPDATE cic_t SET v = v + 7 WHERE id = 12; }
step s2again    { UPDATE cic_t SET v = v + 1 WHERE id IN (5, 12); UPDATE cic_t SET v = 6 WHERE id = 6; DELETE FROM cic_t WHERE id IN (7, 11); }

session s3
step s3rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM cic_t; }
step s3commit   { COMMIT; }

session s4
step s4row      { UPDATE cic_t SET v = v + 70 WHERE id = 12; }
step s4write    { UPDATE cic_t SET v = v + 6000 WHERE id BETWEEN 10 AND 12; DELETE FROM cic_t WHERE id = 13; INSERT INTO cic_t VALUES (3000, 3000); }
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
# Rows changed and deleted while the build reads the table: their old values are no longer found.
permutation s2lock s1cicwait s2change s2unlock s1check s1all
# The same by a transaction that ends only when the index is maintained already.
permutation s2lock s1cicwait s4begin s4write s2unlock s4commit s1check s1all
# And by one that maintains the index, while the validation has read the rows but not committed.
permutation s2lock s1cicwait s2change s4begin s4write s2unlock s2lock s4commit s2again s2unlock s1check s1all
# An UPDATE that began before the index was maintained waits for a row of one that then maintains
# it, and goes on after it: what that one put in the index goes too.
permutation s2lock s1cicwait(s4row) s2begin s2row s4row s2unlock s2row2 s2commit s1check s1all
# A unique build: a value a writer adds twice, the second time while the validation has read the
# rows, fails it; one that another row has given up meanwhile doesn't.
permutation s2lock s1cicu s4begin s4write s2unlock s2lock s4commit s2dup s2unlock s1check
permutation s2lock s1cicu s4begin s4write s2unlock s2lock s4commit s2nodup s2unlock s1check

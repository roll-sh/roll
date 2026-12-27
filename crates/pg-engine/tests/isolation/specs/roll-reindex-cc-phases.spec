# REINDEX CONCURRENTLY in its transactions (ReindexRelationConcurrently's phases):
# - a row a writer commits while a copy's build reads the table, after its snapshot, is in the
#   index once the copy has taken its place (validate_index adds its entry);
# - the entries of rows changed or deleted meanwhile go: an index scan finds none of their old
#   values, whoever wrote them: before the index was maintained, or as it was being validated;
# - a transaction holding a snapshot older than the build's commit makes the statement wait
#   before the swap (WaitForOlderSnapshots);
# - a transaction that used the table before the swap makes the statement wait before the old
#   index is dropped: meanwhile the new index has the old one's name and is valid, the old one is
#   `<name>_ccold`, INVALID and still maintained;
# - a statement canceled while it waits leaves its copies INVALID: not ready when it waited for
#   the writers before the builds, ready when it waited for the older snapshot;
# - a build that fails leaves every copy of the table's indexes INVALID, the ones built before
#   it ready;
# - a VACUUM that comes while a build runs waits for the whole statement (its session lock);
# - the primary key's constraint is the new index's; a materialized view's indexes are rebuilt
#   the same way.

setup
{
  CREATE TABLE rc_t (id int PRIMARY KEY, v int);
  INSERT INTO rc_t SELECT g, g FROM generate_series(1, 100) g;
  CREATE FUNCTION rc_wait(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$
    BEGIN PERFORM pg_advisory_xact_lock_shared(4243); RETURN $1; END $$;
  CREATE TABLE rc_flag (x int);
  CREATE FUNCTION rc_fail(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$
    BEGIN IF EXISTS (SELECT 1 FROM public.rc_flag) THEN RAISE EXCEPTION 'rc_fail'; END IF; RETURN $1; END $$;
  CREATE INDEX rc_w ON rc_t (rc_wait(v));
  CREATE INDEX rc_p ON rc_t (v);
  CREATE INDEX rc_f ON rc_t (rc_fail(v));
  CREATE MATERIALIZED VIEW rc_mv AS SELECT id, v FROM rc_t;
  CREATE INDEX rc_mv_v ON rc_mv (v);
}

teardown
{
  DROP MATERIALIZED VIEW rc_mv;
  DROP TABLE rc_t;
  DROP TABLE rc_flag;
  DROP FUNCTION rc_wait(int);
  DROP FUNCTION rc_fail(int);
}

session s1
setup           { RESET statement_timeout; }
step s1rw       { REINDEX INDEX CONCURRENTLY rc_w; }
step s1rp       { REINDEX INDEX CONCURRENTLY rc_p; }
step s1rt       { REINDEX TABLE CONCURRENTLY rc_t; }
step s1rmv      { REINDEX TABLE CONCURRENTLY rc_mv; }
step s1timeout  { SET statement_timeout = '500ms'; }
step s1check    { SELECT c.relname, i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'rc_t'::regclass ORDER BY 1; }
step s1checkmv  { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT c.relname, i.indisvalid, i.indisready, (SELECT id FROM rc_mv WHERE v = 7) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'rc_mv'::regclass; }
step s1findw    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM rc_t WHERE rc_wait(v) = 1000; }
step s1findp    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT id FROM rc_t WHERE v = 1000; }
step s1all       { SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off; SELECT id, v FROM rc_t WHERE rc_wait(v) < 14 ORDER BY rc_wait(v); SELECT id, v FROM rc_t WHERE rc_wait(v) > 98 ORDER BY rc_wait(v); }

session s2
step s2lock     { SELECT pg_advisory_lock(4243); }
step s2insert   { INSERT INTO rc_t VALUES (1000, 1000); }
step s2unlock   { SELECT pg_advisory_unlock(4243); }
step s2begin    { BEGIN; }
step s2ins      { INSERT INTO rc_t VALUES (2000, 2000); }
step s2commit   { COMMIT; }
step s2flag     { INSERT INTO rc_flag VALUES (1); }
step s2dup      { INSERT INTO rc_t VALUES (5, 5); }
step s2change   { UPDATE rc_t SET v = v + 5000 WHERE id BETWEEN 5 AND 8; UPDATE rc_t SET id = id WHERE id = 3; DELETE FROM rc_t WHERE id = 9; }
step s2row      { UPDATE rc_t SET v = v + 700 WHERE id = 12; }
step s2row2     { UPDATE rc_t SET v = v + 7 WHERE id = 12; }
step s2again    { UPDATE rc_t SET v = v + 1 WHERE id IN (5, 12); UPDATE rc_t SET v = 6 WHERE id = 6; DELETE FROM rc_t WHERE id IN (7, 11); }

session s3
step s3rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM rc_t; }
step s3begin    { BEGIN; SELECT count(*) FROM rc_t WHERE id = 5; }
step s3commit   { COMMIT; }

session s4
step s4begin    { BEGIN; }
step s4row      { UPDATE rc_t SET v = v + 70 WHERE id = 12; }
step s4write    { UPDATE rc_t SET v = v + 6000 WHERE id BETWEEN 10 AND 12; DELETE FROM rc_t WHERE id = 13; INSERT INTO rc_t VALUES (3000, 3000); }
step s4vacuum   { VACUUM rc_t; }
step s4commit   { COMMIT; }
step s4check    { SELECT c.relname, i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'rc_t'::regclass ORDER BY 1; }

# The build waits on the advisory lock after its snapshot; the row inserted then is added by
# validation.
permutation s2lock s1rw s2insert s2unlock s1check s1findw
# A held older snapshot: the statement waits for it before the swap.
permutation s3rr s1rp s3commit s1check s1findp
# A transaction that used the table: the statement waits for it before dropping the old index,
# the new one already in its place.
permutation s3begin s1rp s4check s3commit s1check
# Canceled while waiting for a writer before the build: the copy INVALID, not ready.
permutation s2begin s2ins s1timeout s1rp s2commit s1check
# Canceled while waiting for the older snapshot: the copy INVALID, ready.
permutation s1timeout s3rr s1rp s3commit s1check
# The last index's build fails: every copy INVALID, the ones built before it ready.
permutation s2flag s1rt s1check
# The whole table, the primary key among them: its constraint is the new index's.
permutation s1rt s1check s2dup
# A VACUUM queued during a build waits for the statement's end, not for the build's commit.
permutation s3rr s2lock s1rw s4vacuum s2unlock s3commit s1check
# A materialized view's index, with an older snapshot held.
permutation s3rr s1rmv s3commit s1checkmv
# Rows changed and deleted while the build reads the table: their old values are no longer found.
permutation s2lock s1rw s2change s2unlock s1check s1all
# The same by a transaction that ends only when the index is maintained already.
permutation s2lock s1rw s4begin s4write s2unlock s4commit s1check s1all
# And by one that maintains the index, while the validation has read the rows but not committed.
permutation s2lock s1rw s2change s4begin s4write s2unlock s2lock s4commit s2again s2unlock s1check s1all
# An UPDATE that began before the index was maintained waits for a row of one that then maintains
# it, and goes on after it: what that one put in the index goes too.
permutation s2lock s1rw(s4row) s2begin s2row s4row s2unlock s2row2 s2commit s1check s1all

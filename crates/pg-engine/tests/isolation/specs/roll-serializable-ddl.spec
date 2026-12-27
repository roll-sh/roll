# SIRead locks beside DDL and page splits. s1 reads part of a table and writes sd_m, and commits; s2,
# whose snapshot is older and which has read sd_m, writes what s1 read: 40001. Emptying or dropping
# the table is such a write (CheckTableForSerializableConflictIn); s1's locks on an index that is
# dropped are on the table from then on (TransferPredicateLocksToHeapRelation), and those on index
# pages that split are on both halves (PredicateLockPageSplit), whoever splits them. DROP INDEX
# CONCURRENTLY moves them as it marks the index dead (index_concurrently_set_dead), while it still
# waits for the last users of the table, and they stay moved when it is canceled there. A GiST
# insertion checks the pages above its leaf too, where a downlink has to grow (gistinserttuples): a
# box outside every key was read there alone. (REINDEX CONCURRENTLY, the same way, isn't here: its
# earlier waits take two more sessions.)

setup
{
  CREATE TABLE sd_t (id int PRIMARY KEY, k int, n int) WITH (autovacuum_enabled = off);
  INSERT INTO sd_t SELECT i, i * 10, 0 FROM generate_series(1, 300) i;
  CREATE INDEX sd_t_k ON sd_t (k);
  CREATE TABLE sd_g (id int, p point) WITH (autovacuum_enabled = off);
  INSERT INTO sd_g SELECT i, point(i, i) FROM generate_series(1, 400) i;
  CREATE INDEX sd_g_p ON sd_g USING gist (p);
  CREATE TABLE sd_m (x int);
  INSERT INTO sd_m VALUES (1);
  ANALYZE sd_t;
  ANALYZE sd_g;
}

teardown
{
  DROP TABLE IF EXISTS sd_t;
  DROP TABLE sd_g, sd_m;
}

session s1
setup         { SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0; }
step s1b      { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS snapshot; }
step s1range  { SELECT count(*) FROM sd_t WHERE k BETWEEN 1990 AND 2009; }
step s1point  { SELECT n FROM sd_t WHERE id = 5; }
step s1box    { SELECT count(*) FROM sd_g WHERE p <@ box '((3,3),(6.5,6.5))'; }
step s1far    { SELECT count(*) FROM sd_g WHERE p <@ box '((-9,-9),(-8,-8))'; }
step s1w      { UPDATE sd_m SET x = x + 1; }
step s1c      { COMMIT; }

session s2
setup         { SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0; }
step s2b      { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT x FROM sd_m; }
step s2trunc  { TRUNCATE sd_t; }
step s2drop   { DROP TABLE sd_t; }
step s2dropix { DROP INDEX sd_t_k; }
step s2ins    { INSERT INTO sd_t VALUES (1000, 2005, 0); }
step s2box    { INSERT INTO sd_g VALUES (1000, point(4.5, 4.5)); }
step s2far    { INSERT INTO sd_g VALUES (1000, point(-8.5, -8.5)); }
step s2c      { COMMIT; }

session s3
step s3dropix { DROP INDEX sd_t_k; }
step s3split  { INSERT INTO sd_t SELECT 10000 + i, 1985 + i % 30, 0 FROM generate_series(1, 3000) i; }
step s3splitg { INSERT INTO sd_g SELECT 10000 + i, point(i % 40, i % 40) FROM generate_series(1, 2500) i; }
step s3dropcc { DROP INDEX CONCURRENTLY sd_t_k; }

session s4
step s4hold   { BEGIN; LOCK sd_t IN ACCESS SHARE MODE; }
step s4c      { COMMIT; }

session s5
step s5hold   { BEGIN; LOCK sd_t IN ACCESS SHARE MODE; }
step s5dead   {
  DO $$ BEGIN
    FOR i IN 1..3000 LOOP
      EXIT WHEN (SELECT NOT indislive FROM pg_index WHERE indexrelid = 'sd_t_k'::regclass);
      PERFORM pg_sleep(0.01);
    END LOOP;
  END $$;
  SELECT indisvalid, indisready, indislive FROM pg_index WHERE indexrelid = 'sd_t_k'::regclass;
}
step s5cancel { SELECT count(pg_cancel_backend(pid)) FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'DROP INDEX CONCURRENTLY sd_%' AND state = 'active'; }
step s5c      { COMMIT; }

permutation s1b s2b s1range s1w s1c s2trunc s2c
permutation s1b s2b s1point s1w s1c s2trunc s2c
permutation s1b s2b s1w s1c s2trunc s2c
permutation s1b s2b s1range s1w s1c s2drop s2c
permutation s1b s2b s1range s1w s1c s2dropix s2ins s2c
permutation s1b s2b s1range s1w s1c s3dropix s2ins s2c
permutation s1b s2b s1range s1w s1c s3split s2ins s2c
permutation s1b s2b s1box s1w s1c s3splitg s2box s2c
permutation s1b s2b s2box s3splitg s2c s1box s1w s1c
permutation s1b s2b s1range s1w s1c s4hold s3dropcc s5hold s4c s5dead s2ins s2c s5c
permutation s1b s2b s1range s1w s1c s4hold s3dropcc s5hold s4c s5dead s5cancel s5c s2ins s2c
permutation s1b s2b s1far s1w s1c s2far s2c

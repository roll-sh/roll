# A pgvector index scan takes SIRead locks: HNSW has no predicate locks of its own (ampredlocks
# false), so index_beginscan locks the whole index at the scan's first fetch, and each heap tuple
# it fetches is locked. s1 reads the row nearest a point through the index and writes sv_b; s2
# reads sv_b, then either inserts into the index (meeting s1's index lock) or updates a column
# no index covers of the row s1 read (a HOT update, meeting only s1's tuple lock). Either way the
# two rw-dependencies make a cycle and one transaction fails with 40001.

setup
{
  CREATE EXTENSION IF NOT EXISTS vector;
  CREATE TABLE sv_a (id int PRIMARY KEY, note int, v vector(2)) WITH (autovacuum_enabled = off);
  INSERT INTO sv_a SELECT i, 0, ('[' || (i % 20) || ',' || (i / 20) || ']')::vector FROM generate_series(1, 400) i;
  CREATE INDEX sv_a_v ON sv_a USING hnsw (v vector_l2_ops);
  CREATE TABLE sv_b (id int PRIMARY KEY, v int);
  INSERT INTO sv_b VALUES (1, 0);
  ANALYZE sv_a;
  ANALYZE sv_b;
}

teardown
{
  DROP TABLE sv_a, sv_b;
}

session s1
setup           { SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0; }
step s1b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1near     { SELECT id FROM sv_a ORDER BY v <-> '[3,3]' LIMIT 1; }
step s1w        { UPDATE sv_b SET v = v + 1 WHERE id = 1; }
step s1c        { COMMIT; }

session s2
setup           { SET max_parallel_workers_per_gather = 0; }
step s2b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r        { SELECT v FROM sv_b WHERE id = 1; }
step s2ins      { INSERT INTO sv_a VALUES (1001, 0, '[3,3]'); }
step s2hot      { UPDATE sv_a SET note = note + 1 WHERE id = 63; }
step s2c        { COMMIT; }

session s3
step s3show     { SELECT (SELECT count(*) FROM sv_a) AS a_rows, (SELECT sum(note) FROM sv_a) AS notes, (SELECT v FROM sv_b WHERE id = 1) AS b_v; }

permutation s1b s2b s1near s2r s2ins s1w s2c s1c s3show
permutation s1b s2b s1near s2r s2hot s1w s2c s1c s3show

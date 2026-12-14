# A bitmap heap scan never fetched takes no SSI lock: PostgreSQL runs its bitmap index scans,
# which lock the btree leaf pages they read, at its first fetch (BitmapHeapNext). s1's join reads
# sb_a through a bitmap over sb_a_v, under a hash join whose inner side is empty: no row of it
# is read. s2 reads the row of sb_b s1 writes and inserts into sb_a in that range of v. With s1's
# bitmap index scan locking its pages, the two rw-dependencies make a cycle and one of them fails
# with 40001; without it, both commit. An SP-GiST index (ampredlocks false) is locked whole as
# the plan starts (index_beginscan_bitmap), fetched or not: there PostgreSQL fails one too.

setup
{
  CREATE TABLE sb_a (id int PRIMARY KEY, k int, v int, t text) WITH (autovacuum_enabled = off);
  INSERT INTO sb_a SELECT i, i % 500, i % 97, 'w' || (i % 300) FROM generate_series(1, 20000) i;
  CREATE INDEX sb_a_v ON sb_a (v);
  CREATE INDEX sb_a_t ON sb_a USING spgist (t);
  CREATE TABLE sb_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
  CREATE TABLE sb_b (id int PRIMARY KEY, v int);
  INSERT INTO sb_b VALUES (1, 0);
  ANALYZE sb_a;
  ANALYZE sb_e;
  ANALYZE sb_b;
}

teardown
{
  DROP TABLE sb_a, sb_e, sb_b;
}

session s1
setup           { SET max_parallel_workers_per_gather = 0; SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; }
step s1b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1join     { SELECT count(*) FROM sb_a a JOIN sb_e e ON e.k = a.k WHERE a.v < 5; }
step s1spg      { SELECT count(*) FROM sb_a a JOIN sb_e e ON e.k = a.k WHERE a.t = 'w7'; }
step s1w        { UPDATE sb_b SET v = v + 1 WHERE id = 1; }
step s1c        { COMMIT; }

session s2
setup           { SET max_parallel_workers_per_gather = 0; }
step s2b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r        { SELECT v FROM sb_b WHERE id = 1; }
step s2w        { INSERT INTO sb_a VALUES (20001, 7, 3, 'w7'); }
step s2c        { COMMIT; }

session s3
step s3show     { SELECT (SELECT count(*) FROM sb_a) AS a_rows, (SELECT v FROM sb_b WHERE id = 1) AS b_v; }

permutation s1b s2b s1join s2r s2w s1w s2c s1c s3show
permutation s1b s2b s2r s1join s1w s2w s1c s2c s3show
permutation s1b s2b s1spg s2r s2w s1w s2c s1c s3show

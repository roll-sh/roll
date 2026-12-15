# A KNN index scan never fetched (a box's, `knn_scan`; a point's is a point_ops scan, locking its
# pages as it reads them) takes no SSI lock: PostgreSQL begins an index scan, GiST's page
# locks and SP-GiST's lock of the whole index (ampredlocks false: index_beginscan) included, at
# its first fetch (IndexNext). s1's join reads sb_a nearest-first through a LIMIT under a hash join
# whose inner side is empty: no row of it is read. s2 reads the row of sb_b s1 writes and inserts
# into sb_a near the point. With s1's scan locking the index, the two rw-dependencies make a
# cycle and one of them fails with 40001; without it, both commit (GiST and SP-GiST alike).

setup
{
  CREATE TABLE sb_a (id int PRIMARY KEY, k int, b box, q point) WITH (autovacuum_enabled = off);
  INSERT INTO sb_a SELECT i, i % 500, box(point(i % 100, i / 200), point(i % 100 + 1, i / 200 + 1)), point(i / 200, i % 100) FROM generate_series(1, 20000) i;
  CREATE INDEX sb_a_b ON sb_a USING gist (b);
  CREATE INDEX sb_a_q ON sb_a USING spgist (q);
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
setup           { SET max_parallel_workers_per_gather = 0; SET enable_seqscan = off; SET enable_bitmapscan = off; }
step s1b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1knn      { SELECT count(*) FROM (SELECT id, k FROM sb_a ORDER BY b <-> point '(3,3)' LIMIT 10) x JOIN sb_e e ON e.k = x.k; }
step s1spg      { SELECT count(*) FROM (SELECT id, k FROM sb_a ORDER BY q <-> point '(3,3)' LIMIT 10) x JOIN sb_e e ON e.k = x.k; }
step s1w        { UPDATE sb_b SET v = v + 1 WHERE id = 1; }
step s1c        { COMMIT; }

session s2
setup           { SET max_parallel_workers_per_gather = 0; }
step s2b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r        { SELECT v FROM sb_b WHERE id = 1; }
step s2w        { INSERT INTO sb_a VALUES (20001, 7, box(point(3, 3), point(4, 4)), point(3, 3)); }
step s2c        { COMMIT; }

session s3
step s3show     { SELECT (SELECT count(*) FROM sb_a) AS a_rows, (SELECT v FROM sb_b WHERE id = 1) AS b_v; }

permutation s1b s2b s1knn s2r s2w s1w s2c s1c s3show
permutation s1b s2b s2r s1knn s1w s2w s1c s2c s3show
permutation s1b s2b s1spg s2r s2w s1w s2c s1c s3show

# A scan never fetched takes no SSI lock: PostgreSQL begins a scan, and predicate-locks its
# relation, at its first fetch (heap_beginscan), so a hash join's outer side over an empty inner
# side is never locked. s1's join reads no row of sb_a; s2 reads the row of sb_b s1 writes and
# writes sb_a. With s1's join locking sb_a, the two rw-dependencies make a cycle and one of them
# fails with 40001; without it, both commit.

setup
{
  CREATE TABLE sb_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
  INSERT INTO sb_a SELECT i, i % 500, i % 23 FROM generate_series(1, 20000) i;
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
setup           { SET max_parallel_workers_per_gather = 0; }
step s1b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1join     { SELECT count(*) FROM sb_a a JOIN sb_e e ON e.k = a.k; }
step s1w        { UPDATE sb_b SET v = v + 1 WHERE id = 1; }
step s1c        { COMMIT; }

session s2
setup           { SET max_parallel_workers_per_gather = 0; }
step s2b        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r        { SELECT v FROM sb_b WHERE id = 1; }
step s2w        { INSERT INTO sb_a VALUES (20001, 7, 7); }
step s2c        { COMMIT; }

session s3
step s3show     { SELECT (SELECT count(*) FROM sb_a) AS a_rows, (SELECT v FROM sb_b WHERE id = 1) AS b_v; }

permutation s1b s2b s1join s2r s2w s1w s2c s1c s3show
permutation s1b s2b s2r s1join s1w s2w s1c s2c s3show

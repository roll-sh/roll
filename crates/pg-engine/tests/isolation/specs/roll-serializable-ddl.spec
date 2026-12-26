# SIRead locks beside DDL and page splits. s1 reads part of a table and writes sd_m, and commits; s2,
# whose snapshot is older and which has read sd_m, writes what s1 read: 40001. Emptying or dropping
# the table is such a write (CheckTableForSerializableConflictIn); s1's locks on an index that is
# dropped are on the table from then on (TransferPredicateLocksToHeapRelation), and those on index
# pages that split are on both halves (PredicateLockPageSplit), whoever splits them.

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
step s2c      { COMMIT; }

session s3
step s3dropix { DROP INDEX sd_t_k; }
step s3split  { INSERT INTO sd_t SELECT 10000 + i, 1985 + i % 30, 0 FROM generate_series(1, 3000) i; }
step s3splitg { INSERT INTO sd_g SELECT 10000 + i, point(i % 40, i % 40) FROM generate_series(1, 2500) i; }

permutation s1b s2b s1range s1w s1c s2trunc s2c
permutation s1b s2b s1point s1w s1c s2trunc s2c
permutation s1b s2b s1w s1c s2trunc s2c
permutation s1b s2b s1range s1w s1c s2drop s2c
permutation s1b s2b s1range s1w s1c s2dropix s2ins s2c
permutation s1b s2b s1range s1w s1c s3dropix s2ins s2c
permutation s1b s2b s1range s1w s1c s3split s2ins s2c
permutation s1b s2b s1box s1w s1c s3splitg s2box s2c
permutation s1b s2b s2box s3splitg s2c s1box s1w s1c

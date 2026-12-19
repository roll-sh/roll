# REINDEX SCHEMA reindexes each table in a transaction of its own (ReindexMultipleTables): held
# up on its second table by a writer, it has let the first go, and a write into the first goes in
# at once.

setup
{
  CREATE SCHEMA rm;
  CREATE TABLE rm.t1 (id int PRIMARY KEY, v int);
  CREATE TABLE rm.t2 (id int PRIMARY KEY, v int);
  INSERT INTO rm.t1 SELECT g, g FROM generate_series(1, 100) g;
  INSERT INTO rm.t2 SELECT g, g FROM generate_series(1, 100) g;
}

teardown
{
  DROP SCHEMA rm CASCADE;
}

session s1
step s1reindex  { REINDEX SCHEMA rm; }

session s2
step s2begin    { BEGIN; INSERT INTO rm.t2 VALUES (1000, 1); }
step s2commit   { COMMIT; }

session s3
step s3insert   { INSERT INTO rm.t1 VALUES (1000, 1); }
step s3count    { SELECT (SELECT count(*) FROM rm.t1), (SELECT count(*) FROM rm.t2); }

permutation s2begin s1reindex s3insert s2commit s3count

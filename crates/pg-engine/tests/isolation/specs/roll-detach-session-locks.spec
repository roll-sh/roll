# DETACH PARTITION CONCURRENTLY holds the partition only within its transactions (PostgreSQL 18
# takes no session lock there): an ALTER TABLE of the partition that waited behind the detach's
# first transaction gets in before its second and finds the detach incomplete.

setup
{
  CREATE TABLE dsl_p (a int) PARTITION BY LIST (a);
  CREATE TABLE dsl_c PARTITION OF dsl_p FOR VALUES IN (1);
  INSERT INTO dsl_p VALUES (1);
}

teardown
{
  DROP TABLE IF EXISTS dsl_p, dsl_c;
}

session s1
step s1begin    { BEGIN; SELECT count(*) FROM dsl_p; }
step s1commit   { COMMIT; }

session s2
step s2detach   { ALTER TABLE dsl_p DETACH PARTITION dsl_c CONCURRENTLY; }

session s3
step s3alterc   { ALTER TABLE dsl_c ADD COLUMN b int; }
step s3check    { SELECT attrelid::regclass, attname FROM pg_attribute WHERE attrelid IN ('dsl_p'::regclass, 'dsl_c'::regclass) AND attnum > 0 ORDER BY 1, attnum; }

permutation s1begin s2detach s3alterc s1commit s3check

# DETACH PARTITION CONCURRENTLY holds neither relation across its transactions (PostgreSQL 18
# takes no session lock there): an ALTER TABLE that waited behind the detach's first transaction
# gets in before its second. Of the partition, it finds the detach incomplete. Of the parent, its
# new column reaches no partition pending detach, and the detach's last step fails mapping the
# parent's columns onto the partition's ("could not convert row type"), leaving it pending. The
# partition takes no ALTER while pending; once the parent drops the column, FINALIZE completes it.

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
step s3alterp   { ALTER TABLE dsl_p ADD COLUMN c int; }
step s3addc     { ALTER TABLE dsl_c ADD COLUMN c int; }
step s3dropp    { ALTER TABLE dsl_p DROP COLUMN c; }
step s3pending  { SELECT inhrelid::regclass, inhdetachpending FROM pg_inherits WHERE inhparent = 'dsl_p'::regclass; }
step s3finalize { ALTER TABLE dsl_p DETACH PARTITION dsl_c FINALIZE; }
step s3check    { SELECT attrelid::regclass, attname FROM pg_attribute WHERE attrelid IN ('dsl_p'::regclass, 'dsl_c'::regclass) AND attnum > 0 ORDER BY 1, attnum; }

permutation s1begin s2detach s3alterc s1commit s3check
permutation s1begin s2detach s3alterp s1commit s3check s3pending s3finalize s3addc s3dropp s3finalize s3pending

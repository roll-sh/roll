# DDL beside another session that drops a table and then, in an open transaction, the type of
# its column: a command that refers to neither isn't touched by it. What a command's save looks
# at (the references it locks, the relations it gives TOAST tables, privileges and xids) is what
# it changed since the catalog its edits started from; the statement's own catalog moves on at
# every lock it takes (AcceptInvalidationMessages), so a table dropped meanwhile isn't in it any
# more and, still in the command's copy, read as one the command made: its column's type was
# locked, waited for, and found dropped ("referenced type was concurrently dropped": pg_regress's
# partition_join, rangefuncs and sqljson_jsontable beside other files' DDL).

setup
{
  CREATE SCHEMA d_s;
  CREATE TABLE d_s.x (a int);
  INSERT INTO d_s.x VALUES (1), (2);
  CREATE TABLE d_s.y (b int);
  CREATE FUNCTION d_s.reads(int) RETURNS int LANGUAGE plpgsql IMMUTABLE
    AS $$ BEGIN PERFORM count(*) FROM d_s.y; RETURN $1; END $$;
  CREATE TYPE d_s.e AS ENUM ('p');
  CREATE TABLE d_s.t (f1 d_s.e);
  CREATE DOMAIN d_s.dm AS int;
  CREATE TABLE d_s.u (f1 d_s.dm);
}

teardown
{
  DROP SCHEMA d_s CASCADE;
}

# s1 holds the lock the index build's expression waits for.
session s1
step s1begin  { BEGIN; }
step s1lock   { LOCK TABLE d_s.y IN ACCESS EXCLUSIVE MODE; }
step s1commit { COMMIT; }

session s2
step s2index  { CREATE INDEX x_reads ON d_s.x (d_s.reads(a)); }
step s2check  { SELECT relname FROM pg_class WHERE relnamespace = 'd_s'::regnamespace AND relname IN ('x_reads', 't', 'u') ORDER BY 1; }

# s3 drops a table; s4 then drops its column's type, and holds that until it commits.
session s3
step s3dropt { DROP TABLE d_s.t; }
step s3dropu { DROP TABLE d_s.u; }

session s4
step s4begin  { BEGIN; }
step s4enum   { DROP TYPE d_s.e; }
step s4domain { DROP DOMAIN d_s.dm; }
step s4commit { COMMIT; }

permutation s1begin s1lock s2index s3dropt s4begin s4enum s1commit s4commit s2check
permutation s1begin s1lock s2index s3dropu s4begin s4domain s1commit s4commit s2check

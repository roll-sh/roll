# DDL beside another session that drops a relation and makes one of its name again: a command
# that names neither isn't touched by it. The names a command reserves are those it made since
# the catalog its edits started from; the statement's own catalog moves on at every lock it takes
# (AcceptInvalidationMessages), so a relation dropped meanwhile isn't in it any more and, still
# in the command's copy, read as a name the command made: an index build waited for the other
# session's CREATE of that name and then failed on pg_type_typname_nsp_index (pg_regress's
# create_index beside create_view, about one run in ten).

setup
{
  CREATE SCHEMA r_s;
  CREATE TABLE r_s.x (a int);
  INSERT INTO r_s.x VALUES (1), (2);
  CREATE TABLE r_s.y (b int);
  CREATE FUNCTION r_s.reads(int) RETURNS int LANGUAGE plpgsql IMMUTABLE
    AS $$ BEGIN PERFORM count(*) FROM r_s.y; RETURN $1; END $$;
  CREATE VIEW r_s.w AS SELECT 1 AS f1;
  CREATE TABLE r_s.t (f1 int);
}

teardown
{
  DROP SCHEMA r_s CASCADE;
}

# s1 holds the lock the index build's expression waits for.
session s1
step s1begin  { BEGIN; }
step s1lock   { LOCK TABLE r_s.y IN ACCESS EXCLUSIVE MODE; }
step s1commit { COMMIT; }

session s2
step s2index  { CREATE INDEX x_reads ON r_s.x (r_s.reads(a)); }
step s2check  { SELECT relname, relkind FROM pg_class WHERE relnamespace = 'r_s'::regnamespace AND relname IN ('x_reads', 'w', 't') ORDER BY 1; }

# s3 drops a relation and holds its name for another kind of relation.
session s3
step s3dropview  { DROP VIEW r_s.w; }
step s3droptable { DROP TABLE r_s.t; }
step s3begin     { BEGIN; }
step s3table     { CREATE TABLE r_s.w (f1 int); }
step s3view      { CREATE VIEW r_s.t AS SELECT 1 AS f1; }
step s3commit    { COMMIT; }

permutation s1begin s1lock s2index s3dropview s3begin s3table s1commit s3commit s2check
permutation s1begin s1lock s2index s3droptable s3begin s3view s1commit s3commit s2check

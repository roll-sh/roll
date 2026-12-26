# DROP INDEX CONCURRENTLY in its transactions (index_drop's phases):
# - a transaction that used the table makes the statement wait with the index INVALID, still
#   maintained;
# - one that uses it only then makes it wait again, with the index no longer maintained;
# - a writer of that time is served, and a reader finds its rows without the index;
# - a statement canceled while it waits leaves the index INVALID: maintained or not, by the phase;
# - what can't be dropped is refused before anything waits.

setup
{
  CREATE TABLE dc_t (id int PRIMARY KEY, v int);
  INSERT INTO dc_t SELECT g, g FROM generate_series(1, 100) g;
  CREATE INDEX dc_v ON dc_t (v);
}

teardown
{
  DROP TABLE dc_t;
}

session s1
setup           { RESET statement_timeout; }
step s1drop     { DROP INDEX CONCURRENTLY dc_v; }
step s1pkey     { DROP INDEX CONCURRENTLY dc_t_pkey; }
step s1timeout  { SET statement_timeout = '500ms'; }

session s2
step s2begin    { BEGIN; SELECT count(*) FROM dc_t WHERE id = 5; }
step s2write    { UPDATE dc_t SET v = v + 1000 WHERE id = 5; }
step s2commit   { COMMIT; }

session s3
step s3begin    { BEGIN; INSERT INTO dc_t VALUES (200, 200); }
step s3commit   { COMMIT; }

session s4
step s4check    { SELECT c.relname, i.indisvalid, i.indisready, i.indislive FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'dc_t'::regclass ORDER BY 1; }
step s4find     { SET enable_seqscan = off; SELECT id FROM dc_t WHERE v IN (5, 200, 1005) ORDER BY id; }

permutation s2begin s1drop s4check s4find s2write s2commit s4check s4find
permutation s2begin s1drop s3begin s2commit s4check s4find s3commit s4check s4find
permutation s2begin s1timeout s1drop s4check s2commit s4check
permutation s2begin s1pkey s2commit s4check

# DROP INDEX CONCURRENTLY in its transactions (index_drop's phases):
# - a transaction that used the table makes the statement wait with the index INVALID, still
#   maintained;
# - one that uses it only then makes it wait again, with the index no longer maintained;
# - a writer of that time is served, and a reader finds its rows without the index;
# - a statement canceled while it waits leaves the index INVALID: maintained or not, by the phase;
# - one canceled in the last wait isn't live any more: REINDEX TABLE and LIKE pass it by, REINDEX INDEX
#   brings it back; REPLICA IDENTITY doesn't make it maintained; a rewrite of the table (ALTER, VACUUM
#   FULL, TRUNCATE) leaves it as it is, a unique one over rows with one value too, and an index of a
#   partitioned parent doesn't take it;
# - what can't be dropped is refused before anything waits.

setup
{
  CREATE TABLE dc_t (id int PRIMARY KEY, v int, w int);
  INSERT INTO dc_t SELECT g, g, g FROM generate_series(1, 100) g;
  CREATE INDEX dc_v ON dc_t (v);
  CREATE UNIQUE INDEX dc_w ON dc_t (w);
}

teardown
{
  DROP TABLE dc_t;
  DROP TABLE IF EXISTS dc_l, dc_p;
}

session s1
setup           { RESET statement_timeout; }
step s1drop     { DROP INDEX CONCURRENTLY dc_v; }
step s1uniq     { DROP INDEX CONCURRENTLY dc_w; }
step s1pkey     { DROP INDEX CONCURRENTLY dc_t_pkey; }
step s1timeout  { SET statement_timeout = '500ms'; }

session s2
step s2begin    { BEGIN; SELECT count(*) FROM dc_t WHERE id = 5; }
step s2write    { UPDATE dc_t SET v = v + 1000 WHERE id = 5; }
step s2commit   { COMMIT; }

session s3
step s3begin    { BEGIN; INSERT INTO dc_t VALUES (200, 200); }
step s3commit   { COMMIT; }
step s3cancel   { SELECT count(pg_cancel_backend(pid)) FROM pg_stat_activity WHERE query LIKE 'DROP INDEX CONCURRENTLY dc_%' AND state = 'active'; }

session s4
step s4check    { SELECT c.relname, i.indisvalid, i.indisready, i.indislive FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'dc_t'::regclass ORDER BY 1; }
step s4find     { SET enable_seqscan = off; SELECT id FROM dc_t WHERE v IN (5, 200, 1005) ORDER BY id; }
step s4table    { REINDEX TABLE dc_t; }
step s4like     { CREATE TABLE dc_l (LIKE dc_t INCLUDING ALL); SELECT count(*) FROM pg_index WHERE indrelid = 'dc_l'::regclass; }
step s4ident    { ALTER TABLE dc_t REPLICA IDENTITY USING INDEX dc_t_pkey; ALTER TABLE dc_t REPLICA IDENTITY DEFAULT; }
step s4index    { REINDEX INDEX dc_v; }
step s4dup      { INSERT INTO dc_t VALUES (300, 300, 7); }
step s4type     { ALTER TABLE dc_t ALTER v TYPE bigint; }
step s4own      { ALTER TABLE dc_t ALTER w TYPE bigint; }
step s4add      { ALTER TABLE dc_t ADD COLUMN z float DEFAULT random(); }
step s4full     { VACUUM FULL dc_t; }
step s4part     { CREATE TABLE dc_p (id int, v int, w int) PARTITION BY RANGE (id); ALTER TABLE dc_p ATTACH PARTITION dc_t DEFAULT; CREATE INDEX dc_pv ON dc_p (v); ALTER TABLE dc_p DETACH PARTITION dc_t; }
step s4trunc    { TRUNCATE dc_t; }

permutation s2begin s1drop s4check s4find s2write s2commit s4check s4find
permutation s2begin s1drop s3begin s2commit s4check s4find s3commit s4check s4find
permutation s2begin s1timeout s1drop s4check s2commit s4check
permutation s2begin s1drop s3begin s2commit s4check s3cancel s3commit s4table s4like s4ident s4check s4index s4check s4find
permutation s2begin s1drop s3begin s2commit s3cancel s3commit s4type s4check s4full s4check s4part s4check s4trunc s4check
permutation s2begin s1uniq s3begin s2commit s3cancel s3commit s4dup s4type s4add s4full s4check s4own s4check
permutation s2begin s1pkey s2commit s4check

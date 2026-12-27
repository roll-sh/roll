-- A GIN index's search that leaves a condition out (one under a nondeterministic collation) finds more rows than hold.
CREATE EXTENSION btree_gin;
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE g(id int, a int[], t text COLLATE ci, c text, ta text[], v tsvector);
INSERT INTO g SELECT i, ARRAY[i % 5], (ARRAY['x', 'X', 'y', 'Y'])[1 + i % 4], (ARRAY['x', 'X', 'y', 'Y'])[1 + i % 4], ARRAY[(ARRAY['x', 'X', 'y', 'Y'])[1 + i % 4]], 'k' FROM generate_series(1, 400) i;
CREATE INDEX ON g USING gin (a, t);
CREATE INDEX ON g USING gin (a, c);
CREATE INDEX ON g USING gin (v, ta);
ANALYZE g;
SET enable_seqscan = off;
SELECT count(*), sum(id) FROM g WHERE a @> '{1}' AND t = 'X';
SELECT count(*), sum(id) FROM g WHERE a @> '{1}' AND t > 'x';
SELECT count(*), sum(id) FROM g WHERE a @> '{1}' AND c = 'X' COLLATE ci;
SELECT count(*), sum(id) FROM g WHERE a @> '{1}' AND c = 'X';
SELECT count(*), sum(id) FROM g WHERE a && '{1,2}' AND t = 'X' AND id < 100;
SELECT count(*), sum(id) FROM g WHERE v @@ 'k' AND ta && '{X}' COLLATE ci;
SELECT count(*), sum(id) FROM g WHERE v @@ 'k' AND ta && '{X}';
SELECT count(*), sum(id) FROM g WHERE ta @> '{x}' COLLATE ci AND ta @> '{X}' COLLATE "C";
-- (Written the other way round, or joined so: under the same collation.)
SELECT count(*), sum(id) FROM g WHERE v @@ 'k' AND '{X}'::text[] COLLATE ci && ta;
SELECT count(*), sum(id) FROM g WHERE '{X}'::text[] COLLATE ci = ta;
SELECT count(*), sum(id) FROM g WHERE '{X}'::text[] COLLATE ci <@ ta AND '{y}' && ta IS NOT TRUE;
SELECT count(*), sum(id) FROM g WHERE a @> '{1}' AND 'X' = t;
SELECT count(*), sum(id) FROM (VALUES ('X'), ('y')) k(x) JOIN g ON k.x = t AND a @> '{1}';
RESET enable_seqscan;
DROP TABLE g;
DROP COLLATION ci;
DROP EXTENSION btree_gin;

-- golden: raw-order
-- A sequential scan's rows of the columns its statement reads, a row at a time (agent 362:
-- the scan makes them itself where it has no filter, `ScanNode::project_columns`): in the
-- heap's order, under a LIMIT and an OFFSET, with expressions over them, with a column
-- added and one dropped since a row was written, with values out of line, through a cursor
-- read in parts; and where the scan makes whole rows as before (a filter, a system column,
-- a lock, a cursor a row is updated through).
CREATE TABLE a362_sp (id int, k int, t text, f float8, n numeric) WITH (autovacuum_enabled = off);
INSERT INTO a362_sp SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 40 END, 'v' || i, i / 4.0, (i % 7) + 0.25 FROM generate_series(1, 3000) i;
SET max_parallel_workers_per_gather = 0;
SELECT k FROM a362_sp OFFSET 2990;
SELECT id, k FROM a362_sp LIMIT 5 OFFSET 100;
SELECT t, n FROM a362_sp LIMIT 4;
SELECT f, n FROM a362_sp OFFSET 2996;
SELECT k + 1, id FROM a362_sp OFFSET 2995;
SELECT n * 2 FROM a362_sp LIMIT 3 OFFSET 7;
SELECT k, id FROM a362_sp LIMIT 3 OFFSET 20;
SELECT md5(string_agg(k::text, ',')), md5(string_agg(t, ',')) FROM (SELECT k, t FROM a362_sp OFFSET 0) x;
SELECT ctid, k FROM a362_sp LIMIT 3 OFFSET 500;
SELECT k FROM a362_sp WHERE id > 2996;
SELECT x.y, i.k FROM (VALUES (1), (2), (3)) x(y), LATERAL (SELECT k FROM a362_sp OFFSET 2997 + x.y) i;
ALTER TABLE a362_sp ADD COLUMN z int DEFAULT 7;
INSERT INTO a362_sp SELECT i, i % 40, 'w' || i, i / 4.0, 1.5, i FROM generate_series(3001, 3010) i;
SELECT k, z FROM a362_sp OFFSET 2996;
SELECT z FROM a362_sp LIMIT 3;
SELECT id, n, z FROM a362_sp OFFSET 3007;
ALTER TABLE a362_sp DROP COLUMN f;
SELECT k, n FROM a362_sp OFFSET 3006;
SELECT id, z FROM a362_sp OFFSET 3006;
SELECT t FROM a362_sp LIMIT 4 OFFSET 2998;
CREATE TABLE a362_spx (id int, big text, k int) WITH (autovacuum_enabled = off);
ALTER TABLE a362_spx ALTER COLUMN big SET STORAGE EXTERNAL;
INSERT INTO a362_spx SELECT i, CASE WHEN i % 5 = 0 THEN repeat(md5(i::text), 200) ELSE 'small' END, i % 9 FROM generate_series(1, 300) i;
SELECT k FROM a362_spx OFFSET 294;
SELECT id, length(big) FROM a362_spx OFFSET 294;
SELECT id, k FROM a362_spx LIMIT 3 OFFSET 100;
SELECT md5(big) FROM a362_spx LIMIT 1 OFFSET 4;
BEGIN;
DECLARE a362_c NO SCROLL CURSOR FOR SELECT id, k FROM a362_sp;
FETCH 3 FROM a362_c;
FETCH 2 FROM a362_c;
MOVE 3000 FROM a362_c;
FETCH 2 FROM a362_c;
CLOSE a362_c;
COMMIT;
BEGIN;
SELECT k FROM a362_sp LIMIT 2 FOR UPDATE;
DECLARE a362_u CURSOR FOR SELECT id, k FROM a362_sp;
FETCH 4 FROM a362_u;
UPDATE a362_sp SET k = -5 WHERE CURRENT OF a362_u;
FETCH 2 FROM a362_u;
COMMIT;
SELECT id, k FROM a362_sp WHERE k = -5;
SELECT count(*), sum(k) FROM a362_sp;

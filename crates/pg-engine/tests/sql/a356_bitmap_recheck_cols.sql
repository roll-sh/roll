-- Agent 356: a bitmap heap scan's rows fetched to check its index's quals, then kept for the
-- scan. In a store writing column blocks they are made of the columns the scan and the quals
-- read alone, the others NULL; every case here gives the same rows as PostgreSQL in both
-- formats. CHECKPOINT puts the rows in the store's files (column blocks with the switch on).
CREATE TABLE a356_br (id int PRIMARY KEY, k int, a int, b text, c numeric(10,2), d date, pad text);
INSERT INTO a356_br SELECT i, i % 7, i * 3, 'b' || i, i / 4.0, date '2024-01-01' + i % 50, repeat('x', 40) FROM generate_series(1, 2000) i;
CREATE INDEX a356_br_k ON a356_br (k);
CREATE INDEX a356_br_a ON a356_br (a);
-- Values stored out of line: a column of about 9,600 characters that compresses little.
CREATE TABLE a356_bt (id int PRIMARY KEY, k int, big text, note text);
INSERT INTO a356_bt SELECT i, i % 5, (SELECT string_agg(md5((i * 1000 + j)::text), '') FROM generate_series(1, 300) j), 'n' || i FROM generate_series(1, 60) i;
CREATE INDEX a356_bt_k ON a356_bt (k);
CREATE TABLE a356_bn (x int, label text);
INSERT INTO a356_bn VALUES (2, 'two'), (5, 'five');
ANALYZE a356_br;
ANALYZE a356_bt;
ANALYZE a356_bn;
CHECKPOINT;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
-- The qual's column (k) read by no output; the output's columns (a, b, c, d) read by no qual.
EXPLAIN (COSTS OFF) SELECT count(*), sum(a), md5(string_agg(b || '/' || c || '/' || d, ',' ORDER BY id)) FROM a356_br WHERE k = 3;
SELECT count(*), sum(a), md5(string_agg(b || '/' || c || '/' || d, ',' ORDER BY id)) FROM a356_br WHERE k = 3;
-- A filter on a column besides the qual's.
SELECT id, b, c FROM a356_br WHERE k = 4 AND a < 400 ORDER BY id;
-- The output's columns include the qual's.
SELECT k, count(*), min(b), max(c) FROM a356_br WHERE k = 6 GROUP BY k;
-- A BitmapOr over two indexes, each leaf's column read by nothing else.
SELECT count(*), md5(string_agg(b || '/' || c, ',' ORDER BY id)) FROM a356_br WHERE k = 1 OR a = 300;
-- A column stored out of line.
SELECT count(*), sum(length(big)), md5(string_agg(md5(big) || note, ',' ORDER BY id)) FROM a356_bt WHERE k = 2;
SELECT id, note, length(big) FROM a356_bt WHERE k = 3 ORDER BY id;
-- A locking scan.
BEGIN;
SELECT id, b FROM a356_br WHERE k = 4 AND a < 400 ORDER BY id FOR UPDATE;
SELECT id, b FROM a356_br WHERE k = 5 AND a < 300 ORDER BY id FOR SHARE;
COMMIT;
-- UPDATE and DELETE whose targets a bitmap finds: the rows they write and return are whole.
WITH u AS (UPDATE a356_br SET a = a + 1 WHERE k = 1 RETURNING *) SELECT count(*), md5(string_agg(u::text, ',' ORDER BY id)) FROM u;
WITH u AS (DELETE FROM a356_br WHERE k = 2 AND id > 1900 RETURNING *) SELECT count(*), md5(string_agg(u::text, ',' ORDER BY id)) FROM u;
SET enable_seqscan = on;
SET enable_bitmapscan = off;
SELECT count(*), md5(string_agg(t::text, ',' ORDER BY id)) FROM a356_br t;
SET enable_seqscan = off;
SET enable_bitmapscan = on;
-- A nested loop's inner bitmap scan, once per outer row, its column (k) read by nothing else.
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT n.label, count(*), sum(r.a), md5(string_agg(r.b || r.c, ',' ORDER BY r.id)) FROM a356_bn n JOIN a356_br r ON r.k = n.x GROUP BY n.label ORDER BY 1;
SELECT n.label, count(*), sum(r.a), md5(string_agg(r.b || r.c, ',' ORDER BY r.id)) FROM a356_bn n JOIN a356_br r ON r.k = n.x GROUP BY n.label ORDER BY 1;
RESET ALL;
DROP TABLE a356_br, a356_bt, a356_bn;

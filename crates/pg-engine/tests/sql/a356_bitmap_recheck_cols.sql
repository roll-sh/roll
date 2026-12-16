-- Agent 356: a bitmap heap scan's rows fetched to check its index's quals, then kept for the
-- scan. In a store writing column blocks they are made of the columns the scan and the quals
-- read alone, the others NULL; every case here gives the same rows as PostgreSQL in both
-- formats. CHECKPOINT puts the rows in the store's files (column blocks with the switch on).
CREATE TABLE a356_br (id int PRIMARY KEY, k int, a int, b text, c numeric(10,2), d date, pad text);
INSERT INTO a356_br SELECT i, i % 7, i * 3, 'b' || i, i / 4.0, date '2024-01-01' + i % 50, repeat('x', 40) FROM generate_series(1, 2000) i;
CREATE INDEX a356_br_k ON a356_br (k);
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
-- A column stored out of line.
SELECT count(*), sum(length(big)), md5(string_agg(md5(big) || note, ',' ORDER BY id)) FROM a356_bt WHERE k = 2;
SELECT id, note, length(big) FROM a356_bt WHERE k = 3 ORDER BY id;
-- A locking scan.
BEGIN;
SELECT id, b FROM a356_br WHERE k = 4 AND a < 400 ORDER BY id FOR UPDATE;
SELECT id, b FROM a356_br WHERE k = 5 AND a < 300 ORDER BY id FOR SHARE;
COMMIT;
-- A nested loop's inner bitmap scan, once per outer row.
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT n.label, count(*), sum(r.a), md5(string_agg(r.b || r.c, ',' ORDER BY r.id)) FROM a356_bn n JOIN a356_br r ON r.k = n.x GROUP BY n.label ORDER BY 1;
SELECT n.label, count(*), sum(r.a), md5(string_agg(r.b || r.c, ',' ORDER BY r.id)) FROM a356_bn n JOIN a356_br r ON r.k = n.x GROUP BY n.label ORDER BY 1;
RESET ALL;
DROP TABLE a356_br, a356_bt, a356_bn;
